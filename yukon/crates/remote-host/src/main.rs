use std::env;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use proto::encode_hex;
use remote_host::config::{load_identity, parse_args, CliAction, USAGE};
use remote_host::net::{run_direct_listener, HostState, ViewerCommand};
use remote_host::pipeline::{run_capture_loop, run_input_loop};
use remote_host::platform::{
    create_default_capturer, create_default_encoder, create_default_input_injector,
};
use remote_host::rendezvous::run_rendezvous_loop;
use tokio::net::TcpListener;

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
                proto::PROTOCOL_MAGIC
            );
            ExitCode::SUCCESS
        }
        Ok(CliAction::Run(config)) => {
            let identity = match load_identity(&config) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("remote-host: failed to load identity: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let listener = match TcpListener::bind(config.listen).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("remote-host: failed to bind {}: {err}", config.listen);
                    return ExitCode::FAILURE;
                }
            };

            println!(
                "remote-host listening on {} (fps={}, bitrate={}, pub={}, authorized_keys={})",
                config.listen,
                config.fps,
                config.bitrate,
                encode_hex(identity.signing_key.verifying_key().as_bytes()),
                identity.authorized_keys.len()
            );

            let (state, mut cmd_rx) = HostState::new(identity.authorized_keys);
            let keyframe_flag = Arc::new(AtomicBool::new(true));

            if let Some(rdv_cfg) = config.rendezvous.clone() {
                let actual_listen = listener.local_addr().unwrap_or(config.listen);
                println!(
                    "remote-host registering on rendezvous {} as '{}'",
                    rdv_cfg.server, rdv_cfg.host_id
                );
                tokio::spawn(run_rendezvous_loop(
                    rdv_cfg,
                    actual_listen,
                    identity.signing_key.clone(),
                    Arc::clone(&state),
                ));
            }

            match (
                create_default_capturer(),
                create_default_encoder(config.fps, config.bitrate),
            ) {
                (Ok(capturer), Ok(encoder)) => {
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
                        "remote-host: capture/encode unavailable ({err}); running network-only"
                    );
                }
            }

            match create_default_input_injector() {
                Ok(injector) => {
                    tokio::spawn(run_input_loop(cmd_rx, injector, Arc::clone(&keyframe_flag)));
                }
                Err(err) => {
                    eprintln!(
                        "remote-host: input injector unavailable ({err}); ignoring remote input"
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
                        eprintln!("remote-host: listener error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("remote-host: shutting down");
                }
            }

            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("remote-host: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
