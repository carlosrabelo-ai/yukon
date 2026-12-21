use std::collections::HashMap;
use std::env;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs;
use std::os::fd::{IntoRawFd, RawFd};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use tokio::sync::{mpsc, Notify};
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use super::{CapturedFrame, HostError, InputInjector, ScreenCapturer};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const PORTAL_SESSION_IFACE: &str = "org.freedesktop.portal.Session";
const PORTAL_SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const PORTAL_REMOTEDESKTOP_IFACE: &str = "org.freedesktop.portal.RemoteDesktop";

// SPA / PipeWire 0.3 ABI constants (frozen in libspa-0.2 / libpipewire-0.3).
const SPA_TYPE_ID: u32 = 3;
const SPA_TYPE_INT: u32 = 4;
const SPA_TYPE_RECTANGLE: u32 = 10;
const SPA_TYPE_FRACTION: u32 = 11;
const SPA_TYPE_OBJECT: u32 = 15;
const SPA_TYPE_CHOICE: u32 = 19;

const SPA_TYPE_OBJECT_FORMAT: u32 = 0x4_0003;
const SPA_TYPE_OBJECT_PARAM_BUFFERS: u32 = 0x4_0004;

const SPA_PARAM_ENUM_FORMAT: u32 = 3;
const SPA_PARAM_FORMAT: u32 = 4;
const SPA_PARAM_BUFFERS: u32 = 5;

const SPA_PARAM_BUFFERS_BUFFERS: u32 = 1;
const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;

const SPA_MEDIA_TYPE_VIDEO: u32 = 2;
const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;

const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
const SPA_FORMAT_VIDEO_FORMAT: u32 = 0x2_0001;
const SPA_FORMAT_VIDEO_SIZE: u32 = 0x2_0003;
const SPA_FORMAT_VIDEO_FRAMERATE: u32 = 0x2_0004;
const SPA_FORMAT_VIDEO_MAX_FRAMERATE: u32 = 0x2_0005;

const SPA_VIDEO_FORMAT_RGBX: u32 = 7;
const SPA_VIDEO_FORMAT_BGRX: u32 = 8;
const SPA_VIDEO_FORMAT_XRGB: u32 = 9;
const SPA_VIDEO_FORMAT_XBGR: u32 = 10;
const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
const SPA_VIDEO_FORMAT_BGRA: u32 = 12;
const SPA_VIDEO_FORMAT_ARGB: u32 = 13;
const SPA_VIDEO_FORMAT_ABGR: u32 = 14;

const SPA_CHOICE_RANGE: u32 = 1;
const SPA_CHOICE_ENUM: u32 = 3;
const SPA_CHOICE_FLAGS: u32 = 4;

const SPA_DATA_MEM_PTR: u32 = 1;
const SPA_DATA_MEM_FD: u32 = 2;
const SPA_CHUNK_FLAG_CORRUPTED: i32 = 1;

const PW_DIRECTION_INPUT: u32 = 0;
const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1 << 0;
const PW_STREAM_FLAG_MAP_BUFFERS: u32 = 1 << 2;
const PW_STREAM_STATE_ERROR: c_int = -1;

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);
static PW_INIT_ONCE: Once = Once::new();

