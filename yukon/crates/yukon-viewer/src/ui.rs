use std::num::NonZeroU32;
use std::sync::Arc;

use softbuffer::{Context, Surface};
use tokio::sync::mpsc::UnboundedSender;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Fullscreen, Window, WindowId};
use yukon_proto::{KeyEvent, MouseButton, MouseMove, MouseScroll};

use crate::input::{
    map_mouse_button, map_mouse_scroll, normalize_cursor, process_key_input, KeyAction,
    LocalShortcut, ModifierFlags, VideoRect,
};
use crate::video::DecodedFrame;

/// Events delivered from the network/decode task to the `winit` UI thread.
#[derive(Debug)]
pub enum ViewerEvent {
    Frame(DecodedFrame),
    Disconnected(String),
}

/// Outbound protocol commands produced by user input on the `winit` window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingInput {
    MouseMove(MouseMove),
    MouseButton(MouseButton),
    MouseScroll(MouseScroll),
    KeyEvent(KeyEvent),
    Quit,
}

/// Renders an RGBA8 frame into a `softbuffer` XRGB (`0x00RRGGBB`) destination buffer,
/// preserving aspect ratio with black letterbox/pillarbox bars.
pub fn blit_rgba_to_xrgb(
    frame: &DecodedFrame,
    dst: &mut [u32],
    win_w: u32,
    win_h: u32,
) -> VideoRect {
    dst.fill(0x0000_0000);
    let rect = VideoRect::compute(win_w, win_h, frame.width, frame.height);
    if rect.w <= 0.0 || rect.h <= 0.0 || frame.width == 0 || frame.height == 0 {
        return rect;
    }

    let win_wu = win_w as usize;
    let win_hu = win_h as usize;
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;

    let x0 = (rect.x.floor() as usize).min(win_wu);
    let y0 = (rect.y.floor() as usize).min(win_hu);
    let x1 = ((rect.x + rect.w).ceil() as usize).min(win_wu);
    let y1 = ((rect.y + rect.h).ceil() as usize).min(win_hu);

    let dst_w = (x1.saturating_sub(x0)).max(1);
    let dst_h = (y1.saturating_sub(y0)).max(1);

    for dy in 0..dst_h {
        let sy = (dy * src_h / dst_h).min(src_h - 1);
        let src_row = sy * src_w * 4;
        let dst_row = (y0 + dy) * win_wu + x0;

        for dx in 0..dst_w {
            let sx = (dx * src_w / dst_w).min(src_w - 1);
            let s_idx = src_row + sx * 4;
            if s_idx + 2 < frame.rgba.len() && dst_row + dx < dst.len() {
                let r = u32::from(frame.rgba[s_idx]);
                let g = u32::from(frame.rgba[s_idx + 1]);
                let b = u32::from(frame.rgba[s_idx + 2]);
                dst[dst_row + dx] = (r << 16) | (g << 8) | b;
            }
        }
    }

    rect
}

struct ViewerApp {
    title: String,
    input_tx: UnboundedSender<OutgoingInput>,
    // Drop `surface` before `_context` and `window`.
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    _context: Option<Context<Arc<Window>>>,
    window: Option<Arc<Window>>,
    latest_frame: Option<DecodedFrame>,
    video_rect: VideoRect,
    modifiers: ModifierFlags,
    fullscreen: bool,
}

impl ViewerApp {
    fn new(title: String, input_tx: UnboundedSender<OutgoingInput>) -> Self {
        Self {
            title,
            input_tx,
            surface: None,
            _context: None,
            window: None,
            latest_frame: None,
            video_rect: VideoRect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            modifiers: ModifierFlags::default(),
            fullscreen: false,
        }
    }

    fn redraw(&mut self) {
        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
            return;
        };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };

        if surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };

        if let Some(frame) = &self.latest_frame {
            self.video_rect = blit_rgba_to_xrgb(frame, &mut buffer, size.width, size.height);
        } else {
            buffer.fill(0x0000_0000);
        }

        let _ = buffer.present();
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        } else {
            window.set_fullscreen(None);
        }
    }
}

