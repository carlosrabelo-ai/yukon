use std::env;
use std::process::ExitCode;

const USAGE: &str = "\
remote-viewer - Yukon native remote desktop viewer

USAGE:
    remote-viewer --ip <ip:port>
    remote-viewer --server <ip:port> --id <host_id>
    remote-viewer --server <ip:port> --list

OPTIONS:
    --ip <ip:port>         Connect directly to a remote host
    --server <ip:port>     Rendezvous server address
    --id <host_id>         Target host identifier
    --list                 List online hosts registered on the rendezvous server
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

    eprintln!("remote-viewer: missing or unsupported arguments; run with --help");
    ExitCode::FAILURE
}