/// Returns `true` when the current Linux desktop session is running under Wayland.
#[must_use]
pub fn is_wayland_session() -> bool {
    if env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// SPA POD binary builder & parser (8-byte aligned little-endian on Linux)
// ---------------------------------------------------------------------------

struct PodBuilder {
    buf: Vec<u8>,
}

impl PodBuilder {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
        }
    }

    fn push_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_ne_bytes());
    }

    fn push_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_ne_bytes());
    }

    fn align8(&mut self) {
        while !self.buf.len().is_multiple_of(8) {
            self.buf.push(0);
        }
    }

    fn begin_pod(&mut self, pod_type: u32) -> usize {
        let start = self.buf.len();
        self.push_u32(0); // size placeholder
        self.push_u32(pod_type);
        start
    }

    fn end_pod(&mut self, start: usize) {
        let body_size = (self.buf.len() - start - 8) as u32;
        self.buf[start..start + 4].copy_from_slice(&body_size.to_ne_bytes());
        self.align8();
    }

    fn prop_id(&mut self, key: u32, id: u32) {
        self.push_u32(key);
        self.push_u32(0); // flags
        self.push_u32(4); // pod size
        self.push_u32(SPA_TYPE_ID);
        self.push_u32(id);
        self.align8();
    }

    fn prop_choice_range_int(&mut self, key: u32, default_val: i32, min_val: i32, max_val: i32) {
        self.push_u32(key);
        self.push_u32(0); // flags
        let choice_start = self.begin_pod(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0); // choice flags
        self.push_u32(4); // child size
        self.push_u32(SPA_TYPE_INT);
        self.push_i32(default_val);
        self.push_i32(min_val);
        self.push_i32(max_val);
        self.end_pod(choice_start);
    }

    fn prop_choice_flags_int(&mut self, key: u32, default_flags: i32, flags: i32) {
        self.push_u32(key);
        self.push_u32(0); // flags
        let choice_start = self.begin_pod(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_FLAGS);
        self.push_u32(0); // choice flags
        self.push_u32(4); // child size
        self.push_u32(SPA_TYPE_INT);
        self.push_i32(default_flags);
        self.push_i32(flags);
        self.end_pod(choice_start);
    }

    fn prop_choice_enum_ids(&mut self, key: u32, default_val: u32, values: &[u32]) {
        self.push_u32(key);
        self.push_u32(0); // flags
        let choice_start = self.begin_pod(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_ENUM);
        self.push_u32(0); // choice flags
        self.push_u32(4); // child size
        self.push_u32(SPA_TYPE_ID);
        self.push_u32(default_val);
        for &v in values {
            self.push_u32(v);
        }
        self.end_pod(choice_start);
    }

    fn prop_choice_range_rect(
        &mut self,
        key: u32,
        default_wh: (u32, u32),
        min_wh: (u32, u32),
        max_wh: (u32, u32),
    ) {
        self.push_u32(key);
        self.push_u32(0);
        let choice_start = self.begin_pod(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(8); // sizeof(spa_rectangle)
        self.push_u32(SPA_TYPE_RECTANGLE);
        for (w, h) in [default_wh, min_wh, max_wh] {
            self.push_u32(w);
            self.push_u32(h);
        }
        self.end_pod(choice_start);
    }

    fn prop_choice_range_fraction(
        &mut self,
        key: u32,
        default_fr: (u32, u32),
        min_fr: (u32, u32),
        max_fr: (u32, u32),
    ) {
        self.push_u32(key);
        self.push_u32(0);
        let choice_start = self.begin_pod(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(8); // sizeof(spa_fraction)
        self.push_u32(SPA_TYPE_FRACTION);
        for (num, denom) in [default_fr, min_fr, max_fr] {
            self.push_u32(num);
            self.push_u32(denom);
        }
        self.end_pod(choice_start);
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Builds a `SPA_PARAM_EnumFormat` POD accepting raw 32-bit RGB/BGR video frames.
pub(crate) fn build_video_enum_format_pod(fps: u32) -> Vec<u8> {
    let mut b = PodBuilder::new();
    let obj = b.begin_pod(SPA_TYPE_OBJECT);
    b.push_u32(SPA_TYPE_OBJECT_FORMAT);
    b.push_u32(SPA_PARAM_ENUM_FORMAT);

    b.prop_id(SPA_FORMAT_MEDIA_TYPE, SPA_MEDIA_TYPE_VIDEO);
    b.prop_id(SPA_FORMAT_MEDIA_SUBTYPE, SPA_MEDIA_SUBTYPE_RAW);
    b.prop_choice_enum_ids(
        SPA_FORMAT_VIDEO_FORMAT,
        SPA_VIDEO_FORMAT_BGRX,
        &[
            SPA_VIDEO_FORMAT_BGRX,
            SPA_VIDEO_FORMAT_BGRA,
            SPA_VIDEO_FORMAT_RGBX,
            SPA_VIDEO_FORMAT_RGBA,
        ],
    );
    b.prop_choice_range_rect(SPA_FORMAT_VIDEO_SIZE, (1920, 1080), (1, 1), (8192, 8192));
    let max_fps = fps.clamp(1, 120);
    b.prop_choice_range_fraction(SPA_FORMAT_VIDEO_FRAMERATE, (0, 1), (0, 1), (max_fps, 1));
    b.prop_choice_range_fraction(
        SPA_FORMAT_VIDEO_MAX_FRAMERATE,
        (max_fps, 1),
        (1, 1),
        (max_fps, 1),
    );

    b.end_pod(obj);
    b.into_bytes()
}

/// Builds a `SPA_PARAM_Buffers` POD requesting CPU-readable SHM (`MemFd` / `MemPtr`) buffers.
pub(crate) fn build_param_buffers_pod() -> Vec<u8> {
    let mut b = PodBuilder::new();
    let obj = b.begin_pod(SPA_TYPE_OBJECT);
    b.push_u32(SPA_TYPE_OBJECT_PARAM_BUFFERS);
    b.push_u32(SPA_PARAM_BUFFERS);

    b.prop_choice_range_int(SPA_PARAM_BUFFERS_BUFFERS, 8, 2, 16);
    let data_types = ((1u32 << SPA_DATA_MEM_PTR) | (1u32 << SPA_DATA_MEM_FD)) as i32;
    b.prop_choice_flags_int(SPA_PARAM_BUFFERS_DATA_TYPE, data_types, data_types);

    b.end_pod(obj);
    b.into_bytes()
}

fn read_u32_ne(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses a `SPA_PARAM_Format` POD and returns `(spa_video_format, width, height)`.
pub(crate) fn parse_video_format_pod(pod: &[u8]) -> Option<(u32, u32, u32)> {
    let total_body = read_u32_ne(pod, 0)? as usize;
    let pod_type = read_u32_ne(pod, 4)?;
    if pod_type != SPA_TYPE_OBJECT || pod.len() < 8 + total_body || total_body < 8 {
        return None;
    }

    let obj_type = read_u32_ne(pod, 8)?;
    if obj_type != SPA_TYPE_OBJECT_FORMAT {
        return None;
    }

    let end = 8 + total_body;
    let mut pos = 16; // 8B pod header + 8B object body (type, id)
    let mut format = None;
    let mut size = None;

    while pos + 16 <= end {
        let key = read_u32_ne(pod, pos)?;
        let _flags = read_u32_ne(pod, pos + 4)?;
        let val_size = read_u32_ne(pod, pos + 8)? as usize;
        let val_type = read_u32_ne(pod, pos + 12)?;
        let val_start = pos + 16;
        let val_end = val_start.checked_add(val_size)?;
        if val_end > end {
            break;
        }

        if key == SPA_FORMAT_VIDEO_FORMAT {
            if val_type == SPA_TYPE_ID && val_size >= 4 {
                format = read_u32_ne(pod, val_start);
            } else if val_type == SPA_TYPE_CHOICE && val_size >= 20 {
                // choice_type(4) + flags(4) + child.size(4) + child.type(4) + default_val(4)
                let child_type = read_u32_ne(pod, val_start + 12)?;
                if child_type == SPA_TYPE_ID {
                    format = read_u32_ne(pod, val_start + 16);
                }
            }
        } else if key == SPA_FORMAT_VIDEO_SIZE {
            if val_type == SPA_TYPE_RECTANGLE && val_size >= 8 {
                let w = read_u32_ne(pod, val_start)?;
                let h = read_u32_ne(pod, val_start + 4)?;
                size = Some((w, h));
            } else if val_type == SPA_TYPE_CHOICE && val_size >= 24 {
                let child_type = read_u32_ne(pod, val_start + 12)?;
                if child_type == SPA_TYPE_RECTANGLE {
                    let w = read_u32_ne(pod, val_start + 16)?;
                    let h = read_u32_ne(pod, val_start + 20)?;
                    size = Some((w, h));
                }
            }
        }

        let padded = (val_size + 7) & !7;
        pos = val_start.checked_add(padded)?;
    }

    let (w, h) = size?;
    Some((format?, w, h))
}

/// Converts a strided PipeWire 32-bit raw video buffer into tightly packed RGBA8888 (`A = 255`).
pub(crate) fn convert_pipewire_frame_to_rgba(
    spa_format: u32,
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut Vec<u8>,
) -> bool {
    let row_bytes = match width.checked_mul(4) {
        Some(n) if n > 0 => n,
        _ => return false,
    };
    let effective_stride = if stride >= row_bytes {
        stride
    } else {
        row_bytes
    };
    let required = match height
        .checked_sub(1)
        .and_then(|last| last.checked_mul(effective_stride))
        .and_then(|off| off.checked_add(row_bytes))
    {
        Some(n) => n,
        None => return false,
    };
    if src.len() < required {
        return false;
    }

    dst.clear();
    dst.reserve(row_bytes * height);

    for row in 0..height {
        let start = row * effective_stride;
        let line = &src[start..start + row_bytes];
        match spa_format {
            SPA_VIDEO_FORMAT_BGRX | SPA_VIDEO_FORMAT_BGRA => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[2]);
                    dst.push(px[1]);
                    dst.push(px[0]);
                    dst.push(255);
                }
            }
            SPA_VIDEO_FORMAT_RGBX | SPA_VIDEO_FORMAT_RGBA => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[0]);
                    dst.push(px[1]);
                    dst.push(px[2]);
                    dst.push(255);
                }
            }
            SPA_VIDEO_FORMAT_XRGB | SPA_VIDEO_FORMAT_ARGB => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[1]);
                    dst.push(px[2]);
                    dst.push(px[3]);
                    dst.push(255);
                }
            }
            SPA_VIDEO_FORMAT_XBGR | SPA_VIDEO_FORMAT_ABGR => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[3]);
                    dst.push(px[2]);
                    dst.push(px[1]);
                    dst.push(255);
                }
            }
            _ => return false,
        }
    }

    true
}

// ---------------------------------------------------------------------------
// PipeWire 0.3 dynamic FFI (`dlopen("libpipewire-0.3.so.0")`)
// ---------------------------------------------------------------------------

