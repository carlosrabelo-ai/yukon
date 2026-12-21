use std::env;
use std::process::ExitCode;

const USAGE: &str = "\
remote-host - Yukon remote desktop host agent

USAGE:
    remote-host --listen <ip:port> [--server <ip:port> --id <host_id>] [--fps <u32>] [--bitrate <u32>]

OPTIONS:
    --listen <ip:port>     Local address for direct viewer connections
    --server <ip:port>     Optional rendezvous server address
    --id <host_id>         Host identifier registered on the rendezvous server
    --fps <u32>            Target frames per second (default: 30)
    --bitrate <u32>        Target video bitrate in bps (default: 2000000)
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

    eprintln!("remote-host: missing or unsupported arguments; run with --help");
    ExitCode::FAILURE
}
