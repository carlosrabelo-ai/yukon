use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as RandrConnectionExt;
use x11rb::protocol::shm::ConnectionExt as ShmConnectionExt;
use x11rb::protocol::xproto::{self, ConnectionExt as XprotoConnectionExt, ImageFormat, Window};
use x11rb::protocol::xtest::ConnectionExt as XtestConnectionExt;
use x11rb::rust_connection::RustConnection;
use x11rb::CURRENT_TIME;

use crate::config::MonitorSelection;

use super::openh264_enc::OpenH264Encoder;
use super::{CapturedFrame, HostError, InputInjector, MonitorInfo, ScreenCapturer, VideoEncoder};

/// Converts an X11 32-bit BGRX/BGRA pixel buffer into tightly packed RGBA8888.
pub fn bgra_to_rgba(src: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    dst.reserve(src.len());
    for px in src.as_chunks::<4>().0 {
        dst.push(px[2]); // R
        dst.push(px[1]); // G
        dst.push(px[0]); // B
        dst.push(255); // A
    }
}

/// Maps normalized `0..=65535` cursor coordinates into integer screen pixels inside `(ox, oy, width, height)`.
#[must_use]
pub fn norm_to_screen_rect(
    x_norm: u16,
    y_norm: u16,
    ox: i32,
    oy: i32,
    width: u32,
    height: u32,
) -> (i16, i16) {
    let max_x = width.saturating_sub(1);
    let max_y = height.saturating_sub(1);
    let rel_x = ((u64::from(x_norm) * u64::from(max_x) + 32767) / 65535) as i32;
    let rel_y = ((u64::from(y_norm) * u64::from(max_y) + 32767) / 65535) as i32;
    let px = (ox.saturating_add(rel_x)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    let py = (oy.saturating_add(rel_y)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    (px, py)
}

/// Maps normalized `0..=65535` cursor coordinates into integer screen pixels `(0..width, 0..height)`.
#[must_use]
pub fn norm_to_screen(x_norm: u16, y_norm: u16, width: u32, height: u32) -> (i16, i16) {
    norm_to_screen_rect(x_norm, y_norm, 0, 0, width, height)
}

/// Resolves the target capture rectangle `(x, y, width, height)` for an X11 RandR monitor list.
#[must_use]
pub fn resolve_monitor_rect(
    monitors: &[MonitorInfo],
    selection: MonitorSelection,
    root_w: u32,
    root_h: u32,
) -> (i32, i32, u32, u32) {
    match selection {
        MonitorSelection::All => (0, 0, root_w, root_h),
        MonitorSelection::Index(idx) => {
            if monitors.is_empty() {
                (0, 0, root_w, root_h)
            } else {
                let m = &monitors[idx.min(monitors.len() - 1)];
                (m.x, m.y, m.width, m.height)
            }
        }
    }
}

fn query_x11_monitors(conn: &RustConnection, root: Window) -> Vec<MonitorInfo> {
    let Ok(res_cookie) = conn.randr_get_screen_resources_current(root) else {
        return Vec::new();
    };
    let Ok(res) = res_cookie.reply() else {
        return Vec::new();
    };

    let mut monitors = Vec::new();
    for output in res.outputs {
        let Ok(out_cookie) = conn.randr_get_output_info(output, res.config_timestamp) else {
            continue;
        };
        let Ok(out_info) = out_cookie.reply() else {
            continue;
        };
        if out_info.crtc == 0 {
            continue;
        }
        let Ok(crtc_cookie) = conn.randr_get_crtc_info(out_info.crtc, res.config_timestamp) else {
            continue;
        };
        let Ok(crtc) = crtc_cookie.reply() else {
            continue;
        };
        if crtc.width == 0 || crtc.height == 0 {
            continue;
        }
        let name = String::from_utf8_lossy(&out_info.name).into_owned();
        monitors.push(MonitorInfo {
            index: monitors.len(),
            name: if name.is_empty() {
                format!("output-{}", monitors.len())
            } else {
                name
            },
            x: i32::from(crtc.x),
            y: i32::from(crtc.y),
            width: u32::from(crtc.width),
            height: u32::from(crtc.height),
        });
    }
    monitors
}

struct ShmSegment {
    seg_id: u32,
    addr: *mut u8,
    size: usize,
}

// SAFETY: The SHM mapping is exclusively owned by `X11ShmCapturer` and freed on `Drop`.
unsafe impl Send for ShmSegment {}

/// Shared handle tracking the active X11 RandR capture rectangle `(x, y, width, height)`.
pub type SharedMonitorRect = Arc<Mutex<(i32, i32, u32, u32)>>;

/// X11 desktop capturer using MIT-SHM shared memory when supported, with `GetImage` fallback
/// and RandR multi-monitor cropping.
pub struct X11ShmCapturer {
    conn: RustConnection,
    root: Window,
    root_width: u16,
    root_height: u16,
    cap_x: i16,
    cap_y: i16,
    width: u16,
    height: u16,
    monitors: Vec<MonitorInfo>,
    active_rect: SharedMonitorRect,
    shm: Option<ShmSegment>,
    rgba_buf: Vec<u8>,
}

impl X11ShmCapturer {
    /// Connects to the default X11 display and initializes MIT-SHM capture for the full root screen.
    pub fn new() -> Result<Self, HostError> {
        Self::with_monitor(MonitorSelection::All)
    }

    /// Connects to the default X11 display and initializes MIT-SHM capture for `selection`.
    pub fn with_monitor(selection: MonitorSelection) -> Result<Self, HostError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| HostError::Capture(format!("failed to connect to X11 display: {e}")))?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let root_width = screen.width_in_pixels;
        let root_height = screen.height_in_pixels;
        let monitors = query_x11_monitors(&conn, root);
        let (rx, ry, rw, rh) = resolve_monitor_rect(
            &monitors,
            selection,
            u32::from(root_width),
            u32::from(root_height),
        );
        let cap_x = rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let cap_y = ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let width = rw.min(u32::from(u16::MAX)) as u16;
        let height = rh.min(u32::from(u16::MAX)) as u16;
        let size = usize::from(width) * usize::from(height) * 4;

        let shm = try_init_shm(&conn, size);
        let active_rect = Arc::new(Mutex::new((
            i32::from(cap_x),
            i32::from(cap_y),
            u32::from(width),
            u32::from(height),
        )));

        Ok(Self {
            conn,
            root,
            root_width,
            root_height,
            cap_x,
            cap_y,
            width,
            height,
            monitors,
            active_rect,
            shm,
            rgba_buf: Vec::with_capacity(size),
        })
    }

    /// Returns a shared handle tracking the active capture rectangle for pointer mapping.
    #[must_use]
    pub fn active_rect_handle(&self) -> SharedMonitorRect {
        Arc::clone(&self.active_rect)
    }

    /// Returns whether MIT-SHM zero-copy shared memory capture is active.
    #[must_use]
    pub fn is_shm_active(&self) -> bool {
        self.shm.is_some()
    }

    fn detach_shm(&mut self) {
        if let Some(seg) = self.shm.take() {
            let _ = self.conn.shm_detach(seg.seg_id);
            let _ = self.conn.flush();
            // SAFETY: `seg.addr` was obtained from `libc::shmat` and is detached once.
            unsafe {
                libc::shmdt(seg.addr.cast::<libc::c_void>());
            }
        }
    }
}