#[repr(C)]
struct PwThreadLoop {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PwLoop {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PwContext {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PwCore {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PwStream {
    _opaque: [u8; 0],
}
#[repr(C)]
struct PwProperties {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SpaPod {
    size: u32,
    type_: u32,
}

#[repr(C)]
struct SpaList {
    next: *mut SpaList,
    prev: *mut SpaList,
}

#[repr(C)]
struct SpaCallbacks {
    funcs: *const c_void,
    data: *mut c_void,
}

#[repr(C)]
struct SpaHook {
    link: SpaList,
    cb: SpaCallbacks,
    removed: Option<unsafe extern "C" fn(*mut SpaHook)>,
    priv_: *mut c_void,
}

impl SpaHook {
    const fn zeroed() -> Self {
        Self {
            link: SpaList {
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            },
            cb: SpaCallbacks {
                funcs: ptr::null(),
                data: ptr::null_mut(),
            },
            removed: None,
            priv_: ptr::null_mut(),
        }
    }
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct SpaData {
    type_: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaMeta {
    type_: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut SpaMeta,
    datas: *mut SpaData,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
    time: u64,
}

#[repr(C)]
struct PwStreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const SpaPod)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
}

struct PipeWireLib {
    _handle: *mut c_void,
    init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut PwThreadLoop,
    thread_loop_start: unsafe extern "C" fn(*mut PwThreadLoop) -> c_int,
    thread_loop_stop: unsafe extern "C" fn(*mut PwThreadLoop),
    thread_loop_destroy: unsafe extern "C" fn(*mut PwThreadLoop),
    thread_loop_lock: unsafe extern "C" fn(*mut PwThreadLoop),
    thread_loop_unlock: unsafe extern "C" fn(*mut PwThreadLoop),
    thread_loop_get_loop: unsafe extern "C" fn(*mut PwThreadLoop) -> *mut PwLoop,
    context_new: unsafe extern "C" fn(*mut PwLoop, *mut PwProperties, usize) -> *mut PwContext,
    context_connect_fd:
        unsafe extern "C" fn(*mut PwContext, c_int, *mut PwProperties, usize) -> *mut PwCore,
    context_destroy: unsafe extern "C" fn(*mut PwContext),
    core_disconnect: unsafe extern "C" fn(*mut PwCore) -> c_int,
    properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut PwProperties,
    stream_new:
        unsafe extern "C" fn(*mut PwCore, *const c_char, *mut PwProperties) -> *mut PwStream,
    stream_add_listener:
        unsafe extern "C" fn(*mut PwStream, *mut SpaHook, *const PwStreamEvents, *mut c_void),
    stream_connect:
        unsafe extern "C" fn(*mut PwStream, u32, u32, u32, *mut *const SpaPod, u32) -> c_int,
    stream_update_params: unsafe extern "C" fn(*mut PwStream, *mut *const SpaPod, u32) -> c_int,
    stream_dequeue_buffer: unsafe extern "C" fn(*mut PwStream) -> *mut PwBuffer,
    stream_queue_buffer: unsafe extern "C" fn(*mut PwStream, *mut PwBuffer) -> c_int,
    stream_destroy: unsafe extern "C" fn(*mut PwStream),
}

// SAFETY: `PipeWireLib` holds immutable function pointers resolved from a process-global shared library.
unsafe impl Send for PipeWireLib {}
unsafe impl Sync for PipeWireLib {}

impl PipeWireLib {
    fn load() -> Result<Arc<Self>, HostError> {
        let lib_name = CString::new("libpipewire-0.3.so.0")
            .map_err(|e| HostError::Capture(format!("invalid library name: {e}")))?;
        // SAFETY: Standard dynamic library loading for PipeWire 0.3 runtime.
        let handle = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(HostError::Capture(
                "libpipewire-0.3.so.0 not found; Wayland screen capture requires PipeWire".into(),
            ));
        }

        fn load_sym<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, HostError> {
            assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
            let cname = CString::new(name).expect("valid C symbol name");
            // SAFETY: `handle` is non-null from `dlopen`; symbol name is NUL-terminated.
            let sym = unsafe { libc::dlsym(handle, cname.as_ptr()) };
            if sym.is_null() {
                return Err(HostError::Capture(format!(
                    "missing PipeWire symbol '{name}'"
                )));
            }
            // SAFETY: `T` is a C function pointer matching frozen libpipewire-0.3 ABI.
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&sym) })
        }

        Ok(Arc::new(Self {
            _handle: handle,
            init: load_sym(handle, "pw_init")?,
            thread_loop_new: load_sym(handle, "pw_thread_loop_new")?,
            thread_loop_start: load_sym(handle, "pw_thread_loop_start")?,
            thread_loop_stop: load_sym(handle, "pw_thread_loop_stop")?,
            thread_loop_destroy: load_sym(handle, "pw_thread_loop_destroy")?,
            thread_loop_lock: load_sym(handle, "pw_thread_loop_lock")?,
            thread_loop_unlock: load_sym(handle, "pw_thread_loop_unlock")?,
            thread_loop_get_loop: load_sym(handle, "pw_thread_loop_get_loop")?,
            context_new: load_sym(handle, "pw_context_new")?,
            context_connect_fd: load_sym(handle, "pw_context_connect_fd")?,
            context_destroy: load_sym(handle, "pw_context_destroy")?,
            core_disconnect: load_sym(handle, "pw_core_disconnect")?,
            properties_new_string: load_sym(handle, "pw_properties_new_string")?,
            stream_new: load_sym(handle, "pw_stream_new")?,
            stream_add_listener: load_sym(handle, "pw_stream_add_listener")?,
            stream_connect: load_sym(handle, "pw_stream_connect")?,
            stream_update_params: load_sym(handle, "pw_stream_update_params")?,
            stream_dequeue_buffer: load_sym(handle, "pw_stream_dequeue_buffer")?,
            stream_queue_buffer: load_sym(handle, "pw_stream_queue_buffer")?,
            stream_destroy: load_sym(handle, "pw_stream_destroy")?,
        }))
    }
}

struct SharedStreamState {
    latest_frame: Mutex<Option<CapturedFrame>>,
    logical_size: Mutex<(u32, u32)>,
    frame_size: Mutex<(u32, u32)>,
    stream_error: Mutex<Option<String>>,
    session_closed: AtomicBool,
    awaiting_idle: AtomicBool,
}

struct CallbackCtx {
    pw: Arc<PipeWireLib>,
    stream: *mut PwStream,
    shared: Arc<SharedStreamState>,
    spa_format: u32,
    width: u32,
    height: u32,
    scratch_rgba: Vec<u8>,
    logged_first_frame: bool,
    logged_unsupported_buf: bool,
}

// SAFETY: Only accessed from the single PipeWire thread loop while running.
unsafe impl Send for CallbackCtx {}

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    if data.is_null() {
        return;
    }
    let ctx = &mut *data.cast::<CallbackCtx>();
    if state == PW_STREAM_STATE_ERROR {
        let msg = if error.is_null() {
            "PipeWire stream entered error state".to_string()
        } else {
            CStr::from_ptr(error).to_string_lossy().into_owned()
        };
        eprintln!("yukon-host: PipeWire stream error: {msg}");
        if let Ok(mut err) = ctx.shared.stream_error.lock() {
            *err = Some(msg);
        }
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if data.is_null() || param.is_null() || id != SPA_PARAM_FORMAT {
        return;
    }
    let ctx = &mut *data.cast::<CallbackCtx>();
    let pod_hdr = &*param;
    let total_len = 8usize.saturating_add(pod_hdr.size as usize);
    let pod_bytes = std::slice::from_raw_parts(param.cast::<u8>(), total_len);

    if let Some((fmt, w, h)) = parse_video_format_pod(pod_bytes) {
        if ctx.width != w || ctx.height != h || ctx.spa_format != fmt {
            println!("yukon-host: Wayland video format negotiated ({w}x{h}, spa_fmt={fmt})");
        }
        ctx.spa_format = fmt;
        ctx.width = w;
        ctx.height = h;
        if let Ok(mut dims) = ctx.shared.frame_size.lock() {
            *dims = (w, h);
        }
        if let Ok(mut logical) = ctx.shared.logical_size.lock() {
            if *logical == (0, 0) {
                *logical = (w, h);
            }
        }

        // Request CPU-mappable SHM buffers (MemFd / MemPtr) instead of opaque DMA-BUFs.
        if !ctx.stream.is_null() {
            let buffers_pod = build_param_buffers_pod();
            let mut ptr = buffers_pod.as_ptr().cast::<SpaPod>();
            let upd = (ctx.pw.stream_update_params)(ctx.stream, &mut ptr, 1);
            if upd < 0 {
                eprintln!("yukon-host: PipeWire SPA_PARAM_Buffers negotiation failed ({upd})");
            }
        }
    }
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    let ctx = &mut *data.cast::<CallbackCtx>();
    if ctx.stream.is_null() {
        return;
    }

    // Drain any queued buffers and keep only the freshest frame for minimal latency.
    let mut latest: *mut PwBuffer = ptr::null_mut();
    loop {
        let b = (ctx.pw.stream_dequeue_buffer)(ctx.stream);
        if b.is_null() {
            break;
        }
        if !latest.is_null() {
            (ctx.pw.stream_queue_buffer)(ctx.stream, latest);
        }
        latest = b;
    }

    if latest.is_null() {
        return;
    }

    let spa_buf = (*latest).buffer;
    if !spa_buf.is_null() && (*spa_buf).n_datas >= 1 && !(*spa_buf).datas.is_null() {
        let d = &*(*spa_buf).datas;
        let chunk = if d.chunk.is_null() {
            None
        } else {
            Some(&*d.chunk)
        };

        let width = ctx.width as usize;
        let height = ctx.height as usize;

        if let Some(ch) = chunk {
            let corrupted = (ch.flags & SPA_CHUNK_FLAG_CORRUPTED) != 0;
            if !corrupted && ch.size > 0 && width > 0 && height > 0 {
                let offset = ch.offset as usize;
                let stride = if ch.stride > 0 {
                    ch.stride as usize
                } else {
                    width * 4
                };

                let mut captured_ok = false;
                if !d.data.is_null() {
                    let max_len = (d.maxsize as usize).max(offset.saturating_add(ch.size as usize));
                    let slice = std::slice::from_raw_parts(d.data.cast::<u8>(), max_len);
                    if let Some(pixel_bytes) = slice.get(offset..) {
                        if convert_pipewire_frame_to_rgba(
                            ctx.spa_format,
                            pixel_bytes,
                            width,
                            height,
                            stride,
                            &mut ctx.scratch_rgba,
                        ) {
                            captured_ok = true;
                            if let Ok(mut guard) = ctx.shared.latest_frame.lock() {
                                *guard = Some(CapturedFrame {
                                    width: ctx.width,
                                    height: ctx.height,
                                    rgba: ctx.scratch_rgba.clone(),
                                });
                            }
                        }
                    }
                } else if d.type_ == SPA_DATA_MEM_FD && d.fd >= 0 && d.maxsize > 0 {
                    let map_len = (d.mapoffset as usize).saturating_add(d.maxsize as usize);
                    let mapped = libc::mmap(
                        ptr::null_mut(),
                        map_len,
                        libc::PROT_READ,
                        libc::MAP_SHARED,
                        d.fd as c_int,
                        0,
                    );
                    if mapped != libc::MAP_FAILED && !mapped.is_null() {
                        let slice = std::slice::from_raw_parts(mapped.cast::<u8>(), map_len);
                        let start = (d.mapoffset as usize).saturating_add(offset);
                        if let Some(pixel_bytes) = slice.get(start..) {
                            if convert_pipewire_frame_to_rgba(
                                ctx.spa_format,
                                pixel_bytes,
                                width,
                                height,
                                stride,
                                &mut ctx.scratch_rgba,
                            ) {
                                captured_ok = true;
                                if let Ok(mut guard) = ctx.shared.latest_frame.lock() {
                                    *guard = Some(CapturedFrame {
                                        width: ctx.width,
                                        height: ctx.height,
                                        rgba: ctx.scratch_rgba.clone(),
                                    });
                                }
                            }
                        }
                        libc::munmap(mapped, map_len);
                    }
                }

                if captured_ok && !ctx.logged_first_frame {
                    ctx.logged_first_frame = true;
                    println!(
                        "yukon-host: Wayland first video frame captured ({width}x{height}, stride={stride})"
                    );
                } else if !captured_ok && !ctx.logged_unsupported_buf {
                    ctx.logged_unsupported_buf = true;
                    eprintln!(
                        "yukon-host: PipeWire buffer unreadable (type={}, data_null={}, size={}, maxsize={}, stride={}, fmt={})",
                        d.type_,
                        d.data.is_null(),
                        ch.size,
                        d.maxsize,
                        stride,
                        ctx.spa_format
                    );
                }
            }
        }
    }

    (ctx.pw.stream_queue_buffer)(ctx.stream, latest);
}

static STREAM_EVENTS: PwStreamEvents = PwStreamEvents {
    version: 0,
    destroy: None,
    state_changed: Some(on_state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(on_param_changed),
    add_buffer: None,
    remove_buffer: None,
    process: Some(on_process),
};

// ---------------------------------------------------------------------------
// Portal session lifetime & Wayland capturer / input injector
// ---------------------------------------------------------------------------

struct PortalSessionGuard {
    conn: Connection,
    session_path: OwnedObjectPath,
    watcher: Mutex<Option<tokio::task::JoinHandle<()>>>,
    closed: AtomicBool,
}

impl PortalSessionGuard {
    async fn close_now(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        let close_fut = async {
            if let Ok(proxy) = Proxy::new(
                &self.conn,
                PORTAL_DEST,
                self.session_path.as_str(),
                PORTAL_SESSION_IFACE,
            )
            .await
            {
                let _: Result<(), _> = proxy.call("Close", &()).await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), close_fut).await;
    }
}

impl Drop for PortalSessionGuard {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        let conn = self.conn.clone();
        let path = self.session_path.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(proxy) =
                    Proxy::new(&conn, PORTAL_DEST, path.as_str(), PORTAL_SESSION_IFACE).await
                {
                    let _: Result<(), _> = proxy.call("Close", &()).await;
                }
            });
        }
    }
}

