use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::net::{HostState, VideoFramePacket, ViewerCommand};
use crate::platform::{EncodedPacket, HostError, InputInjector, ScreenCapturer, VideoEncoder};

/// Dispatches a single decrypted viewer command to the input injector or keyframe request flag.
pub fn dispatch_viewer_command(
    cmd: ViewerCommand,
    injector: &mut dyn InputInjector,
    keyframe_flag: &AtomicBool,
) -> Result<(), HostError> {
    let allow_all = AtomicBool::new(true);
    dispatch_viewer_command_gated(cmd, injector, keyframe_flag, &allow_all)
}

/// Dispatches a viewer command while honoring the live `allow_input` view-only gate.
///
/// `RequestKeyframe` is always honored even when `allow_input` is `false`.
pub fn dispatch_viewer_command_gated(
    cmd: ViewerCommand,
    injector: &mut dyn InputInjector,
    keyframe_flag: &AtomicBool,
    allow_input: &AtomicBool,
) -> Result<(), HostError> {
    match cmd {
        ViewerCommand::RequestKeyframe => {
            keyframe_flag.store(true, Ordering::SeqCst);
            Ok(())
        }
        ViewerCommand::MouseMove(mv) => {
            if !allow_input.load(Ordering::SeqCst) {
                return Ok(());
            }
            injector.mouse_move(mv.x, mv.y)
        }
        ViewerCommand::MouseButton(btn) => {
            if !allow_input.load(Ordering::SeqCst) {
                return Ok(());
            }
            injector.mouse_button(btn.button, btn.state != 0)
        }
        ViewerCommand::MouseScroll(sc) => {
            if !allow_input.load(Ordering::SeqCst) {
                return Ok(());
            }
            injector.mouse_scroll(sc.dx, sc.dy)
        }
        ViewerCommand::KeyEvent(key) => {
            if !allow_input.load(Ordering::SeqCst) {
                return Ok(());
            }
            injector.key_event(key.scancode, key.state != 0)
        }
    }
}

/// Continuously consumes decrypted viewer commands and applies them to the platform input injector.
pub async fn run_input_loop(
    mut cmd_rx: mpsc::Receiver<ViewerCommand>,
    mut injector: Box<dyn InputInjector>,
    keyframe_flag: Arc<AtomicBool>,
    allow_input: Arc<AtomicBool>,
) {
    while let Some(cmd) = cmd_rx.recv().await {
        if let Err(err) =
            dispatch_viewer_command_gated(cmd, injector.as_mut(), &keyframe_flag, &allow_input)
        {
            eprintln!("yukon-host: input dispatch error: {err}");
        }
    }
}