fn try_init_shm(conn: &RustConnection, size: usize) -> Option<ShmSegment> {
    if size == 0 {
        return None;
    }
    let query = conn.shm_query_version().ok()?.reply().ok()?;
    if !query.shared_pixmaps && query.major_version == 0 {
        return None;
    }

    // SAFETY: Standard SysV shared memory allocation for X11 MIT-SHM.
    let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
    if shmid < 0 {
        return None;
    }

    // SAFETY: Attaching the newly created segment.
    let ptr = unsafe { libc::shmat(shmid, ptr::null(), 0) };
    // Mark for automatic removal once both X11 and this process detach.
    // SAFETY: `shmid` is valid and `IPC_RMID` ignores the third argument.
    unsafe {
        libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
    }

    if ptr == (-1isize as *mut libc::c_void) || ptr.is_null() {
        return None;
    }

    let Ok(seg_id) = conn.generate_id() else {
        // SAFETY: Detaching valid SHM mapping on XID allocation failure.
        unsafe {
            libc::shmdt(ptr);
        }
        return None;
    };

    let attached = match conn.shm_attach(seg_id, shmid as u32, false) {
        Ok(cookie) => cookie.check().is_ok(),
        Err(_) => false,
    };
    if !attached {
        // SAFETY: Detaching valid SHM mapping if X11 rejected `shm_attach`.
        unsafe {
            libc::shmdt(ptr);
        }
        return None;
    }

    Some(ShmSegment {
        seg_id,
        addr: ptr.cast::<u8>(),
        size,
    })
}