struct WaylandInputTarget {
    session: Arc<PortalSessionGuard>,
    node_id: u32,
}

type SharedInputTarget = Arc<Mutex<Option<WaylandInputTarget>>>;

struct ActivePipeWireSession {
    pw: Arc<PipeWireLib>,
    thread_loop: *mut PwThreadLoop,
    context: *mut PwContext,
    core: *mut PwCore,
    stream: *mut PwStream,
    _listener: Box<SpaHook>,
    _ctx: Box<CallbackCtx>,
    _session: Arc<PortalSessionGuard>,
}

// SAFETY: All PipeWire resources are owned exclusively by `ActivePipeWireSession`;
// `Drop` stops the PipeWire thread loop before destroying objects.
unsafe impl Send for ActivePipeWireSession {}

impl Drop for ActivePipeWireSession {
    fn drop(&mut self) {
        // SAFETY: Stop the PipeWire thread loop first so no callbacks touch `_ctx` during teardown.
        unsafe {
            (self.pw.thread_loop_stop)(self.thread_loop);
            (self.pw.stream_destroy)(self.stream);
            (self.pw.core_disconnect)(self.core);
            (self.pw.context_destroy)(self.context);
            (self.pw.thread_loop_destroy)(self.thread_loop);
        }
    }
}

/// Wayland desktop capturer backed by `xdg-desktop-portal` ScreenCast + PipeWire (`libpipewire-0.3`).
///
/// Survives user clicks on the desktop sharing indicator (`Session::Closed`) without stopping
/// `yukon-host`, automatically re-establishing PipeWire capture when a viewer is active.
pub struct WaylandPipeWireCapturer {
    fps: u32,
    rt_handle: tokio::runtime::Handle,
    shared: Arc<SharedStreamState>,
    input_target: SharedInputTarget,
    disconnect_viewers: Arc<Notify>,
    active: Option<ActivePipeWireSession>,
    last_reconnect: Option<Instant>,
}

