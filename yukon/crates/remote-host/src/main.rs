use std::env;
use std::process::ExitCode;

use proto::encode_hex;
use remote_host::config::{load_identity, parse_args, CliAction, USAGE};
use remote_host::net::{run_direct_listener, HostState};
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
            tokio::spawn(async move { while cmd_rx.recv().await.is_some() {} });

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