impl Drop for X11ShmCapturer {
    fn drop(&mut self) {
        self.detach_shm();
    }
}

impl ScreenCapturer for X11ShmCapturer {
    fn dimensions(&self) -> (u32, u32) {
        (u32::from(self.width), u32::from(self.height))
    }

    fn backend_name(&self) -> &'static str {
        "x11"
    }

    fn list_monitors(&self) -> Vec<MonitorInfo> {
        if !self.monitors.is_empty() {
            return self.monitors.clone();
        }
        vec![MonitorInfo {
            index: 0,
            name: "X11-root".to_owned(),
            x: 0,
            y: 0,
            width: u32::from(self.root_width),
            height: u32::from(self.root_height),
        }]
    }

    fn select_monitor(&mut self, selection: MonitorSelection) -> Result<(), HostError> {
        let fresh = query_x11_monitors(&self.conn, self.root);
        if !fresh.is_empty() {
            self.monitors = fresh;
        }
        let (rx, ry, rw, rh) = resolve_monitor_rect(
            &self.monitors,
            selection,
            u32::from(self.root_width),
            u32::from(self.root_height),
        );
        self.cap_x = rx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.cap_y = ry.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let new_w = rw.min(u32::from(u16::MAX)) as u16;
        let new_h = rh.min(u32::from(u16::MAX)) as u16;
        if new_w != self.width || new_h != self.height {
            self.width = new_w;
            self.height = new_h;
            let size = usize::from(self.width) * usize::from(self.height) * 4;
            self.detach_shm();
            self.shm = try_init_shm(&self.conn, size);
            self.rgba_buf = Vec::with_capacity(size);
        }
        if let Ok(mut guard) = self.active_rect.lock() {
            *guard = (
                i32::from(self.cap_x),
                i32::from(self.cap_y),
                u32::from(self.width),
                u32::from(self.height),
            );
        }
        Ok(())
    }

    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError> {
        if let Some(ref seg) = self.shm {
            self.conn
                .shm_get_image(
                    self.root,
                    self.cap_x,
                    self.cap_y,
                    self.width,
                    self.height,
                    !0u32,
                    ImageFormat::Z_PIXMAP.into(),
                    seg.seg_id,
                    0,
                )
                .map_err(|e| HostError::Capture(format!("shm_get_image request failed: {e}")))?
                .reply()
                .map_err(|e| HostError::Capture(format!("shm_get_image reply failed: {e}")))?;

            // SAFETY: `shm_get_image` reply completed synchronously; slice length matches `seg.size`.
            let raw = unsafe { std::slice::from_raw_parts(seg.addr, seg.size) };
            bgra_to_rgba(raw, &mut self.rgba_buf);
        } else {
            let reply = self
                .conn
                .get_image(
                    ImageFormat::Z_PIXMAP,
                    self.root,
                    self.cap_x,
                    self.cap_y,
                    self.width,
                    self.height,
                    !0u32,
                )
                .map_err(|e| HostError::Capture(format!("get_image request failed: {e}")))?
                .reply()
                .map_err(|e| HostError::Capture(format!("get_image reply failed: {e}")))?;

            bgra_to_rgba(&reply.data, &mut self.rgba_buf);
        }

        Ok(Some(CapturedFrame {
            width: u32::from(self.width),
            height: u32::from(self.height),
            rgba: self.rgba_buf.clone(),
        }))
    }
}

/// Returns whether a Linux DRM render node suitable for VA-API is present on the system.
#[must_use]
pub fn vaapi_device_available() -> bool {
    Path::new("/dev/dri/renderD128").exists()
}