impl ActivePipeWireSession {
    fn start(
        pipewire_fd: RawFd,
        node_id: u32,
        fps: u32,
        shared: Arc<SharedStreamState>,
        session: Arc<PortalSessionGuard>,
    ) -> Result<Self, HostError> {
        let pw = PipeWireLib::load()?;

        PW_INIT_ONCE.call_once(|| {
            // SAFETY: `pw_init(NULL, NULL)` is safe to call once per process.
            unsafe {
                (pw.init)(ptr::null_mut(), ptr::null_mut());
            }
        });

        let loop_name = CString::new("yukon-pipewire").expect("valid C string");
        // SAFETY: Valid NUL-terminated string, NULL properties allowed by PipeWire API.
        let thread_loop = unsafe { (pw.thread_loop_new)(loop_name.as_ptr(), ptr::null()) };
        if thread_loop.is_null() {
            // SAFETY: Closing `pipewire_fd` on early failure since PipeWire did not take ownership.
            unsafe {
                libc::close(pipewire_fd);
            }
            return Err(HostError::Capture(
                "failed to create PipeWire thread loop".into(),
            ));
        }

        // SAFETY: `thread_loop` is non-null.
        let pw_loop = unsafe { (pw.thread_loop_get_loop)(thread_loop) };
        let context = unsafe { (pw.context_new)(pw_loop, ptr::null_mut(), 0) };
        if context.is_null() {
            unsafe {
                libc::close(pipewire_fd);
                (pw.thread_loop_destroy)(thread_loop);
            }
            return Err(HostError::Capture(
                "failed to create PipeWire context".into(),
            ));
        }

        // `pw_context_connect_fd` takes ownership of `pipewire_fd` on success.
        let core = unsafe { (pw.context_connect_fd)(context, pipewire_fd, ptr::null_mut(), 0) };
        if core.is_null() {
            unsafe {
                libc::close(pipewire_fd);
                (pw.context_destroy)(context);
                (pw.thread_loop_destroy)(thread_loop);
            }
            return Err(HostError::Capture(
                "failed to connect to PipeWire remote fd".into(),
            ));
        }

        let props_str =
            CString::new("media.type=Video media.category=Capture media.role=Screen").unwrap();
        let stream_name = CString::new("yukon-capture").unwrap();
        let props = unsafe { (pw.properties_new_string)(props_str.as_ptr()) };
        let stream = unsafe { (pw.stream_new)(core, stream_name.as_ptr(), props) };
        if stream.is_null() {
            unsafe {
                (pw.core_disconnect)(core);
                (pw.context_destroy)(context);
                (pw.thread_loop_destroy)(thread_loop);
            }
            return Err(HostError::Capture(
                "failed to create PipeWire video stream".into(),
            ));
        }

        let mut ctx = Box::new(CallbackCtx {
            pw: Arc::clone(&pw),
            stream,
            shared: Arc::clone(&shared),
            spa_format: 0,
            width: 0,
            height: 0,
            scratch_rgba: Vec::new(),
            logged_first_frame: false,
            logged_unsupported_buf: false,
        });
        let mut listener = Box::new(SpaHook::zeroed());

        let enum_format_pod = build_video_enum_format_pod(fps);
        let mut param_ptr = enum_format_pod.as_ptr().cast::<SpaPod>();

        unsafe {
            (pw.thread_loop_lock)(thread_loop);
            (pw.stream_add_listener)(
                stream,
                listener.as_mut(),
                &STREAM_EVENTS,
                (ctx.as_mut() as *mut CallbackCtx).cast::<c_void>(),
            );
            let connect_res = (pw.stream_connect)(
                stream,
                PW_DIRECTION_INPUT,
                node_id,
                PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS,
                &mut param_ptr,
                1,
            );
            (pw.thread_loop_unlock)(thread_loop);

            if connect_res < 0 {
                (pw.stream_destroy)(stream);
                (pw.core_disconnect)(core);
                (pw.context_destroy)(context);
                (pw.thread_loop_destroy)(thread_loop);
                return Err(HostError::Capture(format!(
                    "pw_stream_connect failed with code {connect_res}"
                )));
            }

            let start_res = (pw.thread_loop_start)(thread_loop);
            if start_res < 0 {
                (pw.stream_destroy)(stream);
                (pw.core_disconnect)(core);
                (pw.context_destroy)(context);
                (pw.thread_loop_destroy)(thread_loop);
                return Err(HostError::Capture(format!(
                    "pw_thread_loop_start failed with code {start_res}"
                )));
            }
        }

        Ok(Self {
            pw,
            thread_loop,
            context,
            core,
            stream,
            _listener: listener,
            _ctx: ctx,
            _session: session,
        })
    }
}

impl ScreenCapturer for WaylandPipeWireCapturer {
    fn dimensions(&self) -> (u32, u32) {
        if let Ok(dims) = self.shared.frame_size.lock() {
            if *dims != (0, 0) {
                return *dims;
            }
        }
        self.shared
            .logical_size
            .lock()
            .map(|d| *d)
            .unwrap_or((0, 0))
    }

    fn backend_name(&self) -> &'static str {
        "wayland"
    }

    fn on_idle(&mut self) {
        // Release the portal + PipeWire session whenever no viewer is connected so the
        // compositor's desktop sharing indicator disappears immediately while idle.
        if let Some(active) = self.active.take() {
            let session = Arc::clone(&active._session);
            if let Ok(mut guard) = self.input_target.lock() {
                *guard = None;
            }
            drop(active);
            self.rt_handle.block_on(session.close_now());
        } else if let Ok(mut guard) = self.input_target.lock() {
            *guard = None;
        }
        self.shared.session_closed.store(false, Ordering::SeqCst);
        self.shared.awaiting_idle.store(false, Ordering::SeqCst);
        self.last_reconnect = None;
        if let Ok(mut frame) = self.shared.latest_frame.lock() {
            *frame = None;
        }
    }

    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError> {
        // If the user clicked "Stop sharing" in the GNOME/KDE tray indicator, tear down the
        // portal session and wait for the disconnected viewer(s) to drop to zero instead of
        // immediately reopening the portal behind their back.
        if self.shared.awaiting_idle.load(Ordering::SeqCst) {
            if let Some(old) = self.active.take() {
                let session = Arc::clone(&old._session);
                if let Ok(mut guard) = self.input_target.lock() {
                    *guard = None;
                }
                drop(old);
                self.rt_handle.block_on(session.close_now());
            }
            return Ok(None);
        }

        let needs_reconnect =
            self.active.is_none() || self.shared.session_closed.load(Ordering::SeqCst);
        if needs_reconnect {
            // Tear down any closed PipeWire session before attempting reconnect.
            if let Some(old) = self.active.take() {
                let session = Arc::clone(&old._session);
                if let Ok(mut guard) = self.input_target.lock() {
                    *guard = None;
                }
                drop(old);
                self.rt_handle.block_on(session.close_now());
            } else if let Ok(mut guard) = self.input_target.lock() {
                *guard = None;
            }

            // Avoid tight reconnect loops if the user repeatedly cancels the portal prompt.
            if self
                .last_reconnect
                .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
            {
                return Ok(None);
            }
            self.last_reconnect = Some(Instant::now());

            match self.rt_handle.block_on(open_wayland_pipewire_session(
                self.fps,
                Arc::clone(&self.shared),
                Arc::clone(&self.input_target),
                Arc::clone(&self.disconnect_viewers),
            )) {
                Ok((session, _has_input)) => {
                    self.active = Some(session);
                }
                Err(err) => {
                    if err.to_string().contains("cancelled") {
                        self.shared.awaiting_idle.store(true, Ordering::SeqCst);
                        self.disconnect_viewers.notify_waiters();
                    }
                    return Err(err);
                }
            }
        }

        if let Ok(err) = self.shared.stream_error.lock() {
            if let Some(msg) = err.as_ref() {
                return Err(HostError::Capture(msg.clone()));
            }
        }
        let guard = self
            .shared
            .latest_frame
            .lock()
            .map_err(|_| HostError::Capture("PipeWire frame mutex poisoned".into()))?;
        Ok(guard.clone())
    }
}

enum PortalInputEvent {
    MouseMove { x_norm: u16, y_norm: u16 },
    MouseButton { button: u8, pressed: bool },
    MouseScroll { dx: i16, dy: i16 },
    KeyEvent { scancode: u16, pressed: bool },
}

/// Wayland input injector using `org.freedesktop.portal.RemoteDesktop`.
pub struct WaylandPortalInputInjector {
    tx: mpsc::UnboundedSender<PortalInputEvent>,
}

