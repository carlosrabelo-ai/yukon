use winit::event::{MouseButton as WinitMouseButton, MouseScrollDelta};
use winit::keyboard::{KeyCode, ModifiersState};
use yukon_proto::{KeyEvent, MouseButton, MouseMove, MouseScroll};

/// Active letterboxed/pillarboxed video rectangle inside the viewer window (physical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl VideoRect {
    /// Computes the aspect-ratio-preserving video rectangle inside a window of `(win_w, win_h)`.
    #[must_use]
    pub fn compute(win_w: u32, win_h: u32, frame_w: u32, frame_h: u32) -> Self {
        if win_w == 0 || win_h == 0 || frame_w == 0 || frame_h == 0 {
            return Self {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            };
        }

        let win_wf = f64::from(win_w);
        let win_hf = f64::from(win_h);
        let frame_aspect = f64::from(frame_w) / f64::from(frame_h);
        let win_aspect = win_wf / win_hf;

        if win_aspect > frame_aspect {
            // Pillarbox: match height, center horizontally.
            let h = win_hf;
            let w = h * frame_aspect;
            let x = (win_wf - w) * 0.5;
            Self { x, y: 0.0, w, h }
        } else {
            // Letterbox: match width, center vertically.
            let w = win_wf;
            let h = w / frame_aspect;
            let y = (win_hf - h) * 0.5;
            Self { x: 0.0, y, w, h }
        }
    }
}

/// Maps physical cursor coordinates `(px, py)` into normalized `(0..=65535, 0..=65535)` inside `rect`.
#[must_use]
pub fn normalize_cursor(px: f64, py: f64, rect: VideoRect) -> Option<MouseMove> {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }

    let x_norm = (((px - rect.x) / rect.w).clamp(0.0, 1.0) * 65535.0).round() as u16;
    let y_norm = (((py - rect.y) / rect.h).clamp(0.0, 1.0) * 65535.0).round() as u16;
    Some(MouseMove {
        x: x_norm,
        y: y_norm,
    })
}

/// Active modifier keys tracked by the viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierFlags {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl From<ModifiersState> for ModifierFlags {
    fn from(state: ModifiersState) -> Self {
        Self {
            ctrl: state.control_key(),
            alt: state.alt_key(),
            shift: state.shift_key(),
        }
    }
}

/// Local viewer shortcuts intercepted before forwarding keyboard events to the remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalShortcut {
    Quit,
    ToggleFullscreen,
}

/// Result of processing a keyboard event in the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Local(LocalShortcut),
    Forward(KeyEvent),
    Ignore,
}

/// Evaluates a keyboard input event, intercepting `Ctrl+Alt+Shift+Q` and `Ctrl+Alt+Shift+F` locally.
#[must_use]
pub fn process_key_input(modifiers: ModifierFlags, code: KeyCode, pressed: bool) -> KeyAction {
    if modifiers.ctrl && modifiers.alt && modifiers.shift {
        match code {
            KeyCode::KeyQ => {
                return if pressed {
                    KeyAction::Local(LocalShortcut::Quit)
                } else {
                    KeyAction::Ignore
                };
            }
            KeyCode::KeyF => {
                return if pressed {
                    KeyAction::Local(LocalShortcut::ToggleFullscreen)
                } else {
                    KeyAction::Ignore
                };
            }
            _ => {}
        }
    }

    match keycode_to_evdev(code) {
        Some(scancode) => KeyAction::Forward(KeyEvent {
            scancode,
            state: u8::from(pressed),
        }),
        None => KeyAction::Ignore,
    }
}

/// Converts a `winit` mouse button into the protocol `MouseButton` payload.
#[must_use]
pub fn map_mouse_button(button: WinitMouseButton, pressed: bool) -> Option<MouseButton> {
    let code = match button {
        WinitMouseButton::Left => 1,
        WinitMouseButton::Middle => 2,
        WinitMouseButton::Right => 3,
        _ => return None,
    };
    Some(MouseButton {
        button: code,
        state: u8::from(pressed),
    })
}

/// Converts a `winit` scroll delta into the protocol `MouseScroll` payload (120 units per detent).
#[must_use]
pub fn map_mouse_scroll(delta: MouseScrollDelta) -> Option<MouseScroll> {
    let (dx, dy) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            ((x * 120.0).round() as i32, (y * 120.0).round() as i32)
        }
        MouseScrollDelta::PixelDelta(pos) => (pos.x.round() as i32, pos.y.round() as i32),
    };
    let dx = dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let dy = dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    if dx == 0 && dy == 0 {
        None
    } else {
        Some(MouseScroll { dx, dy })
    }
}