/// Selects the Linux H.264 encoder (Baseline, no B-frames, zerolatency).
///
/// Uses static OpenH264 software encoding for portable Baseline zerolatency output across
/// X11/Wayland/musl deployments without external FFmpeg or runtime driver crashes.
pub fn create_video_encoder(fps: u32, bitrate: u32) -> Result<Box<dyn VideoEncoder>, HostError> {
    let encoder = OpenH264Encoder::new(fps, bitrate)?;
    Ok(Box::new(encoder))
}

/// X11 XTest input injector speaking the XTest protocol directly over X11.
pub struct XTestInputInjector {
    conn: RustConnection,
    root: Window,
    width: u32,
    height: u32,
    active_rect: Option<SharedMonitorRect>,
}

impl XTestInputInjector {
    pub fn new() -> Result<Self, HostError> {
        Self::with_active_rect(None)
    }

    pub fn with_active_rect(active_rect: Option<SharedMonitorRect>) -> Result<Self, HostError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| HostError::Input(format!("failed to connect to X11 for XTest: {e}")))?;
        conn.xtest_get_version(2, 2)
            .map_err(|e| HostError::Input(format!("XTest query failed: {e}")))?
            .reply()
            .map_err(|e| HostError::Input(format!("XTest extension unavailable: {e}")))?;

        let (root, width, height) = {
            let screen = &conn.setup().roots[screen_num];
            (
                screen.root,
                u32::from(screen.width_in_pixels),
                u32::from(screen.height_in_pixels),
            )
        };
        Ok(Self {
            conn,
            root,
            width,
            height,
            active_rect,
        })
    }

    fn send_button_click(&mut self, x_button: u8, pressed: bool) -> Result<(), HostError> {
        let event_type = if pressed {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(event_type, x_button, CURRENT_TIME, self.root, 0, 0, 0)
            .map_err(|e| HostError::Input(format!("XTest button event failed: {e}")))?;
        self.conn
            .flush()
            .map_err(|e| HostError::Input(format!("X11 flush failed: {e}")))
    }
}

impl InputInjector for XTestInputInjector {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError> {
        let (ox, oy, w, h) = self
            .active_rect
            .as_ref()
            .and_then(|r| r.lock().ok().map(|g| *g))
            .unwrap_or((0, 0, self.width, self.height));
        let (px, py) = norm_to_screen_rect(x_norm, y_norm, ox, oy, w, h);
        self.conn
            .xtest_fake_input(
                xproto::MOTION_NOTIFY_EVENT,
                0,
                CURRENT_TIME,
                self.root,
                px,
                py,
                0,
            )
            .map_err(|e| HostError::Input(format!("XTest motion failed: {e}")))?;
        self.conn
            .flush()
            .map_err(|e| HostError::Input(format!("X11 flush failed: {e}")))
    }

    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError> {
        let x_btn = match button {
            0 | 1 => 1, // Left
            2 => 2,     // Middle
            3 => 3,     // Right
            other => other,
        };
        self.send_button_click(x_btn, pressed)
    }

    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError> {
        if dy != 0 {
            let btn = if dy > 0 { 4 } else { 5 };
            let steps = (dy.unsigned_abs().max(1) / 120).clamp(1, 5);
            for _ in 0..steps {
                self.send_button_click(btn, true)?;
                self.send_button_click(btn, false)?;
            }
        }
        if dx != 0 {
            let btn = if dx < 0 { 6 } else { 7 };
            let steps = (dx.unsigned_abs().max(1) / 120).clamp(1, 5);
            for _ in 0..steps {
                self.send_button_click(btn, true)?;
                self.send_button_click(btn, false)?;
            }
        }
        Ok(())
    }

    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError> {
        // X11 evdev keycodes are Linux evdev scancodes offset by +8.
        let keycode = scancode.saturating_add(8);
        if !(8..=255).contains(&keycode) {
            return Ok(());
        }
        let event_type = if pressed {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(event_type, keycode as u8, CURRENT_TIME, self.root, 0, 0, 0)
            .map_err(|e| HostError::Input(format!("XTest key event failed: {e}")))?;
        self.conn
            .flush()
            .map_err(|e| HostError::Input(format!("X11 flush failed: {e}")))
    }
}

// Linux input / uinput constants for `/dev/uinput` evdev virtual device.
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;
const REL_HWHEEL: u16 = 0x06;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_DEV_CREATE: libc::c_ulong = 0x0000_5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x0000_5502;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsinfo,
}

