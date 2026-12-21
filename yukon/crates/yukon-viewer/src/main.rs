use std::env;
use std::process::ExitCode;
use std::thread;

use tokio::net::TcpStream;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use winit::event_loop::{EventLoop, EventLoopProxy};
use yukon_proto::{EncryptedStream, PacketType};
use yukon_viewer::config::{
    parse_args, prompt_secret, resolve_auth, CliAction, ConnectMode, USAGE,
};
use yukon_viewer::connect::{
    connect_direct_with_auth, connect_smart_with_auth, list_online_hosts, ConnectTransport,
};
use yukon_viewer::ui::{run_viewer_ui, OutgoingInput, ViewerEvent};
use yukon_viewer::video::VideoDecoder;

async fn run_network_session(
    stream: EncryptedStream<TcpStream>,
    proxy: EventLoopProxy<ViewerEvent>,
    mut input_rx: UnboundedReceiver<OutgoingInput>,
) {
    let (mut reader, mut writer) = stream.split_with(TcpStream::into_split);

    if let Err(err) = writer
        .send_packet(PacketType::RequestKeyframe, 0, &[])
        .await
    {
        let _ = proxy.send_event(ViewerEvent::Disconnected(format!(
            "failed to request initial keyframe: {err}"
        )));
        return;
    }

    let mut decoder = match VideoDecoder::new() {
        Ok(dec) => dec,
        Err(err) => {
            let _ = proxy.send_event(ViewerEvent::Disconnected(format!(
                "failed to initialize video decoder: {err}"
            )));
            return;
        }
    };

    let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<(u32, Vec<u8>)>();

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                maybe_input = input_rx.recv() => {
                    let Some(input) = maybe_input else {
                        break;
                    };
                    let send_res = match input {
                        OutgoingInput::MouseMove(mm) => {
                            writer.send_packet(PacketType::MouseMove, 0, &mm.encode()).await
                        }
                        OutgoingInput::MouseButton(mb) => {
                            writer.send_packet(PacketType::MouseButton, 0, &mb.encode()).await
                        }
                        OutgoingInput::MouseScroll(ms) => {
                            writer.send_packet(PacketType::MouseScroll, 0, &ms.encode()).await
                        }
                        OutgoingInput::KeyEvent(ke) => {
                            writer.send_packet(PacketType::KeyEvent, 0, &ke.encode()).await
                        }
                        OutgoingInput::Quit => break,
                    };
                    if send_res.is_err() {
                        break;
                    }
                }
                maybe_pong = pong_rx.recv() => {
                    let Some((ts, body)) = maybe_pong else {
                        break;
                    };
                    if writer.send_packet(PacketType::Pong, ts, &body).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    loop {
        match reader.recv_packet().await {
            Ok((header, body)) => match header.msg_type {
                PacketType::VideoKeyframe | PacketType::VideoDelta => match decoder.decode(&body) {
                    Ok(Some(frame)) => {
                        if proxy.send_event(ViewerEvent::Frame(frame)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("yukon-viewer: video decode error: {err}");
                    }
                },
                PacketType::Ping => {
                    let _ = pong_tx.send((header.timestamp_us, body));
                }
                _ => {}
            },
            Err(err) => {
                let _ =
                    proxy.send_event(ViewerEvent::Disconnected(format!("session closed: {err}")));
                break;
            }
        }
    }

    writer_task.abort();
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
        Ok(CliAction::List { server }) => {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("yukon-viewer: failed to initialize runtime: {err}");
                    return ExitCode::FAILURE;
                }
            };

            match rt.block_on(list_online_hosts(server)) {
                Ok(hosts) => {
                    for id in hosts {
                        println!("{id}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("yukon-viewer: failed to query {server}: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(CliAction::Run(config)) => {
            let mut prompt = |msg: &str| prompt_secret(msg);
            let auth = match resolve_auth(&config, &mut prompt) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("yukon-viewer: failed to load credentials: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let title = match &config.mode {
                ConnectMode::Direct(ip) => {
                    println!("yukon-viewer connecting to {ip}...");
                    format!("Yukon — {ip}")
                }
                ConnectMode::SmartConnect { server, host_id } => {
                    println!("yukon-viewer connecting to '{host_id}' via {server}...");
                    format!("Yukon — {host_id}")
                }
            };

            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("yukon-viewer: failed to initialize runtime: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let stream = match &config.mode {
                ConnectMode::Direct(addr) => {
                    match rt.block_on(connect_direct_with_auth(*addr, &auth, &mut prompt)) {
                        Ok(s) => s,
                        Err(err) => {
                            eprintln!("yukon-viewer: failed to connect to {addr}: {err}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
                ConnectMode::SmartConnect { server, host_id } => {
                    match rt.block_on(connect_smart_with_auth(
                        *server,
                        host_id,
                        &auth,
                        &mut prompt,
                    )) {
                        Ok((s, transport)) => {
                            match transport {
                                ConnectTransport::Direct(ep) => {
                                    println!(
                                        "yukon-viewer: connected directly to '{host_id}' via {ep}"
                                    );
                                }
                                ConnectTransport::Relay(srv) => {
                                    println!(
                                        "yukon-viewer: connected to '{host_id}' via zero-copy relay {srv}"
                                    );
                                }
                            }
                            s
                        }
                        Err(err) => {
                            eprintln!(
                                "yukon-viewer: failed to connect to '{host_id}' via {server}: {err}"
                            );
                            return ExitCode::FAILURE;
                        }
                    }
                }
            };

            let event_loop = match EventLoop::<ViewerEvent>::with_user_event().build() {
                Ok(el) => el,
                Err(err) => {
                    eprintln!("yukon-viewer: failed to create event loop: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let proxy = event_loop.create_proxy();
            let (input_tx, input_rx) = mpsc::unbounded_channel();

            thread::spawn(move || {
                rt.block_on(run_network_session(stream, proxy, input_rx));
            });

            if let Err(err) = run_viewer_ui(event_loop, title, input_tx) {
                eprintln!("yukon-viewer: {err}");
                return ExitCode::FAILURE;
            }

            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("yukon-viewer: {err}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