/// Maps `winit::keyboard::KeyCode` to Linux evdev scancodes (matching `yukon-host` expectations).
#[must_use]
pub fn keycode_to_evdev(code: KeyCode) -> Option<u16> {
    let sc = match code {
        KeyCode::Escape => 1,
        KeyCode::Digit1 => 2,
        KeyCode::Digit2 => 3,
        KeyCode::Digit3 => 4,
        KeyCode::Digit4 => 5,
        KeyCode::Digit5 => 6,
        KeyCode::Digit6 => 7,
        KeyCode::Digit7 => 8,
        KeyCode::Digit8 => 9,
        KeyCode::Digit9 => 10,
        KeyCode::Digit0 => 11,
        KeyCode::Minus => 12,
        KeyCode::Equal => 13,
        KeyCode::Backspace => 14,
        KeyCode::Tab => 15,
        KeyCode::KeyQ => 16,
        KeyCode::KeyW => 17,
        KeyCode::KeyE => 18,
        KeyCode::KeyR => 19,
        KeyCode::KeyT => 20,
        KeyCode::KeyY => 21,
        KeyCode::KeyU => 22,
        KeyCode::KeyI => 23,
        KeyCode::KeyO => 24,
        KeyCode::KeyP => 25,
        KeyCode::BracketLeft => 26,
        KeyCode::BracketRight => 27,
        KeyCode::Enter => 28,
        KeyCode::ControlLeft => 29,
        KeyCode::KeyA => 30,
        KeyCode::KeyS => 31,
        KeyCode::KeyD => 32,
        KeyCode::KeyF => 33,
        KeyCode::KeyG => 34,
        KeyCode::KeyH => 35,
        KeyCode::KeyJ => 36,
        KeyCode::KeyK => 37,
        KeyCode::KeyL => 38,
        KeyCode::Semicolon => 39,
        KeyCode::Quote => 40,
        KeyCode::Backquote => 41,
        KeyCode::ShiftLeft => 42,
        KeyCode::Backslash => 43,
        KeyCode::KeyZ => 44,
        KeyCode::KeyX => 45,
        KeyCode::KeyC => 46,
        KeyCode::KeyV => 47,
        KeyCode::KeyB => 48,
        KeyCode::KeyN => 49,
        KeyCode::KeyM => 50,
        KeyCode::Comma => 51,
        KeyCode::Period => 52,
        KeyCode::Slash => 53,
        KeyCode::ShiftRight => 54,
        KeyCode::NumpadMultiply => 55,
        KeyCode::AltLeft => 56,
        KeyCode::Space => 57,
        KeyCode::CapsLock => 58,
        KeyCode::F1 => 59,
        KeyCode::F2 => 60,
        KeyCode::F3 => 61,
        KeyCode::F4 => 62,
        KeyCode::F5 => 63,
        KeyCode::F6 => 64,
        KeyCode::F7 => 65,
        KeyCode::F8 => 66,
        KeyCode::F9 => 67,
        KeyCode::F10 => 68,
        KeyCode::NumLock => 69,
        KeyCode::ScrollLock => 70,
        KeyCode::Numpad7 => 71,
        KeyCode::Numpad8 => 72,
        KeyCode::Numpad9 => 73,
        KeyCode::NumpadSubtract => 74,
        KeyCode::Numpad4 => 75,
        KeyCode::Numpad5 => 76,
        KeyCode::Numpad6 => 77,
        KeyCode::NumpadAdd => 78,
        KeyCode::Numpad1 => 79,
        KeyCode::Numpad2 => 80,
        KeyCode::Numpad3 => 81,
        KeyCode::Numpad0 => 82,
        KeyCode::NumpadDecimal => 83,
        KeyCode::F11 => 87,
        KeyCode::F12 => 88,
        KeyCode::NumpadEnter => 96,
        KeyCode::ControlRight => 97,
        KeyCode::NumpadDivide => 98,
        KeyCode::PrintScreen => 99,
        KeyCode::AltRight => 100,
        KeyCode::Home => 102,
        KeyCode::ArrowUp => 103,
        KeyCode::PageUp => 104,
        KeyCode::ArrowLeft => 105,
        KeyCode::ArrowRight => 106,
        KeyCode::End => 107,
        KeyCode::ArrowDown => 108,
        KeyCode::PageDown => 109,
        KeyCode::Insert => 110,
        KeyCode::Delete => 111,
        KeyCode::SuperLeft => 125,
        KeyCode::SuperRight => 126,
        _ => return None,
    };
    Some(sc)
}