/// Runs screen capture and H.264 encoding strictly while `state.active_viewer_count() >= 1`.
pub async fn run_capture_loop(
    state: Arc<HostState>,
    fps: u32,
    keyframe_flag: Arc<AtomicBool>,
    capturer: Box<dyn ScreenCapturer>,
    encoder: Box<dyn VideoEncoder>,
) {
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    let origin = Instant::now();
    let mut worker_pair = Some((capturer, encoder));

    loop {
        if state.active_viewer_count() == 0 {
            if let Some((mut cap, enc)) = worker_pair.take() {
                let Ok((cap, enc)) = tokio::task::spawn_blocking(move || {
                    cap.on_idle();
                    (cap, enc)
                })
                .await
                else {
                    break;
                };
                worker_pair = Some((cap, enc));
            }
            state.viewer_notify.notified().await;
            keyframe_flag.store(true, Ordering::SeqCst);
            continue;
        }

        let Some((mut cap, mut enc)) = worker_pair.take() else {
            break;
        };

        let tick_start = Instant::now();
        let pending_switch = state
            .pending_monitor_switch
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let kf_flag = Arc::clone(&keyframe_flag);
        let monitors_handle = Arc::clone(&state.monitors);
        let joined = tokio::task::spawn_blocking(move || {
            if let Some(sel) = pending_switch {
                match cap.select_monitor(sel) {
                    Ok(()) => {
                        kf_flag.store(true, Ordering::SeqCst);
                        if let Ok(mut guard) = monitors_handle.lock() {
                            *guard = cap.list_monitors();
                        }
                    }
                    Err(err) => {
                        eprintln!("yukon-host: monitor switch failed: {err}");
                    }
                }
            }
            let step = match cap.capture_frame() {
                Ok(Some(frame)) => {
                    let force_keyframe = kf_flag.swap(false, Ordering::SeqCst);
                    match enc.encode(&frame, force_keyframe) {
                        Ok(encoded) => Ok(Some(encoded)),
                        Err(err) => Err(err),
                    }
                }
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            };
            (cap, enc, step)
        })
        .await;

        let Ok((cap, enc, step)) = joined else {
            break;
        };
        worker_pair = Some((cap, enc));

        let mut produced_frame = false;
        match step {
            Ok(Some(encoded)) => {
                produced_frame = true;
                let timestamp_us = (origin.elapsed().as_micros() & 0xFFFF_FFFF) as u32;
                let packet = match encoded {
                    EncodedPacket::Keyframe(data) => VideoFramePacket {
                        is_keyframe: true,
                        timestamp_us,
                        data,
                    },
                    EncodedPacket::Delta(data) => VideoFramePacket {
                        is_keyframe: false,
                        timestamp_us,
                        data,
                    },
                };
                let _ = state.video_tx.send(packet);
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("yukon-host: {err}");
            }
        }

        let target_wait = if produced_frame {
            frame_interval
        } else {
            frame_interval.min(Duration::from_millis(10))
        };
        let elapsed = tick_start.elapsed();
        if let Some(remaining) = target_wait.checked_sub(elapsed) {
            tokio::select! {
                _ = tokio::time::sleep(remaining) => {}
                _ = state.viewer_notify.notified() => {}
            }
        } else {
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::time::timeout;
    use yukon_proto::{KeyEvent, MouseButton, MouseMove, MouseScroll};

    use super::{dispatch_viewer_command, dispatch_viewer_command_gated, run_capture_loop};
    use crate::config::MonitorSelection;
    use crate::net::{HostState, ViewerCommand};
    use crate::platform::openh264_enc::OpenH264Encoder;
    use crate::platform::{CapturedFrame, HostError, InputInjector, MonitorInfo, ScreenCapturer};

    struct CountingCapturer {
        calls: Arc<AtomicUsize>,
        width: u32,
        height: u32,
        seed: u8,
        switches: Arc<AtomicUsize>,
    }

    impl CountingCapturer {
        fn new(calls: Arc<AtomicUsize>, width: u32, height: u32) -> Self {
            Self {
                calls,
                width,
                height,
                seed: 0,
                switches: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ScreenCapturer for CountingCapturer {
        fn dimensions(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        fn list_monitors(&self) -> Vec<MonitorInfo> {
            vec![
                MonitorInfo {
                    index: 0,
                    name: "MON-0".into(),
                    x: 0,
                    y: 0,
                    width: 160,
                    height: 120,
                },
                MonitorInfo {
                    index: 1,
                    name: "MON-1".into(),
                    x: 160,
                    y: 0,
                    width: 192,
                    height: 128,
                },
            ]
        }

        fn select_monitor(&mut self, selection: MonitorSelection) -> Result<(), HostError> {
            self.switches.fetch_add(1, Ordering::SeqCst);
            match selection {
                MonitorSelection::Index(1) => {
                    self.width = 192;
                    self.height = 128;
                }
                _ => {
                    self.width = 160;
                    self.height = 120;
                }
            }
            Ok(())
        }

        fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seed = self.seed.wrapping_add(1);
            let mut rgba = vec![0u8; (self.width * self.height * 4) as usize];
            for (i, byte) in rgba.iter_mut().enumerate() {
                *byte = self.seed.wrapping_add((i % 251) as u8);
            }
            Ok(Some(CapturedFrame {
                width: self.width,
                height: self.height,
                rgba,
            }))
        }
    }

    #[derive(Default)]
    struct RecordingInjector {
        moves: Vec<(u16, u16)>,
        buttons: Vec<(u8, bool)>,
        scrolls: Vec<(i16, i16)>,
        keys: Vec<(u16, bool)>,
    }

    impl InputInjector for RecordingInjector {
        fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError> {
            self.moves.push((x_norm, y_norm));
            Ok(())
        }

        fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError> {
            self.buttons.push((button, pressed));
            Ok(())
        }

        fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError> {
            self.scrolls.push((dx, dy));
            Ok(())
        }

        fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError> {
            self.keys.push((scancode, pressed));
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_pipeline_idle_with_zero_viewers() {
        let (state, _cmd_rx) = HostState::new(HashSet::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let capturer = Box::new(CountingCapturer::new(Arc::clone(&calls), 160, 120));
        let encoder = Box::new(OpenH264Encoder::new(30, 1_000_000).unwrap());
        let keyframe_flag = Arc::new(AtomicBool::new(false));

        let handle = tokio::spawn(run_capture_loop(
            Arc::clone(&state),
            60,
            keyframe_flag,
            capturer,
            encoder,
        ));

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        handle.abort();
    }

    #[tokio::test]
    async fn test_pipeline_emits_keyframe_on_viewer_join_and_request() {
        let (state, _cmd_rx) = HostState::new(HashSet::new());
        let mut video_rx = state.video_tx.subscribe();
        let calls = Arc::new(AtomicUsize::new(0));
        let capturer = Box::new(CountingCapturer::new(Arc::clone(&calls), 160, 120));
        let encoder = Box::new(OpenH264Encoder::new(30, 1_000_000).unwrap());
        let keyframe_flag = Arc::new(AtomicBool::new(false));

        let handle = tokio::spawn(run_capture_loop(
            Arc::clone(&state),
            60,
            Arc::clone(&keyframe_flag),
            capturer,
            encoder,
        ));

        // Simulate authenticated viewer joining.
        state.active_viewers.store(1, Ordering::SeqCst);
        state.viewer_notify.notify_waiters();

        let first = timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(first.is_keyframe);
        assert!(!first.data.is_empty());

        // Trigger explicit RequestKeyframe and verify another keyframe arrives.
        keyframe_flag.store(true, Ordering::SeqCst);
        let mut saw_requested_kf = false;
        for _ in 0..5 {
            let pkt = timeout(Duration::from_secs(2), video_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if pkt.is_keyframe {
                saw_requested_kf = true;
                break;
            }
        }
        assert!(saw_requested_kf);

        // Simulate last viewer disconnecting and verify capture stops.
        state.active_viewers.store(0, Ordering::SeqCst);
        state.viewer_notify.notify_waiters();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let count_after_pause = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(calls.load(Ordering::SeqCst), count_after_pause);

        handle.abort();
    }

    #[test]
    fn test_input_dispatch_forwards_normalized_events() {
        let mut injector = RecordingInjector::default();
        let kf = AtomicBool::new(false);

        dispatch_viewer_command(ViewerCommand::RequestKeyframe, &mut injector, &kf).unwrap();
        assert!(kf.load(Ordering::SeqCst));

        dispatch_viewer_command(
            ViewerCommand::MouseMove(MouseMove { x: 1000, y: 65535 }),
            &mut injector,
            &kf,
        )
        .unwrap();
        dispatch_viewer_command(
            ViewerCommand::MouseButton(MouseButton {
                button: 1,
                state: 1,
            }),
            &mut injector,
            &kf,
        )
        .unwrap();
        dispatch_viewer_command(
            ViewerCommand::MouseScroll(MouseScroll { dx: -120, dy: 120 }),
            &mut injector,
            &kf,
        )
        .unwrap();
        dispatch_viewer_command(
            ViewerCommand::KeyEvent(KeyEvent {
                scancode: 0x001E,
                state: 1,
            }),
            &mut injector,
            &kf,
        )
        .unwrap();

        assert_eq!(injector.moves, vec![(1000, 65535)]);
        assert_eq!(injector.buttons, vec![(1, true)]);
        assert_eq!(injector.scrolls, vec![(-120, 120)]);
        assert_eq!(injector.keys, vec![(0x001E, true)]);
    }

    #[test]
    fn test_input_dispatch_respects_view_only_gate_while_allowing_keyframe() {
        let mut injector = RecordingInjector::default();
        let kf = AtomicBool::new(false);
        let allow_input = AtomicBool::new(false);

        // View-only mode must drop mouse and keyboard events but still honor RequestKeyframe.
        dispatch_viewer_command_gated(
            ViewerCommand::RequestKeyframe,
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        assert!(kf.load(Ordering::SeqCst));

        dispatch_viewer_command_gated(
            ViewerCommand::MouseMove(MouseMove { x: 100, y: 200 }),
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        dispatch_viewer_command_gated(
            ViewerCommand::MouseButton(MouseButton {
                button: 1,
                state: 1,
            }),
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        dispatch_viewer_command_gated(
            ViewerCommand::MouseScroll(MouseScroll { dx: 0, dy: 120 }),
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        dispatch_viewer_command_gated(
            ViewerCommand::KeyEvent(KeyEvent {
                scancode: 30,
                state: 1,
            }),
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        assert!(injector.moves.is_empty());
        assert!(injector.buttons.is_empty());
        assert!(injector.scrolls.is_empty());
        assert!(injector.keys.is_empty());

        // Enabling input live allows subsequent events through immediately.
        allow_input.store(true, Ordering::SeqCst);
        dispatch_viewer_command_gated(
            ViewerCommand::KeyEvent(KeyEvent {
                scancode: 30,
                state: 1,
            }),
            &mut injector,
            &kf,
            &allow_input,
        )
        .unwrap();
        assert_eq!(injector.keys, vec![(30, true)]);
    }

    #[tokio::test]
    async fn test_pipeline_live_monitor_switch_forces_keyframe() {
        let (state, _cmd_rx) = HostState::new(HashSet::new());
        let mut video_rx = state.video_tx.subscribe();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut raw_cap = CountingCapturer::new(Arc::clone(&calls), 160, 120);
        let switches = Arc::clone(&raw_cap.switches);
        raw_cap.seed = 7;
        let capturer = Box::new(raw_cap);
        let encoder = Box::new(OpenH264Encoder::new(30, 1_000_000).unwrap());
        let keyframe_flag = Arc::new(AtomicBool::new(false));

        let handle = tokio::spawn(run_capture_loop(
            Arc::clone(&state),
            60,
            keyframe_flag,
            capturer,
            encoder,
        ));

        state.active_viewers.store(1, Ordering::SeqCst);
        state.viewer_notify.notify_waiters();

        // Drain initial keyframe + one delta.
        let first = timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(first.is_keyframe);

        // Request live monitor switch to index 1 (192x128) and verify a fresh keyframe arrives.
        state.request_monitor_switch(MonitorSelection::Index(1));
        let mut saw_switch_keyframe = false;
        for _ in 0..8 {
            let pkt = timeout(Duration::from_secs(2), video_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if switches.load(Ordering::SeqCst) >= 1 && pkt.is_keyframe {
                saw_switch_keyframe = true;
                break;
            }
        }
        assert!(saw_switch_keyframe);
        assert_eq!(switches.load(Ordering::SeqCst), 1);
        assert_eq!(state.monitors.lock().unwrap().len(), 2);

        handle.abort();
    }
}
