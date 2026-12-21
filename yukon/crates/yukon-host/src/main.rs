use std::env;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::net::TcpListener;
use yukon_host::config::{hash_admin_password, load_identity, parse_args, CliAction, USAGE};
use yukon_host::control::{run_control_server, ControlPanelContext};
use yukon_host::net::{run_direct_listener, HostState, ViewerCommand};
use yukon_host::pipeline::{run_capture_loop, run_input_loop};
use yukon_host::platform::{create_default_desktop_backends, create_default_encoder};
use yukon_host::rendezvous::run_rendezvous_loop;
use yukon_proto::encode_hex;

fn read_password_for_hash() -> io::Result<String> {
    if io::stdin().is_terminal() {
        rpassword::prompt_password("Admin password: ")
    } else {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match parse_args(env::args().skip(1)) {
        Ok(CliAction::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::Version) => {
            println!(
                "{} {} (proto magic 0x{:02X})",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
                yukon_proto::PROTOCOL_MAGIC
            );
            ExitCode::SUCCESS
        }
        Ok(CliAction::HashPassword) => match read_password_for_hash() {
            Ok(pw) if !pw.is_empty() => {
                println!("{}", hash_admin_password(&pw));
                ExitCode::SUCCESS
            }
            Ok(_) => {
                eprintln!("yukon-host: password must not be empty");
                ExitCode::FAILURE
            }
            Err(err) => {
                eprintln!("yukon-host: failed to read password: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(CliAction::Run(config)) => {
            #[cfg(unix)]
            if config.managed {
                // SAFETY: Ignoring SIGHUP so managed daemon survives terminal closure.
                unsafe {
                    libc::signal(libc::SIGHUP, libc::SIG_IGN);
                }
            }

            let identity = match load_identity(&config) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("yukon-host: failed to load identity: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let listener = match TcpListener::bind(config.listen).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("yukon-host: failed to bind {}: {err}", config.listen);
                    return ExitCode::FAILURE;
                }
            };

            let auth_summary = match (
                identity.auth_policy.password.is_some(),
                identity.auth_policy.authorized_keys.is_some(),
            ) {
                (true, true) => "password+ssh-keys",
                (true, false) => "password",
                (false, true) => "ssh-keys",
                (false, false) => "none",
            };
            let mode_label = if config.managed {
                "managed"
            } else {
                "interactive"
            };
            let input_label = if config.view_only {
                "view-only"
            } else {
                "remote-control"
            };

            if let Some(key) = &identity.signing_key {
                println!(
                    "yukon-host listening on {} (fps={}, bitrate={}, auth={}, mode={}, input={}, monitor={}, capture={}, pub={})",
                    config.listen,
                    config.fps,
                    config.bitrate,
                    auth_summary,
                    mode_label,
                    input_label,
                    config.monitor,
                    config.capture.as_str(),
                    encode_hex(key.verifying_key().as_bytes()),
                );
            } else {
                println!(
                    "yukon-host listening on {} (fps={}, bitrate={}, auth={}, mode={}, input={}, monitor={}, capture={})",
                    config.listen,
                    config.fps,
                    config.bitrate,
                    auth_summary,
                    mode_label,
                    input_label,
                    config.monitor,
                    config.capture.as_str(),
                );
            }

            if let Some(pw) = &identity.generated_password {
                println!("yukon-host session password: {pw}");
            }

            let (state, mut cmd_rx) = HostState::with_policy(identity.auth_policy);
            state.set_allow_input(!config.view_only);
            let keyframe_flag = Arc::new(AtomicBool::new(true));

            if let Some(rdv_cfg) = config.rendezvous.clone() {
                let Some(signing_key) = identity.signing_key.clone() else {
                    eprintln!("yukon-host: missing host signing key for rendezvous registration");
                    return ExitCode::FAILURE;
                };
                let actual_listen = listener.local_addr().unwrap_or(config.listen);
                println!(
                    "yukon-host registering on rendezvous {} as '{}'",
                    rdv_cfg.server, rdv_cfg.host_id
                );
                tokio::spawn(run_rendezvous_loop(
                    rdv_cfg,
                    actual_listen,
                    signing_key,
                    Arc::clone(&state),
                ));
            }

            let shutdown_notify = Arc::new(tokio::sync::Notify::new());

            if let Some(control_addr) = config.control_listen {
                if !control_addr.ip().is_loopback() {
                    eprintln!(
                        "yukon-host: warning: control panel listening on non-loopback address {control_addr}"
                    );
                }
                let control_listener = match TcpListener::bind(control_addr).await {
                    Ok(l) => l,
                    Err(err) => {
                        eprintln!("yukon-host: failed to bind control panel {control_addr}: {err}");
                        return ExitCode::FAILURE;
                    }
                };
                let actual_control = control_listener.local_addr().unwrap_or(control_addr);
                println!("yukon-host control panel listening on http://{actual_control}");
                let control_ctx = ControlPanelContext::new(
                    Arc::clone(&state),
                    listener.local_addr().unwrap_or(config.listen),
                    config.rendezvous.as_ref().map(|r| r.host_id.clone()),
                    config.managed,
                    identity.admin_credential.clone(),
                    Arc::clone(&shutdown_notify),
                );
                tokio::spawn(async move {
                    if let Err(err) = run_control_server(control_listener, control_ctx).await {
                        eprintln!("yukon-host: control panel error: {err}");
                    }
                });
            }

            let (capturer_res, injector_res) = create_default_desktop_backends(
                config.capture,
                config.monitor,
                config.fps,
                config.reselect,
                config.managed,
                Arc::clone(&shutdown_notify),
            )
            .await;

            if let Ok(mut sel) = state.selected_monitor.lock() {
                *sel = config.monitor;
            }

            match (
                capturer_res,
                create_default_encoder(config.fps, config.bitrate),
            ) {
                (Ok(capturer), Ok(encoder)) => {
                    if let Ok(mut name) = state.capture_backend.lock() {
                        *name = capturer.backend_name().to_owned();
                    }
                    if let Ok(mut mons) = state.monitors.lock() {
                        *mons = capturer.list_monitors();
                    }
                    println!(
                        "yukon-host capture active: backend={} ({}x{}, monitors={})",
                        capturer.backend_name(),
                        capturer.dimensions().0,
                        capturer.dimensions().1,
                        capturer.list_monitors().len(),
                    );
                    tokio::spawn(run_capture_loop(
                        Arc::clone(&state),
                        config.fps,
                        Arc::clone(&keyframe_flag),
                        capturer,
                        encoder,
                    ));
                }
                (Err(err), _) | (_, Err(err)) => {
                    eprintln!(
                        "yukon-host: capture/encode unavailable ({err}); running network-only"
                    );
                }
            }

            match injector_res {
                Ok(injector) => {
                    tokio::spawn(run_input_loop(
                        cmd_rx,
                        injector,
                        Arc::clone(&keyframe_flag),
                        Arc::clone(&state.allow_input),
                    ));
                }
                Err(err) => {
                    eprintln!(
                        "yukon-host: input injector unavailable ({err}); ignoring remote input"
                    );
                    let kf = Arc::clone(&keyframe_flag);
                    tokio::spawn(async move {
                        while let Some(cmd) = cmd_rx.recv().await {
                            if matches!(cmd, ViewerCommand::RequestKeyframe) {
                                kf.store(true, Ordering::SeqCst);
                            }
                        }
                    });
                }
            }

            tokio::select! {
                res = run_direct_listener(listener, state) => {
                    if let Err(err) = res {
                        eprintln!("yukon-host: listener error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                _ = shutdown_notify.notified() => {}
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("yukon-host: shutting down");
                }
            }

            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("yukon-host: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
