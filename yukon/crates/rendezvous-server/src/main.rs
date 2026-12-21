use std::env;
use std::process::ExitCode;

use rendezvous_server::config::{load_auth_hosts, parse_args, CliAction, USAGE};
use rendezvous_server::server::run_server;
use rendezvous_server::state::ServerState;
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
            let authorized_hosts = match load_auth_hosts(&config) {
                Ok(keys) => keys,
                Err(err) => {
                    eprintln!("rendezvous-server: failed to load --auth-hosts: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let listener = match TcpListener::bind(config.bind).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("rendezvous-server: failed to bind {}: {err}", config.bind);
                    return ExitCode::FAILURE;
                }
            };

            let state = ServerState::new(authorized_hosts);
            let auth_mode = match &state.authorized_hosts {
                Some(keys) => format!("auth_hosts={}", keys.len()),
                None => "auth_hosts=disabled".to_owned(),
            };
            println!(
                "rendezvous-server listening on {} ({auth_mode})",
                listener.local_addr().unwrap_or(config.bind)
            );

            tokio::select! {
                res = run_server(listener, state) => {
                    if let Err(err) = res {
                        eprintln!("rendezvous-server: server error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("rendezvous-server: shutting down");
                }
            }

            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("rendezvous-server: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