impl WaylandPortalInputInjector {
    fn spawn(target: SharedInputTarget, logical_size: Arc<SharedStreamState>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<PortalInputEvent>();

        tokio::spawn(async move {
            let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();

            while let Some(mut ev) = rx.recv().await {
                let current = target
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|t| (Arc::clone(&t.session), t.node_id)));
                let Some((session, node_id)) = current else {
                    continue;
                };
                let Ok(proxy) = Proxy::new(
                    &session.conn,
                    PORTAL_DEST,
                    PORTAL_PATH,
                    PORTAL_REMOTEDESKTOP_IFACE,
                )
                .await
                else {
                    continue;
                };
                let sess_ref: ObjectPath<'_> = session.session_path.as_ref();

                // Coalesce back-to-back pointer moves so D-Bus calls never build latency.
                if matches!(ev, PortalInputEvent::MouseMove { .. }) {
                    while let Ok(next) = rx.try_recv() {
                        if matches!(next, PortalInputEvent::MouseMove { .. }) {
                            ev = next;
                        } else {
                            dispatch_portal_input(
                                &proxy,
                                &sess_ref,
                                &empty_opts,
                                node_id,
                                &logical_size,
                                ev,
                            )
                            .await;
                            ev = next;
                            break;
                        }
                    }
                }
                dispatch_portal_input(&proxy, &sess_ref, &empty_opts, node_id, &logical_size, ev)
                    .await;
            }
        });

        Self { tx }
    }
}

async fn dispatch_portal_input(
    proxy: &Proxy<'_>,
    session: &ObjectPath<'_>,
    opts: &HashMap<&str, Value<'_>>,
    node_id: u32,
    shared: &SharedStreamState,
    ev: PortalInputEvent,
) {
    match ev {
        PortalInputEvent::MouseMove { x_norm, y_norm } => {
            let (w, h) = shared
                .logical_size
                .lock()
                .map(|d| *d)
                .unwrap_or((1920, 1080));
            let w = w.max(1);
            let h = h.max(1);
            let x = (f64::from(x_norm) / 65535.0) * f64::from(w - 1);
            let y = (f64::from(y_norm) / 65535.0) * f64::from(h - 1);
            let _: Result<(), _> = proxy
                .call(
                    "NotifyPointerMotionAbsolute",
                    &(session, opts, node_id, x, y),
                )
                .await;
        }
        PortalInputEvent::MouseButton { button, pressed } => {
            let evdev_btn: i32 = match button {
                0 | 1 => 0x110, // BTN_LEFT
                2 => 0x112,     // BTN_MIDDLE
                3 => 0x111,     // BTN_RIGHT
                _ => return,
            };
            let state: u32 = u32::from(pressed);
            let _: Result<(), _> = proxy
                .call("NotifyPointerButton", &(session, opts, evdev_btn, state))
                .await;
        }
        PortalInputEvent::MouseScroll { dx, dy } => {
            if dy != 0 {
                // Vertical axis (0): negative steps scroll up, positive steps scroll down.
                let mag = (i32::from(dy.unsigned_abs()).max(1) / 120).clamp(1, 5);
                let steps = if dy > 0 { -mag } else { mag };
                let _: Result<(), _> = proxy
                    .call("NotifyPointerAxisDiscrete", &(session, opts, 0u32, steps))
                    .await;
            }
            if dx != 0 {
                let mag = (i32::from(dx.unsigned_abs()).max(1) / 120).clamp(1, 5);
                let steps = if dx > 0 { mag } else { -mag };
                let _: Result<(), _> = proxy
                    .call("NotifyPointerAxisDiscrete", &(session, opts, 1u32, steps))
                    .await;
            }
        }
        PortalInputEvent::KeyEvent { scancode, pressed } => {
            if scancode == 0 || scancode > 248 {
                return;
            }
            let _: Result<(), _> = proxy
                .call(
                    "NotifyKeyboardKeycode",
                    &(session, opts, i32::from(scancode), u32::from(pressed)),
                )
                .await;
        }
    }
}

impl InputInjector for WaylandPortalInputInjector {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError> {
        self.tx
            .send(PortalInputEvent::MouseMove { x_norm, y_norm })
            .map_err(|_| HostError::Input("Wayland portal input channel closed".into()))
    }

    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError> {
        self.tx
            .send(PortalInputEvent::MouseButton { button, pressed })
            .map_err(|_| HostError::Input("Wayland portal input channel closed".into()))
    }

    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError> {
        self.tx
            .send(PortalInputEvent::MouseScroll { dx, dy })
            .map_err(|_| HostError::Input("Wayland portal input channel closed".into()))
    }

    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError> {
        self.tx
            .send(PortalInputEvent::KeyEvent { scancode, pressed })
            .map_err(|_| HostError::Input("Wayland portal input channel closed".into()))
    }
}

// ---------------------------------------------------------------------------
// D-Bus xdg-desktop-portal orchestration
// ---------------------------------------------------------------------------

fn restore_token_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("yukon").join("wayland-portal.token"))
}

fn load_restore_token() -> Option<String> {
    let path = restore_token_path()?;
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn save_restore_token(token: &str) {
    let Some(path) = restore_token_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(&path, token).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
    }
}

fn clear_restore_token() {
    if let Some(path) = restore_token_path() {
        let _ = fs::remove_file(path);
    }
}

fn next_token(prefix: &str) -> String {
    let n = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("yukon_{prefix}_{pid}_{n}")
}

fn expected_request_path(conn: &Connection, handle_token: &str) -> Result<String, HostError> {
    let unique = conn
        .unique_name()
        .ok_or_else(|| HostError::Capture("D-Bus connection has no unique name".into()))?;
    let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
    Ok(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{handle_token}"
    ))
}

async fn call_portal_request<F, Fut>(
    conn: &Connection,
    handle_token: &str,
    invoke: F,
) -> Result<HashMap<String, OwnedValue>, HostError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<OwnedObjectPath, zbus::Error>>,
{
    let req_path = expected_request_path(conn, handle_token)?;
    let req_proxy = Proxy::new(conn, PORTAL_DEST, req_path.as_str(), PORTAL_REQUEST_IFACE)
        .await
        .map_err(|e| HostError::Capture(format!("failed to create portal request proxy: {e}")))?;

    // Subscribe BEFORE issuing the D-Bus call so fast portal responses are never missed.
    let mut responses = req_proxy
        .receive_signal("Response")
        .await
        .map_err(|e| HostError::Capture(format!("failed to subscribe to portal Response: {e}")))?;

    let _returned_handle = invoke()
        .await
        .map_err(|e| HostError::Capture(format!("portal D-Bus call failed: {e}")))?;

    let signal = responses
        .next()
        .await
        .ok_or_else(|| HostError::Capture("portal Response signal stream ended".into()))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = signal
        .body()
        .deserialize()
        .map_err(|e| HostError::Capture(format!("failed to parse portal Response: {e}")))?;

    match code {
        0 => Ok(results),
        1 => Err(HostError::Capture(
            "Wayland screen sharing permission was cancelled by the user".into(),
        )),
        other => Err(HostError::Capture(format!(
            "Wayland portal request failed with response code {other}"
        ))),
    }
}

fn extract_stream_info(
    results: &HashMap<String, OwnedValue>,
) -> Result<(u32, (u32, u32)), HostError> {
    let streams_val = results
        .get("streams")
        .ok_or_else(|| HostError::Capture("portal Start returned no video streams".into()))?;

    type StreamEntry = (u32, HashMap<String, OwnedValue>);
    let streams: Vec<StreamEntry> = streams_val
        .try_clone()
        .map_err(|e| HostError::Capture(format!("failed to clone streams value: {e}")))?
        .try_into()
        .map_err(|e| HostError::Capture(format!("unexpected portal streams format: {e}")))?;

    let (node_id, props) = streams
        .into_iter()
        .next()
        .ok_or_else(|| HostError::Capture("portal Start returned an empty stream list".into()))?;

    let size = props
        .get("size")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| <(i32, i32)>::try_from(v).ok())
        .map(|(w, h)| (w.max(0) as u32, h.max(0) as u32))
        .unwrap_or((0, 0));

    Ok((node_id, size))
}