#[cfg(test)]
mod tests {
    use winit::keyboard::KeyCode;
    use yukon_proto::{KeyEvent, MouseMove};

    use super::{
        keycode_to_evdev, normalize_cursor, process_key_input, KeyAction, LocalShortcut,
        ModifierFlags, VideoRect,
    };

    #[test]
    fn test_mouse_normalization_within_letterboxed_rect() {
        // 16:9 frame (1920x1080) inside a taller 4:3 window (800x600) => letterboxed vertically.
        // Active video rect: x=0, w=800, h=450, y=75.
        let rect = VideoRect::compute(800, 600, 1920, 1080);
        assert!((rect.x - 0.0).abs() < 1e-6);
        assert!((rect.y - 75.0).abs() < 1e-6);
        assert!((rect.w - 800.0).abs() < 1e-6);
        assert!((rect.h - 450.0).abs() < 1e-6);

        // Top-left of active video area maps to (0, 0).
        assert_eq!(
            normalize_cursor(0.0, 75.0, rect),
            Some(MouseMove { x: 0, y: 0 })
        );

        // Exact center of active video area maps to (32768, 32768).
        assert_eq!(
            normalize_cursor(400.0, 300.0, rect),
            Some(MouseMove { x: 32768, y: 32768 })
        );

        // Bottom-right of active video area maps to (65535, 65535).
        assert_eq!(
            normalize_cursor(800.0, 525.0, rect),
            Some(MouseMove { x: 65535, y: 65535 })
        );

        // Points inside the top/bottom letterbox bars clamp cleanly to [0, 65535].
        assert_eq!(
            normalize_cursor(400.0, 10.0, rect),
            Some(MouseMove { x: 32768, y: 0 })
        );
        assert_eq!(
            normalize_cursor(400.0, 599.0, rect),
            Some(MouseMove { x: 32768, y: 65535 })
        );

        // Pillarbox check: 4:3 frame (800x600) inside 16:9 window (1600x900) => x=200, w=1200, y=0, h=900.
        let pillar = VideoRect::compute(1600, 900, 800, 600);
        assert!((pillar.x - 200.0).abs() < 1e-6);
        assert!((pillar.w - 1200.0).abs() < 1e-6);
        assert_eq!(
            normalize_cursor(200.0, 450.0, pillar),
            Some(MouseMove { x: 0, y: 32768 })
        );
    }

    #[test]
    fn test_local_shortcuts_intercepted() {
        let all_mods = ModifierFlags {
            ctrl: true,
            alt: true,
            shift: true,
        };

        // Ctrl+Alt+Shift+Q triggers local Quit on press and is never forwarded on release.
        assert_eq!(
            process_key_input(all_mods, KeyCode::KeyQ, true),
            KeyAction::Local(LocalShortcut::Quit)
        );
        assert_eq!(
            process_key_input(all_mods, KeyCode::KeyQ, false),
            KeyAction::Ignore
        );

        // Ctrl+Alt+Shift+F triggers local ToggleFullscreen on press and is never forwarded on release.
        assert_eq!(
            process_key_input(all_mods, KeyCode::KeyF, true),
            KeyAction::Local(LocalShortcut::ToggleFullscreen)
        );
        assert_eq!(
            process_key_input(all_mods, KeyCode::KeyF, false),
            KeyAction::Ignore
        );

        // Without all three modifiers, Q and F are forwarded normally as KeyEvent.
        let partial_mods = ModifierFlags {
            ctrl: true,
            alt: false,
            shift: true,
        };
        assert_eq!(
            process_key_input(partial_mods, KeyCode::KeyQ, true),
            KeyAction::Forward(KeyEvent {
                scancode: keycode_to_evdev(KeyCode::KeyQ).unwrap(),
                state: 1,
            })
        );
        assert_eq!(
            process_key_input(ModifierFlags::default(), KeyCode::KeyF, false),
            KeyAction::Forward(KeyEvent {
                scancode: keycode_to_evdev(KeyCode::KeyF).unwrap(),
                state: 0,
            })
        );
    }
}
