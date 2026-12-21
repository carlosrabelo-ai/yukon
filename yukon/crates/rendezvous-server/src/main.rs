use std::env;
use std::process::ExitCode;

const USAGE: &str = "\
rendezvous-server - Yukon rendezvous registry and zero-copy relay

USAGE:
    rendezvous-server --bind <ip:port> [--auth-hosts <file>]

OPTIONS:
    --bind <ip:port>       Local address to listen on
    --auth-hosts <file>    Path to authorized host Ed25519 public keys
    -h, --help             Print help information
    -V, --version          Print version information
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!(
            "{} {} (proto magic 0x{:02X})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            proto::PROTOCOL_MAGIC
        );
        return ExitCode::SUCCESS;
    }

    eprintln!("rendezvous-server: missing or unsupported arguments; run with --help");
    ExitCode::FAILURE
}