impl ApplicationHandler<ViewerEvent> for ViewerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                eprintln!("yukon-viewer: failed to create window: {err}");
                event_loop.exit();
                return;
            }
        };

        let ctx = match Context::new(Arc::clone(&window)) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("yukon-viewer: failed to create framebuffer context: {err}");
                event_loop.exit();
                return;
            }
        };
        match Surface::new(&ctx, Arc::clone(&window)) {
            Ok(s) => {
                window.request_redraw();
                self.surface = Some(s);
                self._context = Some(ctx);
                self.window = Some(window);
            }
            Err(err) => {
                eprintln!("yukon-viewer: failed to create framebuffer surface: {err}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: ViewerEvent) {
        match event {
            ViewerEvent::Frame(frame) => {
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    self.video_rect =
                        VideoRect::compute(size.width, size.height, frame.width, frame.height);
                    self.latest_frame = Some(frame);
                    window.request_redraw();
                } else {
                    self.latest_frame = Some(frame);
                }
            }
            ViewerEvent::Disconnected(reason) => {
                eprintln!("yukon-viewer: {reason}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                let _ = self.input_tx.send(OutgoingInput::Quit);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(frame) = &self.latest_frame {
                    self.video_rect =
                        VideoRect::compute(size.width, size.height, frame.width, frame.height);
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = ModifierFlags::from(new_mods.state());
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(mm) = normalize_cursor(position.x, position.y, self.video_rect) {
                    let _ = self.input_tx.send(OutgoingInput::MouseMove(mm));
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                if let Some(mb) = map_mouse_button(button, pressed) {
                    let _ = self.input_tx.send(OutgoingInput::MouseButton(mb));
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(ms) = map_mouse_scroll(delta) {
                    let _ = self.input_tx.send(OutgoingInput::MouseScroll(ms));
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = event.physical_key {
                    match process_key_input(self.modifiers, code, pressed) {
                        KeyAction::Local(LocalShortcut::Quit) => {
                            let _ = self.input_tx.send(OutgoingInput::Quit);
                            event_loop.exit();
                        }
                        KeyAction::Local(LocalShortcut::ToggleFullscreen) => {
                            self.toggle_fullscreen();
                        }
                        KeyAction::Forward(ke) => {
                            let _ = self.input_tx.send(OutgoingInput::KeyEvent(ke));
                        }
                        KeyAction::Ignore => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// Runs the native `winit` + `softbuffer` viewer window on the calling (main) thread.
pub fn run_viewer_ui(
    event_loop: EventLoop<ViewerEvent>,
    title: String,
    input_tx: UnboundedSender<OutgoingInput>,
) -> Result<(), String> {
    let mut app = ViewerApp::new(title, input_tx);
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("event loop error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::blit_rgba_to_xrgb;
    use crate::video::DecodedFrame;

    #[test]
    fn test_blit_rgba_to_xrgb_preserves_aspect_ratio_letterbox() {
        // 4x2 (2:1) solid red frame into a 4x4 (1:1) window => top/bottom rows are black letterbox.
        let mut rgba = Vec::with_capacity(4 * 2 * 4);
        for _ in 0..(4 * 2) {
            rgba.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xFF]);
        }
        let frame = DecodedFrame {
            width: 4,
            height: 2,
            rgba,
        };
        let mut dst = vec![0xFFFF_FFFF; 4 * 4];
        let rect = blit_rgba_to_xrgb(&frame, &mut dst, 4, 4);

        assert!((rect.x - 0.0).abs() < 1e-6);
        assert!((rect.y - 1.0).abs() < 1e-6);
        assert!((rect.w - 4.0).abs() < 1e-6);
        assert!((rect.h - 2.0).abs() < 1e-6);

        // Top and bottom letterbox bars are black.
        assert!(dst[0..4].iter().all(|&p| p == 0x0000_0000));
        assert!(dst[12..16].iter().all(|&p| p == 0x0000_0000));
        // Middle two rows carry the XRGB pixel 0x00AABBCC.
        assert!(dst[4..12].iter().all(|&p| p == 0x00AA_BBCC));
    }
}