async fn open_portal_session_once(
    conn: &Connection,
    use_remote_desktop: bool,
    restore_token: Option<&str>,
) -> Result<(OwnedObjectPath, u32, (u32, u32), bool, Option<String>), HostError> {
    let sc_proxy = Proxy::new(conn, PORTAL_DEST, PORTAL_PATH, PORTAL_SCREENCAST_IFACE)
        .await
        .map_err(|e| HostError::Capture(format!("failed to open ScreenCast portal proxy: {e}")))?;

    let rd_proxy = if use_remote_desktop {
        Some(
            Proxy::new(conn, PORTAL_DEST, PORTAL_PATH, PORTAL_REMOTEDESKTOP_IFACE)
                .await
                .map_err(|e| {
                    HostError::Capture(format!("failed to open RemoteDesktop portal proxy: {e}"))
                })?,
        )
    } else {
        None
    };

    // 1. CreateSession
    let create_token = next_token("create");
    let session_token = next_token("session");
    let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
    create_opts.insert("handle_token", Value::from(create_token.as_str()));
    create_opts.insert("session_handle_token", Value::from(session_token.as_str()));

    let create_res = call_portal_request(conn, &create_token, || async {
        if let Some(ref rd) = rd_proxy {
            rd.call("CreateSession", &(create_opts,)).await
        } else {
            sc_proxy.call("CreateSession", &(create_opts,)).await
        }
    })
    .await?;

    let session_str: String = create_res
        .get("session_handle")
        .ok_or_else(|| HostError::Capture("portal CreateSession missing session_handle".into()))?
        .try_clone()
        .map_err(|e| HostError::Capture(format!("invalid session_handle: {e}")))?
        .try_into()
        .map_err(|e| HostError::Capture(format!("session_handle is not a string: {e}")))?;

    let session_path: OwnedObjectPath = ObjectPath::try_from(session_str)
        .map_err(|e| HostError::Capture(format!("invalid session object path: {e}")))?
        .into();

    // 2. SelectDevices (when using RemoteDesktop)
    if let Some(ref rd) = rd_proxy {
        let dev_token = next_token("devices");
        let mut dev_opts: HashMap<&str, Value<'_>> = HashMap::new();
        dev_opts.insert("handle_token", Value::from(dev_token.as_str()));
        dev_opts.insert("types", Value::from(3u32)); // 1=Keyboard | 2=Pointer
        dev_opts.insert("persist_mode", Value::from(2u32)); // Persist until explicitly revoked
        if let Some(tok) = restore_token {
            dev_opts.insert("restore_token", Value::from(tok));
        }

        let sess_ref: ObjectPath<'_> = session_path.as_ref();
        call_portal_request(conn, &dev_token, || async {
            rd.call("SelectDevices", &(sess_ref, dev_opts)).await
        })
        .await?;
    }

    // 3. SelectSources on ScreenCast
    let cursor_modes: u32 = sc_proxy
        .get_property("AvailableCursorModes")
        .await
        .unwrap_or(1);
    let cursor_mode = if (cursor_modes & 2) != 0 { 2u32 } else { 1u32 };

    let src_token = next_token("sources");
    let mut src_opts: HashMap<&str, Value<'_>> = HashMap::new();
    src_opts.insert("handle_token", Value::from(src_token.as_str()));
    src_opts.insert("types", Value::from(1u32)); // Monitor
    src_opts.insert("multiple", Value::from(false));
    src_opts.insert("cursor_mode", Value::from(cursor_mode));
    if rd_proxy.is_none() {
        src_opts.insert("persist_mode", Value::from(2u32));
        if let Some(tok) = restore_token {
            src_opts.insert("restore_token", Value::from(tok));
        }
    }

    let sess_ref: ObjectPath<'_> = session_path.as_ref();
    call_portal_request(conn, &src_token, || async {
        sc_proxy.call("SelectSources", &(sess_ref, src_opts)).await
    })
    .await?;

    // 4. Start (opens native GNOME/KDE permission dialog unless restored via token)
    let start_token = next_token("start");
    let mut start_opts: HashMap<&str, Value<'_>> = HashMap::new();
    start_opts.insert("handle_token", Value::from(start_token.as_str()));

    let sess_ref: ObjectPath<'_> = session_path.as_ref();
    let start_res = call_portal_request(conn, &start_token, || async {
        if let Some(ref rd) = rd_proxy {
            rd.call("Start", &(sess_ref, "", start_opts)).await
        } else {
            sc_proxy.call("Start", &(sess_ref, "", start_opts)).await
        }
    })
    .await?;

    let (node_id, logical_size) = extract_stream_info(&start_res)?;
    let authorized_devices: u32 = start_res
        .get("devices")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let new_token: Option<String> = start_res
        .get("restore_token")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| String::try_from(v).ok())
        .filter(|s| !s.is_empty());

    Ok((
        session_path,
        node_id,
        logical_size,
        use_remote_desktop && authorized_devices != 0,
        new_token,
    ))
}

async fn open_wayland_pipewire_session(
    fps: u32,
    shared: Arc<SharedStreamState>,
    input_target: SharedInputTarget,
    disconnect_viewers: Arc<Notify>,
) -> Result<(ActivePipeWireSession, bool), HostError> {
    let conn = Connection::session()
        .await
        .map_err(|e| HostError::Capture(format!("failed to connect to D-Bus session bus: {e}")))?;

    let saved_token = load_restore_token();
    if saved_token.is_none() {
        println!(
            "yukon-host: Wayland session detected; approve the desktop sharing prompt to select monitor and input permissions..."
        );
    }

    // Try unified RemoteDesktop + ScreenCast first; if saved token failed, retry without token;
    // if RemoteDesktop portal is unavailable on this compositor, fall back to ScreenCast-only.
    let session_result = match open_portal_session_once(&conn, true, saved_token.as_deref()).await {
        Ok(ok) => Ok(ok),
        Err(first_err) if saved_token.is_some() => {
            clear_restore_token();
            println!(
                "yukon-host: saved Wayland portal token expired; approve the desktop sharing prompt..."
            );
            open_portal_session_once(&conn, true, None)
                .await
                .or(Err(first_err))
        }
        Err(err) => Err(err),
    };

    let (session_path, node_id, logical_size, has_remote_input, new_token) = match session_result {
        Ok((path, node, size, input, tok)) => (path, node, size, input, tok),
        Err(rd_err) => {
            // If user explicitly cancelled, do not pop up a second ScreenCast dialog.
            if rd_err.to_string().contains("cancelled") {
                return Err(rd_err);
            }
            eprintln!(
                "yukon-host: Wayland RemoteDesktop portal unavailable ({rd_err}); falling back to ScreenCast-only"
            );
            let (path, node, size, input, tok) = open_portal_session_once(&conn, false, None)
                .await
                .map_err(|sc_err| {
                    HostError::Capture(format!(
                        "Wayland portal initialization failed (RemoteDesktop: {rd_err}; ScreenCast: {sc_err})"
                    ))
                })?;
            (path, node, size, input, tok)
        }
    };

    if let Some(tok) = new_token {
        save_restore_token(&tok);
    }

    if let Ok(mut ls) = shared.logical_size.lock() {
        *ls = logical_size;
    }
    if let Ok(mut err) = shared.stream_error.lock() {
        *err = None;
    }
    shared.session_closed.store(false, Ordering::SeqCst);

    // Watch for `Session::Closed` (e.g. clicking the desktop sharing indicator).
    // Disconnect all currently active viewers so the viewer session actually ends and the portal
    // stays closed, while keeping `yukon-host` online and ready for future connections.
    let watcher_handle = {
        let watch_conn = conn.clone();
        let watch_path = session_path.clone();
        let watch_shared = Arc::clone(&shared);
        let watch_target = Arc::clone(&input_target);
        let watch_disconnect = Arc::clone(&disconnect_viewers);
        tokio::spawn(async move {
            if let Ok(sess_proxy) = Proxy::new(
                &watch_conn,
                PORTAL_DEST,
                watch_path.as_str(),
                PORTAL_SESSION_IFACE,
            )
            .await
            {
                if let Ok(mut closed_stream) = sess_proxy.receive_signal("Closed").await {
                    if closed_stream.next().await.is_some() {
                        watch_shared.session_closed.store(true, Ordering::SeqCst);
                        watch_shared.awaiting_idle.store(true, Ordering::SeqCst);
                        if let Ok(mut guard) = watch_target.lock() {
                            *guard = None;
                        }
                        watch_disconnect.notify_waiters();
                        println!(
                            "yukon-host: Wayland sharing stopped from desktop indicator; disconnecting active viewers (host stays online)"
                        );
                    }
                }
            }
        })
    };

    let sc_proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, PORTAL_SCREENCAST_IFACE)
        .await
        .map_err(|e| HostError::Capture(format!("failed to open ScreenCast proxy: {e}")))?;
    let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
    let sess_ref: ObjectPath<'_> = session_path.as_ref();
    let owned_fd: OwnedFd = sc_proxy
        .call("OpenPipeWireRemote", &(sess_ref, empty_opts))
        .await
        .map_err(|e| HostError::Capture(format!("OpenPipeWireRemote failed: {e}")))?;

    let raw_fd: RawFd = std::os::fd::OwnedFd::from(owned_fd).into_raw_fd();
    let session_guard = Arc::new(PortalSessionGuard {
        conn,
        session_path,
        watcher: Mutex::new(Some(watcher_handle)),
        closed: AtomicBool::new(false),
    });

    let active = ActivePipeWireSession::start(
        raw_fd,
        node_id,
        fps,
        Arc::clone(&shared),
        Arc::clone(&session_guard),
    )?;

    if has_remote_input {
        if let Ok(mut guard) = input_target.lock() {
            *guard = Some(WaylandInputTarget {
                session: session_guard,
                node_id,
            });
        }
    }

    Ok((active, has_remote_input))
}

