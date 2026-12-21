use std::env;
use std::process::ExitCode;

use proto::{encode_hex, PacketType};
use remote_viewer::config::{load_identity, parse_args, CliAction, USAGE};
use remote_viewer::connect::connect_direct;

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
            let signing_key = match load_identity(&config) {
                Ok(key) => key,
                Err(err) => {
                    eprintln!("remote-viewer: failed to load identity: {err}");
                    return ExitCode::FAILURE;
                }
            };

            println!(
                "remote-viewer connecting to {} (pub={})",
                config.ip,
                encode_hex(signing_key.verifying_key().as_bytes())
            );

            let mut stream = match connect_direct(config.ip, &signing_key).await {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("remote-viewer: failed to connect to {}: {err}", config.ip);
                    return ExitCode::FAILURE;
                }
            };

            if let Err(err) = stream
                .send_packet(PacketType::RequestKeyframe, 0, &[])
                .await
            {
                eprintln!("remote-viewer: failed to request keyframe: {err}");
                return ExitCode::FAILURE;
            }

            loop {
                tokio::select! {
                    packet = stream.recv_packet() => {
                        match packet {
                            Ok((header, body)) => {
                                if header.msg_type == PacketType::Ping {
                                    let _ = stream
                                        .send_packet(PacketType::Pong, header.timestamp_us, &body)
                                        .await;
                                }
                            }
                            Err(err) => {
                                eprintln!("remote-viewer: session ended: {err}");
                                break;
                            }
                        }
                    }
                    _ = tokio::signal::ctrl_c() => {
                        eprintln!("remote-viewer: shutting down");
                        break;
                    }
                }
            }

            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("remote-viewer: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