#[repr(C)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

/// Linux `/dev/uinput` evdev virtual keyboard + absolute pointer injector.
pub struct UinputInputInjector {
    file: File,
}

impl UinputInputInjector {
    pub fn new() -> Result<Self, HostError> {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| HostError::Input(format!("failed to open /dev/uinput: {e}")))?;
        let fd = file.as_raw_fd();

        // SAFETY: Standard Linux uinput ioctl device registration on an open `/dev/uinput` fd.
        unsafe {
            ioctl_check(fd, UI_SET_EVBIT, libc::c_ulong::from(EV_KEY))?;
            ioctl_check(fd, UI_SET_EVBIT, libc::c_ulong::from(EV_ABS))?;
            ioctl_check(fd, UI_SET_EVBIT, libc::c_ulong::from(EV_REL))?;
            ioctl_check(fd, UI_SET_ABSBIT, libc::c_ulong::from(ABS_X))?;
            ioctl_check(fd, UI_SET_ABSBIT, libc::c_ulong::from(ABS_Y))?;
            ioctl_check(fd, UI_SET_RELBIT, libc::c_ulong::from(REL_WHEEL))?;
            ioctl_check(fd, UI_SET_RELBIT, libc::c_ulong::from(REL_HWHEEL))?;

            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                ioctl_check(fd, UI_SET_KEYBIT, libc::c_ulong::from(btn))?;
            }
            for key in 1u16..=248 {
                ioctl_check(fd, UI_SET_KEYBIT, libc::c_ulong::from(key))?;
            }

            for axis in [ABS_X, ABS_Y] {
                let abs_setup = UinputAbsSetup {
                    code: axis,
                    absinfo: InputAbsinfo {
                        value: 0,
                        minimum: 0,
                        maximum: 65535,
                        fuzz: 0,
                        flat: 0,
                        resolution: 0,
                    },
                };
                if libc::ioctl(fd, UI_ABS_SETUP as _, &abs_setup) < 0 {
                    return Err(HostError::Input("UI_ABS_SETUP ioctl failed".into()));
                }
            }

            let mut name = [0u8; 80];
            let label = b"yukon-virtual-input";
            name[..label.len()].copy_from_slice(label);
            let setup = UinputSetup {
                id: InputId {
                    bustype: 0x03, // BUS_USB
                    vendor: 0x1234,
                    product: 0x5678,
                    version: 1,
                },
                name,
                ff_effects_max: 0,
            };
            if libc::ioctl(fd, UI_DEV_SETUP as _, &setup) < 0 {
                return Err(HostError::Input("UI_DEV_SETUP ioctl failed".into()));
            }
            if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
                return Err(HostError::Input("UI_DEV_CREATE ioctl failed".into()));
            }
        }

        Ok(Self { file })
    }

    fn emit(&mut self, type_: u16, code: u16, value: i32) -> Result<(), HostError> {
        let ev = InputEvent {
            tv_sec: 0,
            tv_usec: 0,
            type_,
            code,
            value,
        };
        // SAFETY: `InputEvent` is `#[repr(C)]` plain data matching kernel `struct input_event`.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const InputEvent).cast::<u8>(),
                std::mem::size_of::<InputEvent>(),
            )
        };
        self.file
            .write_all(bytes)
            .map_err(|e| HostError::Input(format!("uinput write failed: {e}")))
    }

    fn sync(&mut self) -> Result<(), HostError> {
        self.emit(EV_SYN, SYN_REPORT, 0)
    }
}

unsafe fn ioctl_check(fd: i32, req: libc::c_ulong, val: libc::c_ulong) -> Result<(), HostError> {
    if libc::ioctl(fd, req as _, val) < 0 {
        return Err(HostError::Input(format!("uinput ioctl 0x{req:x} failed")));
    }
    Ok(())
}

