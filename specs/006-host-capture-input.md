# 006 — Remote host capture and input

- Status: `implementing`
- Depends on: `005`

## Goal

Implement trait-based, `#[cfg(target_os)]`-dispatched screen capture, H.264 video encoding, and input injection in `remote-host`, running capture/encode strictly on demand when at least one viewer is authenticated.

## Invariants

From [000-constitution.md](000-constitution.md):
- No external FFmpeg dependency.
- H.264 encoding uses Baseline profile, no B-frames, zerolatency, emitting Annex-B `VideoKeyframe` (IDR + SPS/PPS) and `VideoDelta` (P-frame).
- Capture and encoding pause completely when `active_viewers == 0`.
- Platform implementations are isolated behind traits and `#[cfg(target_os = "windows")]` / `#[cfg(target_os = "linux")]`.

## Behavior

### Core Traits (`crates/remote-host/src/platform/mod.rs`)
```rust
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub enum EncodedPacket {
    Keyframe(Vec<u8>),
    Delta(Vec<u8>),
}

pub trait ScreenCapturer: Send {
    fn dimensions(&self) -> (u32, u32);
    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError>;
}

pub trait VideoEncoder: Send {
    fn encode(&mut self, frame: &CapturedFrame, force_keyframe: bool) -> Result<EncodedPacket, HostError>;
}

pub trait InputInjector: Send {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError>;
    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError>;
    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError>;
    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError>;
}
```

### Platform Backends
- **Linux (`#[cfg(target_os = "linux")]`)**:
  - `ScreenCapturer`: X11 MIT-SHM (with PipeWire portal option / fallback).
  - `VideoEncoder`: VA-API hardware encoder when available, falling back cleanly to `openh264` software encoder (Baseline, no B-frames, zerolatency, configured with `--fps` and `--bitrate`).
  - `InputInjector`: `/dev/uinput` via `evdev` or X11 XTest.
- **Windows (`#[cfg(target_os = "windows")]`)**:
  - `ScreenCapturer`: `IDXGIOutputDuplication` (DXGI Desktop Duplication API).
  - `VideoEncoder`: Media Foundation H.264 hardware encoder with `openh264` software fallback.
  - `InputInjector`: Win32 `SendInput` with `MOUSEEVENTF_ABSOLUTE` mapping `0..=65535` directly.

### On-Demand Pipeline (`crates/remote-host/src/pipeline.rs`)
- Waits on a `Notify` signal whenever `active_viewers == 0` (zero capture/encode CPU usage while idle).
- When `active_viewers >= 1`:
  - Captures at `--fps` cadence, converts RGBA → YUV420p if needed by encoder, encodes H.264, and broadcasts `VideoKeyframe` (`0x20`) or `VideoDelta` (`0x21`) to all authenticated viewers.
  - Sets `force_keyframe = true` whenever a new viewer joins or `RequestKeyframe` (`0x22`) is received.
- Dispatches decrypted `MouseMove` (`0x30`), `MouseButton` (`0x31`), `MouseScroll` (`0x32`), and `KeyEvent` (`0x33`) packets to `InputInjector`.

## Acceptance

- Unit tests in `crates/remote-host/src/pipeline.rs`:
  - `test_pipeline_idle_with_zero_viewers`
  - `test_pipeline_emits_keyframe_on_viewer_join_and_request`
  - `test_input_dispatch_forwards_normalized_events`
- `make quality` exits `0`.

## Out of scope

- `remote-viewer` direct client (`007`).
- `rendezvous-server` (`008`) and rendezvous integration (`009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 006.1 Define platform traits and `openh264` encoder — create `ScreenCapturer`, `VideoEncoder`, `InputInjector` traits and static `openh264` Baseline zerolatency encoder with unit test.
- [x] 006.2 Implement Linux backend (`#[cfg(target_os = "linux")]`) — implement X11 MIT-SHM capturer, VA-API/`openh264` encoder selection, and `/dev/uinput` or XTest input injector.
- [ ] 006.3 Implement Windows backend (`#[cfg(target_os = "windows")]`) — implement `IDXGIOutputDuplication` capturer, Media Foundation H.264 (with `openh264` fallback), and `SendInput` (`MOUSEEVENTF_ABSOLUTE`) injector.
- [ ] 006.4 Wire on-demand capture/encode and input pipeline — connect `active_viewers` gating, `RequestKeyframe` handling, and input dispatch in `crates/remote-host/src/pipeline.rs` with unit tests.
