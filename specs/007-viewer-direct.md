# 007 — Remote viewer direct mode

- Status: `implementing`
- Depends on: `004`, `006`

## Goal

Deliver the native `remote-viewer` binary in direct IP mode (`--ip <ip:port>`) with `winit` windowing, framebuffer presentation, static `openh264` decoding (YUV420p → RGBA), viewport-normalized input forwarding, and local shortcut interception — completing the first end-to-end IP-to-IP remote desktop slice.

## Invariants

From [000-constitution.md](000-constitution.md):
- Forbidden UI frameworks (`egui`, `iced`, `gtk`, `qt`, Tauri, WebView, Electron) must not be used; windowing uses `winit` and presentation uses `softbuffer` (or `pixels` / `wgpu`).
- H.264 decoding uses static `openh264` (no external FFmpeg).
- Local shortcuts `Ctrl+Alt+Shift+Q` (quit) and `Ctrl+Alt+Shift+F` (fullscreen) are intercepted locally and never sent to the host.

## Behavior

### CLI (`crates/remote-viewer/src/main.rs`)
```text
remote-viewer --ip <ip:port>
```
- Loads or generates `viewer.key` / `viewer.pub` on first run.
- Connects TCP (`TCP_NODELAY = true`) directly to `<ip:port>` and runs `proto::handshake::initiate_handshake`.

### Video Decode & Rendering (`crates/remote-viewer/src/video.rs`, `ui.rs`)
- Decodes incoming `VideoKeyframe` (`0x20`) and `VideoDelta` (`0x21`) with `openh264::decoder::Decoder`.
- Converts decoded YUV420p planes to RGBA/XRGB framebuffer and presents via `softbuffer` (or `pixels` / `wgpu`) inside a `winit` window.
- Computes letterboxed/pillarboxed active video rectangle `VideoRect { x, y, w, h }` preserving aspect ratio.

### Normalized Input & Local Shortcuts (`crates/remote-viewer/src/input.rs`)
- Maps cursor position `(px, py)` inside `VideoRect` to normalized `(u16, u16)` in `0..=65535`:
  - `x_norm = (((px - rect.x) / rect.w).clamp(0.0, 1.0) * 65535.0).round() as u16`
  - `y_norm = (((py - rect.y) / rect.h).clamp(0.0, 1.0) * 65535.0).round() as u16`
- Intercepts before sending `KeyEvent`:
  - `Ctrl + Alt + Shift + Q` → closes session and exits event loop cleanly.
  - `Ctrl + Alt + Shift + F` → toggles `winit` borderless fullscreen.
- Forwards all other mouse/scroll/keyboard events over the encrypted stream.

## Acceptance

- Human checkpoint: start `remote-host --listen 127.0.0.1:21118` and connect with `remote-viewer --ip 127.0.0.1:21118`; a native `winit` window renders live H.264 video and forwards mouse/keyboard input while `Ctrl+Alt+Shift+Q` and `Ctrl+Alt+Shift+F` work locally.
- Unit tests:
  - `crates/remote-viewer/src/input.rs`: `test_mouse_normalization_within_letterboxed_rect`, `test_local_shortcuts_intercepted`.
  - `crates/remote-viewer/src/video.rs`: `test_openh264_decode_yuv420p_to_rgba`.
- `make quality` exits `0`.

## Out of scope

- `rendezvous-server` (`008`).
- Smart Connect (`--server --id` with 400ms timeout + relay fallback) and `--server --list` (`009`).

## Tasks

Check a box only in the change that implements that task. One change implements one task and stops. Set this spec to `done` in [INDEX.md](INDEX.md) only when every box is checked. Prefer one git commit per task.

- [x] 007.1 Implement `remote-viewer` direct CLI and E2E connection — parse `--ip`, load/generate `viewer.key`/`viewer.pub`, connect with `TCP_NODELAY = true`, and run `initiate_handshake`.
- [x] 007.2 Implement `openh264` decoder and YUV420p → RGBA converter — add `crates/remote-viewer/src/video.rs` with unit test decoding an encoded keyframe.
- [ ] 007.3 Implement `winit` + framebuffer UI, normalized input, and local shortcuts — render frames preserving aspect ratio, normalize mouse coordinates to `VideoRect`, and intercept `Ctrl+Alt+Shift+Q` and `Ctrl+Alt+Shift+F` with unit tests.
