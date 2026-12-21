use std::env;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Notify;
use yukon_host::config::{
    hash_admin_password, load_identity, parse_args, persist_config_entries,
    persist_host_config_writes, CliAction, HostConfig, USAGE,
};
use yukon_host::control::{run_control_server, ControlPanelContext};
use yukon_host::net::{run_direct_listener, HostState, ViewerCommand};
use yukon_host::pipeline::{run_capture_loop, run_input_loop};
use yukon_host::platform::{create_default_desktop_backends, create_default_encoder};
use yukon_host::rendezvous::run_rendezvous_loop;
use yukon_host::service::run_windows_service;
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

fn run_host_blocking(config: HostConfig, shutdown_notify: Arc<Notify>) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("yukon-host: failed to start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run_host(config, shutdown_notify))
}

async fn run_host(config: HostConfig, shutdown_notify: Arc<Notify>) -> ExitCode {
    #[cfg(unix)]
    if config.managed {
        // SAFETY: Ignoring SIGHUP so managed daemon survives terminal closure.
        unsafe {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
    }

    match persist_host_config_writes(&config) {
        Ok(Some(path)) => {
            let keys: Vec<&str> = config
                .pending_config_writes
                .iter()
                .map(|(k, _)| k.as_str())
                .collect();
            println!(
                "yukon-host: saved [{}] to {}",
                keys.join(", "),
                path.display()
            );
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("yukon-host: warning: failed to save options to config file: {err}");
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

    if let Some(control_addr) = config.control_listen {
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
            config.resolved_config_path.clone(),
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
        Arc::clone(&state.disconnect_viewers),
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
            if capturer.dimensions() == (0, 0) {
                println!(
                    "yukon-host capture ready: backend={} (on-demand; starts when viewer connects)",
                    capturer.backend_name(),
                );
            } else {
                println!(
                    "yukon-host capture active: backend={} ({}x{}, monitors={})",
                    capturer.backend_name(),
                    capturer.dimensions().0,
                    capturer.dimensions().1,
                    capturer.list_monitors().len(),
                );
            }
            tokio::spawn(run_capture_loop(
                Arc::clone(&state),
                config.fps,
                Arc::clone(&keyframe_flag),
                capturer,
                encoder,
            ));
        }
        (Err(err), _) | (_, Err(err)) => {
            eprintln!("yukon-host: capture/encode unavailable ({err}); running network-only");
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
            eprintln!("yukon-host: input injector unavailable ({err}); ignoring remote input");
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

fn main() -> ExitCode {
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
        Ok(CliAction::SaveConfig(save)) => {
            match persist_config_entries(&save.config_path, &save.entries) {
                Ok(()) => {
                    let keys: Vec<&str> = save.entries.iter().map(|(k, _)| k.as_str()).collect();
                    println!(
                        "yukon-host: saved [{}] to {}",
                        keys.join(", "),
                        save.config_path.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("yukon-host: failed to save configuration: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(CliAction::Run(config)) => {
            if config.service {
                match run_windows_service(*config, run_host_blocking) {
                    Ok(code) => code,
                    Err(err) => {
                        eprintln!("yukon-host: {err}");
                        ExitCode::FAILURE
                    }
                }
            } else {
                run_host_blocking(*config, Arc::new(Notify::new()))
            }
        }
        Err(err) => {
            eprintln!("yukon-host: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