impl Drop for UinputInputInjector {
    fn drop(&mut self) {
        // SAFETY: Destroying the virtual uinput device registered on `self.file`.
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

impl InputInjector for UinputInputInjector {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError> {
        self.emit(EV_ABS, ABS_X, i32::from(x_norm))?;
        self.emit(EV_ABS, ABS_Y, i32::from(y_norm))?;
        self.sync()
    }

    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError> {
        let code = match button {
            0 | 1 => BTN_LEFT,
            2 => BTN_MIDDLE,
            3 => BTN_RIGHT,
            _ => return Ok(()),
        };
        self.emit(EV_KEY, code, i32::from(pressed))?;
        self.sync()
    }

    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError> {
        if dy != 0 {
            self.emit(EV_REL, REL_WHEEL, i32::from(dy.signum()))?;
        }
        if dx != 0 {
            self.emit(EV_REL, REL_HWHEEL, i32::from(dx.signum()))?;
        }
        self.sync()
    }

    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError> {
        if scancode == 0 || scancode > 248 {
            return Ok(());
        }
        self.emit(EV_KEY, scancode, i32::from(pressed))?;
        self.sync()
    }
}

/// Creates the preferred Linux input injector: `/dev/uinput` when permitted, falling back to X11 XTest.
pub fn create_input_injector() -> Result<Box<dyn InputInjector>, HostError> {
    if let Ok(uinput) = UinputInputInjector::new() {
        return Ok(Box::new(uinput));
    }
    Ok(Box::new(XTestInputInjector::new()?))
}

/// Creates a Linux input injector mapped onto the active X11 RandR monitor rectangle when using XTest.
pub fn create_input_injector_for_rect(
    active_rect: SharedMonitorRect,
) -> Result<Box<dyn InputInjector>, HostError> {
    if let Ok(uinput) = UinputInputInjector::new() {
        return Ok(Box::new(uinput));
    }
    Ok(Box::new(XTestInputInjector::with_active_rect(Some(
        active_rect,
    ))?))
}

#[cfg(test)]
mod tests {
    use crate::config::MonitorSelection;

    use super::{
        bgra_to_rgba, create_video_encoder, norm_to_screen, norm_to_screen_rect,
        resolve_monitor_rect,
    };
    use crate::platform::{CapturedFrame, EncodedPacket, MonitorInfo};

    #[test]
    fn test_bgra_to_rgba_conversion() {
        let src = [10u8, 20, 30, 0, 40, 50, 60, 128];
        let mut dst = Vec::new();
        bgra_to_rgba(&src, &mut dst);
        assert_eq!(dst, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn test_norm_to_screen_coordinates() {
        assert_eq!(norm_to_screen(0, 0, 1920, 1080), (0, 0));
        assert_eq!(norm_to_screen(65535, 65535, 1920, 1080), (1919, 1079));
        assert_eq!(norm_to_screen(32768, 32768, 1920, 1080), (960, 540));
        assert_eq!(norm_to_screen_rect(0, 0, 1920, 0, 1920, 1080), (1920, 0));
        assert_eq!(
            norm_to_screen_rect(65535, 65535, 1920, 0, 1920, 1080),
            (3839, 1079)
        );
    }

    #[test]
    fn test_resolve_monitor_rect_selects_output_or_all() {
        let monitors = vec![
            MonitorInfo {
                index: 0,
                name: "DP-1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            MonitorInfo {
                index: 1,
                name: "DP-2".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ];
        assert_eq!(
            resolve_monitor_rect(&monitors, MonitorSelection::Index(0), 3840, 1080),
            (0, 0, 1920, 1080)
        );
        assert_eq!(
            resolve_monitor_rect(&monitors, MonitorSelection::Index(1), 3840, 1080),
            (1920, 0, 1920, 1080)
        );
        assert_eq!(
            resolve_monitor_rect(&monitors, MonitorSelection::Index(9), 3840, 1080),
            (1920, 0, 1920, 1080)
        );
        assert_eq!(
            resolve_monitor_rect(&monitors, MonitorSelection::All, 3840, 1080),
            (0, 0, 3840, 1080)
        );
    }

    #[test]
    fn test_linux_encoder_factory_returns_working_encoder() {
        let mut enc = create_video_encoder(30, 1_500_000).unwrap();
        let frame = CapturedFrame {
            width: 160,
            height: 120,
            rgba: vec![128u8; 160 * 120 * 4],
        };
        let pkt = enc.encode(&frame, true).unwrap();
        assert!(matches!(pkt, EncodedPacket::Keyframe(bytes) if !bytes.is_empty()));
    }
}
