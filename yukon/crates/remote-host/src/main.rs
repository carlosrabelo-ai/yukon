use std::env;
use std::process::ExitCode;

use proto::encode_hex;
use remote_host::config::{load_identity, parse_args, CliAction, USAGE};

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
                proto::PROTOCOL_MAGIC
            );
            ExitCode::SUCCESS
        }
        Ok(CliAction::Run(config)) => match load_identity(&config) {
            Ok(identity) => {
                println!(
                    "remote-host ready on {} (fps={}, bitrate={}, pub={}, authorized_keys={})",
                    config.listen,
                    config.fps,
                    config.bitrate,
                    encode_hex(identity.signing_key.verifying_key().as_bytes()),
                    identity.authorized_keys.len()
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("remote-host: failed to load identity: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("remote-host: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