/// Initializes on-demand Wayland capture (PipeWire) and input injection (`RemoteDesktop` portal).
///
/// The `xdg-desktop-portal` session is intentionally NOT opened at startup so the compositor's
/// desktop sharing indicator never appears while no viewer is connected. Capture starts when the
/// first viewer connects and closes synchronously as soon as the last viewer disconnects.
pub async fn create_wayland_backends(
    fps: u32,
    disconnect_viewers: Arc<Notify>,
) -> Result<(Box<dyn ScreenCapturer>, Option<Box<dyn InputInjector>>), HostError> {
    // Verify libpipewire is loadable up front without touching the portal or showing any UI.
    let _ = PipeWireLib::load()?;

    let shared = Arc::new(SharedStreamState {
        latest_frame: Mutex::new(None),
        logical_size: Mutex::new((0, 0)),
        frame_size: Mutex::new((0, 0)),
        stream_error: Mutex::new(None),
        session_closed: AtomicBool::new(false),
        awaiting_idle: AtomicBool::new(false),
    });
    let input_target: SharedInputTarget = Arc::new(Mutex::new(None));

    let capturer = WaylandPipeWireCapturer {
        fps,
        rt_handle: tokio::runtime::Handle::current(),
        shared: Arc::clone(&shared),
        input_target: Arc::clone(&input_target),
        disconnect_viewers,
        active: None,
        last_reconnect: None,
    };

    let injector: Option<Box<dyn InputInjector>> = Some(Box::new(
        WaylandPortalInputInjector::spawn(input_target, shared),
    ));

    Ok((Box::new(capturer), injector))
}

#[cfg(test)]
mod tests {
    use super::{
        build_param_buffers_pod, build_video_enum_format_pod, convert_pipewire_frame_to_rgba,
        parse_video_format_pod, PodBuilder, SPA_FORMAT_MEDIA_SUBTYPE, SPA_FORMAT_MEDIA_TYPE,
        SPA_FORMAT_VIDEO_FORMAT, SPA_FORMAT_VIDEO_SIZE, SPA_MEDIA_SUBTYPE_RAW,
        SPA_MEDIA_TYPE_VIDEO, SPA_PARAM_FORMAT, SPA_TYPE_OBJECT, SPA_TYPE_OBJECT_FORMAT,
        SPA_TYPE_RECTANGLE, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRX, SPA_VIDEO_FORMAT_RGBA,
        SPA_VIDEO_FORMAT_XRGB,
    };

    #[test]
    fn test_enum_format_and_buffers_pods_are_8_byte_aligned() {
        let enum_pod = build_video_enum_format_pod(30);
        assert_eq!(enum_pod.len() % 8, 0);
        let parsed = parse_video_format_pod(&enum_pod).expect("enum format should parse default");
        assert_eq!(parsed, (SPA_VIDEO_FORMAT_BGRX, 1920, 1080));

        let buf_pod = build_param_buffers_pod();
        assert_eq!(buf_pod.len() % 8, 0);
        assert!(buf_pod.len() >= 32);
    }

    #[test]
    fn test_parse_negotiated_format_pod() {
        let mut b = PodBuilder::new();
        let obj = b.begin_pod(SPA_TYPE_OBJECT);
        b.push_u32(SPA_TYPE_OBJECT_FORMAT);
        b.push_u32(SPA_PARAM_FORMAT);
        b.prop_id(SPA_FORMAT_MEDIA_TYPE, SPA_MEDIA_TYPE_VIDEO);
        b.prop_id(SPA_FORMAT_MEDIA_SUBTYPE, SPA_MEDIA_SUBTYPE_RAW);
        b.prop_id(SPA_FORMAT_VIDEO_FORMAT, SPA_VIDEO_FORMAT_BGRA);
        // Plain SPA_TYPE_RECTANGLE property (1920x1080)
        b.push_u32(SPA_FORMAT_VIDEO_SIZE);
        b.push_u32(0);
        b.push_u32(8);
        b.push_u32(SPA_TYPE_RECTANGLE);
        b.push_u32(2560);
        b.push_u32(1440);
        b.end_pod(obj);

        let pod = b.into_bytes();
        assert_eq!(
            parse_video_format_pod(&pod),
            Some((SPA_VIDEO_FORMAT_BGRA, 2560, 1440))
        );
    }

    #[test]
    fn test_convert_pipewire_frame_respects_stride_and_pixel_format() {
        // 2x2 BGRx image with 12-byte stride (4 bytes padding per row).
        let src = [
            10, 20, 30, 0, 40, 50, 60, 0, 0xFF, 0xFF, 0xFF, 0xFF, // row 0 + 4B pad
            70, 80, 90, 0, 100, 110, 120, 0, 0xEE, 0xEE, 0xEE, 0xEE, // row 1 + 4B pad
        ];
        let mut dst = Vec::new();
        assert!(convert_pipewire_frame_to_rgba(
            SPA_VIDEO_FORMAT_BGRX,
            &src,
            2,
            2,
            12,
            &mut dst
        ));
        assert_eq!(
            dst,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255, // row 0
                90, 80, 70, 255, 120, 110, 100, 255, // row 1
            ]
        );

        // RGBA preserves RGB and forces opaque alpha.
        let rgba_src = [1, 2, 3, 0, 4, 5, 6, 128];
        assert!(convert_pipewire_frame_to_rgba(
            SPA_VIDEO_FORMAT_RGBA,
            &rgba_src,
            2,
            1,
            8,
            &mut dst
        ));
        assert_eq!(dst, vec![1, 2, 3, 255, 4, 5, 6, 255]);

        // xRGB shifts channels right by 1 byte.
        let xrgb_src = [0, 11, 22, 33];
        assert!(convert_pipewire_frame_to_rgba(
            SPA_VIDEO_FORMAT_XRGB,
            &xrgb_src,
            1,
            1,
            4,
            &mut dst
        ));
        assert_eq!(dst, vec![11, 22, 33, 255]);
    }
}
