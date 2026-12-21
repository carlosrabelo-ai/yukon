use std::ffi::{c_int, c_uint, c_void, CString};
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::ptr;

use crate::config::MonitorSelection;

use super::{CapturedFrame, HostError, MonitorInfo, ScreenCapturer};

// Linux DRM ioctl numbers (`linux/drm.h` & `linux/drm_mode.h`, x86_64/aarch64 ABI).
const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = 0x4008_6409;
const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::c_ulong = 0xC00C_642D;
const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = 0xC040_64A0;
const DRM_IOCTL_MODE_GETCRTC: libc::c_ulong = 0xC068_64A1;
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = 0xC014_64A6;
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = 0xC050_64A7;
const DRM_IOCTL_MODE_GETFB: libc::c_ulong = 0xC01C_64AD;
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = 0xC010_64B3;
const DRM_IOCTL_MODE_GETFB2: libc::c_ulong = 0xC064_64CE;

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_FB_MODIFIERS: u32 = 1 << 1;
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00FF_FFFF_FFFF_FFFF;

// Standard 32-bit DRM FourCC codes (little-endian ASCII).
pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

#[repr(C)]
#[derive(Default)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeFbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeFbCmd2 {
    fb_id: u32,
    width: u32,
    height: u32,
    pixel_format: u32,
    flags: u32,
    handles: [u32; 4],
    pitches: [u32; 4],
    offsets: [u32; 4],
    modifier: [u64; 4],
}

#[repr(C)]
#[derive(Default)]
struct DrmPrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmGemClose {
    handle: u32,
    pad: u32,
}

/// Formats a Linux DRM connector type + type_id into standard kernel names (`DP-1`, `HDMI-A-1`, `eDP-1`, ...).
#[must_use]
pub fn format_connector_name(connector_type: u32, type_id: u32) -> String {
    let prefix = match connector_type {
        1 => "VGA",
        2 => "DVI-I",
        3 => "DVI-D",
        4 => "DVI-A",
        5 => "Composite",
        6 => "SVIDEO",
        7 => "LVDS",
        8 => "Component",
        9 => "9PinDIN",
        10 => "DP",
        11 => "HDMI-A",
        12 => "HDMI-B",
        13 => "TV",
        14 => "eDP",
        15 => "Virtual",
        16 => "DSI",
        17 => "DPI",
        18 => "Writeback",
        19 => "SPI",
        20 => "USB",
        _ => "Unknown",
    };
    format!("{prefix}-{type_id}")
}

/// Converts a linear 32-bit DRM framebuffer (`XR24`/`AR24`/`XB24`/`AB24`) with row `pitch` to packed RGBA8888.
pub fn convert_drm_linear_to_rgba(
    fourcc: u32,
    src: &[u8],
    width: usize,
    height: usize,
    pitch: usize,
    dst: &mut Vec<u8>,
) -> bool {
    let row_bytes = match width.checked_mul(4) {
        Some(n) if n > 0 => n,
        _ => return false,
    };
    let stride = if pitch >= row_bytes { pitch } else { row_bytes };
    let required = match height
        .checked_sub(1)
        .and_then(|last| last.checked_mul(stride))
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
        let start = row * stride;
        let line = &src[start..start + row_bytes];
        match fourcc {
            DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[2]);
                    dst.push(px[1]);
                    dst.push(px[0]);
                    dst.push(255);
                }
            }
            DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => {
                for px in line.as_chunks::<4>().0 {
                    dst.push(px[0]);
                    dst.push(px[1]);
                    dst.push(px[2]);
                    dst.push(255);
                }
            }
            _ => return false,
        }
    }
    true
}

/// Selects the target DRM output index from a list of discovered outputs.
#[must_use]
pub fn resolve_drm_output_index(count: usize, selection: MonitorSelection) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match selection {
        MonitorSelection::Index(i) => Some(i.min(count - 1)),
        MonitorSelection::All => Some(0),
    }
}

// ---------------------------------------------------------------------------
// Optional dynamic GBM + EGL + GLESv2 readback for GPU-tiled DMA-BUF modifiers
// ---------------------------------------------------------------------------

const EGL_NO_DISPLAY: *mut c_void = ptr::null_mut();
const EGL_NO_CONTEXT: *mut c_void = ptr::null_mut();
const EGL_NO_SURFACE: *mut c_void = ptr::null_mut();
const EGL_NO_IMAGE_KHR: *mut c_void = ptr::null_mut();

const EGL_NONE: i32 = 0x3038;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES2_BIT: i32 = 0x0004;
const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_PLATFORM_GBM_KHR: u32 = 0x31D7;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_NEAREST: i32 = 0x2600;

struct EglDmabufReader {
    gbm_device: *mut c_void,
    egl_display: *mut c_void,
    egl_context: *mut c_void,
    fbo: u32,
    tex: u32,
    gbm_device_destroy: unsafe extern "C" fn(*mut c_void),
    egl_make_current:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> c_uint,
    egl_destroy_context: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_uint,
    egl_terminate: unsafe extern "C" fn(*mut c_void) -> c_uint,
    egl_create_image:
        unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void,
    egl_destroy_image: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_uint,
    gl_bind_framebuffer: unsafe extern "C" fn(u32, u32),
    gl_bind_texture: unsafe extern "C" fn(u32, u32),
    gl_framebuffer_texture_2d: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    gl_check_framebuffer_status: unsafe extern "C" fn(u32) -> u32,
    gl_pixel_storei: unsafe extern "C" fn(u32, i32),
    gl_read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    gl_delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    gl_delete_textures: unsafe extern "C" fn(i32, *const u32),
    gl_egl_image_target_texture_2d: unsafe extern "C" fn(u32, *mut c_void),
}

// SAFETY: Exclusively owned and accessed from the single capture worker thread.
unsafe impl Send for EglDmabufReader {}

fn load_so_sym<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    let cname = CString::new(name).ok()?;
    // SAFETY: `handle` is non-null from `dlopen`; symbol name is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle, cname.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `T` is a C function pointer matching system GBM/EGL/GLESv2 ABI.
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&sym) })
}

impl EglDmabufReader {
    fn try_new(card_fd: RawFd) -> Option<Self> {
        let gbm_name = CString::new("libgbm.so.1").ok()?;
        let egl_name = CString::new("libEGL.so.1").ok()?;
        let gles_name = CString::new("libGLESv2.so.2").ok()?;

        // SAFETY: Standard dynamic library loading for optional tiled DMA-BUF readback.
        let gbm_lib =
            unsafe { libc::dlopen(gbm_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        let egl_lib =
            unsafe { libc::dlopen(egl_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        let gles_lib =
            unsafe { libc::dlopen(gles_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if gbm_lib.is_null() || egl_lib.is_null() || gles_lib.is_null() {
            return None;
        }

        let gbm_create_device: unsafe extern "C" fn(c_int) -> *mut c_void =
            load_so_sym(gbm_lib, "gbm_create_device")?;
        let gbm_device_destroy: unsafe extern "C" fn(*mut c_void) =
            load_so_sym(gbm_lib, "gbm_device_destroy")?;

        let egl_get_proc_address: unsafe extern "C" fn(*const libc::c_char) -> *mut c_void =
            load_so_sym(egl_lib, "eglGetProcAddress")?;
        let egl_get_display: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
            load_so_sym(egl_lib, "eglGetDisplay")?;
        let egl_initialize: unsafe extern "C" fn(*mut c_void, *mut i32, *mut i32) -> c_uint =
            load_so_sym(egl_lib, "eglInitialize")?;
        let egl_bind_api: unsafe extern "C" fn(u32) -> c_uint = load_so_sym(egl_lib, "eglBindAPI")?;
        let egl_choose_config: unsafe extern "C" fn(
            *mut c_void,
            *const i32,
            *mut *mut c_void,
            i32,
            *mut i32,
        ) -> c_uint = load_so_sym(egl_lib, "eglChooseConfig")?;
        let egl_create_context: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *const i32,
        ) -> *mut c_void = load_so_sym(egl_lib, "eglCreateContext")?;
        let egl_make_current: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> c_uint = load_so_sym(egl_lib, "eglMakeCurrent")?;
        let egl_destroy_context: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_uint =
            load_so_sym(egl_lib, "eglDestroyContext")?;
        let egl_terminate: unsafe extern "C" fn(*mut c_void) -> c_uint =
            load_so_sym(egl_lib, "eglTerminate")?;

        let gl_gen_framebuffers: unsafe extern "C" fn(i32, *mut u32) =
            load_so_sym(gles_lib, "glGenFramebuffers")?;
        let gl_gen_textures: unsafe extern "C" fn(i32, *mut u32) =
            load_so_sym(gles_lib, "glGenTextures")?;
        let gl_tex_parameteri: unsafe extern "C" fn(u32, u32, i32) =
            load_so_sym(gles_lib, "glTexParameteri")?;
        let gl_bind_framebuffer: unsafe extern "C" fn(u32, u32) =
            load_so_sym(gles_lib, "glBindFramebuffer")?;
        let gl_bind_texture: unsafe extern "C" fn(u32, u32) =
            load_so_sym(gles_lib, "glBindTexture")?;
        let gl_framebuffer_texture_2d: unsafe extern "C" fn(u32, u32, u32, u32, i32) =
            load_so_sym(gles_lib, "glFramebufferTexture2D")?;
        let gl_check_framebuffer_status: unsafe extern "C" fn(u32) -> u32 =
            load_so_sym(gles_lib, "glCheckFramebufferStatus")?;
        let gl_pixel_storei: unsafe extern "C" fn(u32, i32) =
            load_so_sym(gles_lib, "glPixelStorei")?;
        let gl_read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void) =
            load_so_sym(gles_lib, "glReadPixels")?;
        let gl_delete_framebuffers: unsafe extern "C" fn(i32, *const u32) =
            load_so_sym(gles_lib, "glDeleteFramebuffers")?;
        let gl_delete_textures: unsafe extern "C" fn(i32, *const u32) =
            load_so_sym(gles_lib, "glDeleteTextures")?;

        let load_egl_ext = |name: &str| -> Option<*mut c_void> {
            let cname = CString::new(name).ok()?;
            // SAFETY: Valid NUL-terminated EGL extension name.
            let p = unsafe { egl_get_proc_address(cname.as_ptr()) };
            if p.is_null() {
                None
            } else {
                Some(p)
            }
        };

        let create_img_ptr = load_egl_ext("eglCreateImageKHR")?;
        let destroy_img_ptr = load_egl_ext("eglDestroyImageKHR")?;
        let target_tex_ptr = load_egl_ext("glEGLImageTargetTexture2DOES")?;

        // SAFETY: Extension pointers match Khronos EGL_KHR_image_base / GL_OES_EGL_image ABIs.
        let egl_create_image: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            u32,
            *mut c_void,
            *const i32,
        ) -> *mut c_void = unsafe { std::mem::transmute_copy(&create_img_ptr) };
        let egl_destroy_image: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_uint =
            unsafe { std::mem::transmute_copy(&destroy_img_ptr) };
        let gl_egl_image_target_texture_2d: unsafe extern "C" fn(u32, *mut c_void) =
            unsafe { std::mem::transmute_copy(&target_tex_ptr) };

        // SAFETY: Standard GBM/EGL surfaceless context initialization.
        unsafe {
            let gbm_device = gbm_create_device(card_fd);
            if gbm_device.is_null() {
                return None;
            }

            let egl_display = if let Some(p) = load_egl_ext("eglGetPlatformDisplayEXT") {
                let get_plat: unsafe extern "C" fn(u32, *mut c_void, *const i32) -> *mut c_void =
                    std::mem::transmute_copy(&p);
                get_plat(EGL_PLATFORM_GBM_KHR, gbm_device, ptr::null())
            } else {
                egl_get_display(gbm_device)
            };
            if egl_display == EGL_NO_DISPLAY {
                gbm_device_destroy(gbm_device);
                return None;
            }

            let mut major = 0;
            let mut minor = 0;
            if egl_initialize(egl_display, &mut major, &mut minor) == 0 {
                gbm_device_destroy(gbm_device);
                return None;
            }
            if egl_bind_api(EGL_OPENGL_ES_API) == 0 {
                egl_terminate(egl_display);
                gbm_device_destroy(gbm_device);
                return None;
            }

            let cfg_attrs = [
                EGL_SURFACE_TYPE,
                0,
                EGL_RENDERABLE_TYPE,
                EGL_OPENGL_ES2_BIT,
                EGL_NONE,
            ];
            let mut config = ptr::null_mut();
            let mut n_cfg = 0;
            let _ = egl_choose_config(egl_display, cfg_attrs.as_ptr(), &mut config, 1, &mut n_cfg);
            let ctx_attrs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
            let egl_context = egl_create_context(
                egl_display,
                if n_cfg > 0 { config } else { ptr::null_mut() },
                EGL_NO_CONTEXT,
                ctx_attrs.as_ptr(),
            );
            if egl_context == EGL_NO_CONTEXT {
                egl_terminate(egl_display);
                gbm_device_destroy(gbm_device);
                return None;
            }

            if egl_make_current(egl_display, EGL_NO_SURFACE, EGL_NO_SURFACE, egl_context) == 0 {
                egl_destroy_context(egl_display, egl_context);
                egl_terminate(egl_display);
                gbm_device_destroy(gbm_device);
                return None;
            }

            let mut fbo = 0u32;
            let mut tex = 0u32;
            gl_gen_framebuffers(1, &mut fbo);
            gl_gen_textures(1, &mut tex);
            gl_bind_texture(GL_TEXTURE_2D, tex);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            gl_tex_parameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);

            Some(Self {
                gbm_device,
                egl_display,
                egl_context,
                fbo,
                tex,
                gbm_device_destroy,
                egl_make_current,
                egl_destroy_context,
                egl_terminate,
                egl_create_image,
                egl_destroy_image,
                gl_bind_framebuffer,
                gl_bind_texture,
                gl_framebuffer_texture_2d,
                gl_check_framebuffer_status,
                gl_pixel_storei,
                gl_read_pixels,
                gl_delete_framebuffers,
                gl_delete_textures,
                gl_egl_image_target_texture_2d,
            })
        }
    }

    fn read_dmabuf_rgba(&mut self, desc: DmabufDesc, dst: &mut Vec<u8>) -> bool {
        let mut attrs = vec![
            EGL_WIDTH,
            desc.width as i32,
            EGL_HEIGHT,
            desc.height as i32,
            EGL_LINUX_DRM_FOURCC_EXT,
            desc.fourcc as i32,
            EGL_DMA_BUF_PLANE0_FD_EXT,
            desc.fd,
            EGL_DMA_BUF_PLANE0_OFFSET_EXT,
            desc.offset as i32,
            EGL_DMA_BUF_PLANE0_PITCH_EXT,
            desc.pitch as i32,
        ];
        if let Some(m) = desc.modifier {
            if m != DRM_FORMAT_MOD_INVALID {
                attrs.push(EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT);
                attrs.push((m & 0xFFFF_FFFF) as i32);
                attrs.push(EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT);
                attrs.push((m >> 32) as i32);
            }
        }
        attrs.push(EGL_NONE);

        let byte_len = match (desc.width as usize)
            .checked_mul(desc.height as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) if n > 0 => n,
            _ => return false,
        };
        dst.resize(byte_len, 0);

        // SAFETY: EGL context is owned by this reader; `dst` has exact `width * height * 4` length.
        unsafe {
            if (self.egl_make_current)(
                self.egl_display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                self.egl_context,
            ) == 0
            {
                return false;
            }
            let image = (self.egl_create_image)(
                self.egl_display,
                EGL_NO_CONTEXT,
                EGL_LINUX_DMA_BUF_EXT,
                ptr::null_mut(),
                attrs.as_ptr(),
            );
            if image == EGL_NO_IMAGE_KHR {
                return false;
            }

            (self.gl_bind_texture)(GL_TEXTURE_2D, self.tex);
            (self.gl_egl_image_target_texture_2d)(GL_TEXTURE_2D, image);
            (self.gl_bind_framebuffer)(GL_FRAMEBUFFER, self.fbo);
            (self.gl_framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                self.tex,
                0,
            );

            let complete =
                (self.gl_check_framebuffer_status)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
            if complete {
                (self.gl_pixel_storei)(GL_PACK_ALIGNMENT, 1);
                (self.gl_read_pixels)(
                    0,
                    0,
                    desc.width as i32,
                    desc.height as i32,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    dst.as_mut_ptr().cast::<c_void>(),
                );
                // Force opaque alpha channel.
                for px in dst.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }

            (self.gl_bind_framebuffer)(GL_FRAMEBUFFER, 0);
            let _ = (self.egl_destroy_image)(self.egl_display, image);
            complete
        }
    }
}

struct DmabufDesc {
    fd: RawFd,
    width: u32,
    height: u32,
    fourcc: u32,
    pitch: u32,
    offset: u32,
    modifier: Option<u64>,
}

impl Drop for EglDmabufReader {
    fn drop(&mut self) {
        // SAFETY: Destroying owned GL objects, EGL context/display, and GBM device in reverse order.
        unsafe {
            let _ = (self.egl_make_current)(
                self.egl_display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                self.egl_context,
            );
            (self.gl_delete_framebuffers)(1, &self.fbo);
            (self.gl_delete_textures)(1, &self.tex);
            let _ = (self.egl_make_current)(
                self.egl_display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                EGL_NO_CONTEXT,
            );
            let _ = (self.egl_destroy_context)(self.egl_display, self.egl_context);
            let _ = (self.egl_terminate)(self.egl_display);
            (self.gbm_device_destroy)(self.gbm_device);
        }
    }
}

// ---------------------------------------------------------------------------
// DRM/KMS capturer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct DrmOutput {
    info: MonitorInfo,
    crtc_id: u32,
}

/// Zero-prompt Linux DRM/KMS desktop capturer reading the active CRTC framebuffer directly
/// from `/dev/dri/card*` (works under both Wayland and X11 when run as `root` / `CAP_SYS_ADMIN`).
pub struct DrmKmsCapturer {
    card: File,
    outputs: Vec<DrmOutput>,
    selected_idx: usize,
    egl_reader: Option<EglDmabufReader>,
    egl_init_attempted: bool,
    rgba_buf: Vec<u8>,
}

// SAFETY: Exclusively owned by the single capture worker thread.
unsafe impl Send for DrmKmsCapturer {}

fn drm_ioctl<T>(fd: RawFd, req: libc::c_ulong, arg: &mut T) -> Result<(), HostError> {
    // SAFETY: Standard Linux DRM ioctl with valid open `/dev/dri/card*` fd and `#[repr(C)]` struct.
    let rc = unsafe { libc::ioctl(fd, req as _, arg as *mut T) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        return Err(HostError::Capture(format!(
            "DRM ioctl 0x{req:x} failed: {err}"
        )));
    }
    Ok(())
}

fn close_gem_handle(fd: RawFd, handle: u32) {
    if handle == 0 {
        return;
    }
    let mut close = DrmGemClose { handle, pad: 0 };
    let _ = drm_ioctl(fd, DRM_IOCTL_GEM_CLOSE, &mut close);
}

fn enumerate_drm_outputs(fd: RawFd) -> Result<Vec<DrmOutput>, HostError> {
    let mut res = DrmModeCardRes::default();
    drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;

    let mut connector_ids = vec![0u32; res.count_connectors as usize];
    let mut crtc_ids = vec![0u32; res.count_crtcs as usize];
    let mut encoder_ids = vec![0u32; res.count_encoders as usize];
    let mut fb_ids = vec![0u32; res.count_fbs as usize];

    res.connector_id_ptr = connector_ids.as_mut_ptr() as u64;
    res.crtc_id_ptr = crtc_ids.as_mut_ptr() as u64;
    res.encoder_id_ptr = encoder_ids.as_mut_ptr() as u64;
    res.fb_id_ptr = fb_ids.as_mut_ptr() as u64;
    drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;

    let mut outputs = Vec::new();
    for conn_id in connector_ids {
        let mut conn = DrmModeGetConnector {
            connector_id: conn_id,
            ..Default::default()
        };
        if drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn).is_err() {
            continue;
        }
        if conn.connection != DRM_MODE_CONNECTED || conn.encoder_id == 0 {
            continue;
        }

        let mut enc = DrmModeGetEncoder {
            encoder_id: conn.encoder_id,
            ..Default::default()
        };
        if drm_ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut enc).is_err() || enc.crtc_id == 0 {
            continue;
        }

        let mut crtc = DrmModeCrtc {
            crtc_id: enc.crtc_id,
            ..Default::default()
        };
        if drm_ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc).is_err() {
            continue;
        }
        if crtc.fb_id == 0 || crtc.mode_valid == 0 {
            continue;
        }

        let width = u32::from(crtc.mode.hdisplay);
        let height = u32::from(crtc.mode.vdisplay);
        if width == 0 || height == 0 {
            continue;
        }

        let index = outputs.len();
        let name = format_connector_name(conn.connector_type, conn.connector_type_id);
        outputs.push(DrmOutput {
            info: MonitorInfo {
                index,
                name,
                x: crtc.x as i32,
                y: crtc.y as i32,
                width,
                height,
            },
            crtc_id: enc.crtc_id,
        });
    }

    Ok(outputs)
}

fn find_drm_card_and_outputs() -> Result<(File, Vec<DrmOutput>), HostError> {
    let mut last_err = String::from("no active DRM/KMS outputs found under /dev/dri/card*");
    for idx in 0..8 {
        let path = PathBuf::from(format!("/dev/dri/card{idx}"));
        if !path.exists() {
            continue;
        }
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => match enumerate_drm_outputs(file.as_raw_fd()) {
                Ok(outputs) if !outputs.is_empty() => return Ok((file, outputs)),
                Ok(_) => {
                    last_err = format!("{} has no active CRTC framebuffers", path.display());
                }
                Err(err) => {
                    last_err = format!("{}: {err}", path.display());
                }
            },
            Err(err) => {
                last_err = format!("failed to open {}: {err}", path.display());
            }
        }
    }
    Err(HostError::Capture(last_err))
}

impl DrmKmsCapturer {
    /// Opens the first `/dev/dri/card*` with active CRTC outputs and selects `selection`.
    pub fn new(selection: MonitorSelection) -> Result<Self, HostError> {
        let (card, outputs) = find_drm_card_and_outputs()?;
        let selected_idx = resolve_drm_output_index(outputs.len(), selection)
            .ok_or_else(|| HostError::Capture("no active DRM/KMS outputs available".into()))?;
        let chosen = &outputs[selected_idx].info;
        println!(
            "yukon-host: DRM/KMS capture active on {} ({}x{}, {} output(s) detected)",
            chosen.name,
            chosen.width,
            chosen.height,
            outputs.len()
        );
        Ok(Self {
            card,
            outputs,
            selected_idx,
            egl_reader: None,
            egl_init_attempted: false,
            rgba_buf: Vec::new(),
        })
    }

    fn read_linear_prime(
        &mut self,
        dmabuf_fd: RawFd,
        width: u32,
        height: u32,
        fourcc: u32,
        pitch: u32,
        offset: u32,
    ) -> bool {
        let map_len =
            (offset as usize).saturating_add((pitch as usize).saturating_mul(height as usize));
        if map_len == 0 {
            return false;
        }
        // SAFETY: Read-only mmap of PRIME DMA-BUF fd for linear framebuffer readback.
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                dmabuf_fd,
                0,
            )
        };
        if mapped == libc::MAP_FAILED || mapped.is_null() {
            return false;
        }
        // SAFETY: `mapped` is valid for `map_len` bytes until `munmap`.
        let slice = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), map_len) };
        let ok = slice.get(offset as usize..).is_some_and(|pixels| {
            convert_drm_linear_to_rgba(
                fourcc,
                pixels,
                width as usize,
                height as usize,
                pitch as usize,
                &mut self.rgba_buf,
            )
        });
        // SAFETY: Unmapping the valid region returned by `mmap`.
        unsafe {
            libc::munmap(mapped, map_len);
        }
        ok
    }

    fn read_linear_dumb(
        &mut self,
        handle: u32,
        width: u32,
        height: u32,
        fourcc: u32,
        pitch: u32,
        offset: u32,
    ) -> bool {
        let mut map = DrmModeMapDumb {
            handle,
            pad: 0,
            offset: 0,
        };
        if drm_ioctl(self.card.as_raw_fd(), DRM_IOCTL_MODE_MAP_DUMB, &mut map).is_err() {
            return false;
        }
        let map_len =
            (offset as usize).saturating_add((pitch as usize).saturating_mul(height as usize));
        if map_len == 0 {
            return false;
        }
        // SAFETY: Standard DRM dumb buffer mmap using kernel-provided page offset.
        let mapped = unsafe {
            libc::mmap(
                ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                self.card.as_raw_fd(),
                map.offset as libc::off_t,
            )
        };
        if mapped == libc::MAP_FAILED || mapped.is_null() {
            return false;
        }
        // SAFETY: `mapped` is valid for `map_len` bytes until `munmap`.
        let slice = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), map_len) };
        let ok = slice.get(offset as usize..).is_some_and(|pixels| {
            convert_drm_linear_to_rgba(
                fourcc,
                pixels,
                width as usize,
                height as usize,
                pitch as usize,
                &mut self.rgba_buf,
            )
        });
        // SAFETY: Unmapping the valid region returned by `mmap`.
        unsafe {
            libc::munmap(mapped, map_len);
        }
        ok
    }
}

impl ScreenCapturer for DrmKmsCapturer {
    fn dimensions(&self) -> (u32, u32) {
        self.outputs
            .get(self.selected_idx)
            .map(|o| (o.info.width, o.info.height))
            .unwrap_or((0, 0))
    }

    fn backend_name(&self) -> &'static str {
        "drm"
    }

    fn list_monitors(&self) -> Vec<MonitorInfo> {
        self.outputs.iter().map(|o| o.info.clone()).collect()
    }

    fn select_monitor(&mut self, selection: MonitorSelection) -> Result<(), HostError> {
        if let Ok(fresh) = enumerate_drm_outputs(self.card.as_raw_fd()) {
            if !fresh.is_empty() {
                self.outputs = fresh;
            }
        }
        let idx = resolve_drm_output_index(self.outputs.len(), selection)
            .ok_or_else(|| HostError::Capture("no active DRM/KMS outputs available".into()))?;
        self.selected_idx = idx;
        Ok(())
    }

    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError> {
        let fd = self.card.as_raw_fd();
        let Some(output) = self.outputs.get(self.selected_idx) else {
            return Ok(None);
        };
        let crtc_id = output.crtc_id;

        let mut crtc = DrmModeCrtc {
            crtc_id,
            ..Default::default()
        };
        drm_ioctl(fd, DRM_IOCTL_MODE_GETCRTC, &mut crtc)?;
        if crtc.fb_id == 0 {
            return Ok(None);
        }

        // Try GETFB2 first (returns FourCC + modifier), fall back to legacy GETFB.
        let mut fb2 = DrmModeFbCmd2 {
            fb_id: crtc.fb_id,
            ..Default::default()
        };
        let (width, height, fourcc, handle, pitch, offset, modifier) =
            if drm_ioctl(fd, DRM_IOCTL_MODE_GETFB2, &mut fb2).is_ok() && fb2.handles[0] != 0 {
                let mod_opt = if (fb2.flags & DRM_MODE_FB_MODIFIERS) != 0 {
                    Some(fb2.modifier[0])
                } else {
                    None
                };
                (
                    fb2.width,
                    fb2.height,
                    fb2.pixel_format,
                    fb2.handles[0],
                    fb2.pitches[0],
                    fb2.offsets[0],
                    mod_opt,
                )
            } else {
                let mut fb1 = DrmModeFbCmd {
                    fb_id: crtc.fb_id,
                    ..Default::default()
                };
                drm_ioctl(fd, DRM_IOCTL_MODE_GETFB, &mut fb1)?;
                if fb1.handle == 0 {
                    return Err(HostError::Capture(
                        "DRM GETFB returned null GEM handle (requires root or CAP_SYS_ADMIN)"
                            .into(),
                    ));
                }
                (
                    fb1.width,
                    fb1.height,
                    DRM_FORMAT_XRGB8888,
                    fb1.handle,
                    fb1.pitch,
                    0,
                    Some(DRM_FORMAT_MOD_LINEAR),
                )
            };

        let is_linear = matches!(modifier, None | Some(DRM_FORMAT_MOD_LINEAR));
        let mut prime = DrmPrimeHandle {
            handle,
            flags: libc::O_CLOEXEC as u32,
            fd: -1,
        };
        let prime_fd =
            if drm_ioctl(fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime).is_ok() && prime.fd >= 0 {
                Some(prime.fd)
            } else {
                None
            };

        let mut ok = false;
        if is_linear {
            if let Some(pfd) = prime_fd {
                ok = self.read_linear_prime(pfd, width, height, fourcc, pitch, offset);
            }
            if !ok {
                ok = self.read_linear_dumb(handle, width, height, fourcc, pitch, offset);
            }
        }

        // For GPU-tiled modifiers (or if linear mmap failed), use dlopen GBM+EGL+GLESv2 readback.
        if !ok {
            if let Some(pfd) = prime_fd {
                if !self.egl_init_attempted {
                    self.egl_init_attempted = true;
                    self.egl_reader = EglDmabufReader::try_new(fd);
                }
                if let Some(ref mut egl) = self.egl_reader {
                    ok = egl.read_dmabuf_rgba(
                        DmabufDesc {
                            fd: pfd,
                            width,
                            height,
                            fourcc,
                            pitch,
                            offset,
                            modifier,
                        },
                        &mut self.rgba_buf,
                    );
                }
            }
        }

        if let Some(pfd) = prime_fd {
            // SAFETY: Closing our owned PRIME DMA-BUF file descriptor.
            unsafe {
                libc::close(pfd);
            }
        }
        close_gem_handle(fd, handle);

        if !ok {
            return Err(HostError::Capture(format!(
                "failed to read DRM framebuffer ({width}x{height}, fourcc=0x{fourcc:08x}, modifier={modifier:?})"
            )));
        }

        Ok(Some(CapturedFrame {
            width,
            height,
            rgba: self.rgba_buf.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use crate::config::MonitorSelection;

    use super::{
        convert_drm_linear_to_rgba, format_connector_name, resolve_drm_output_index,
        DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    };

    #[test]
    fn test_drm_connector_name_formatting() {
        assert_eq!(format_connector_name(10, 1), "DP-1");
        assert_eq!(format_connector_name(10, 2), "DP-2");
        assert_eq!(format_connector_name(11, 1), "HDMI-A-1");
        assert_eq!(format_connector_name(14, 1), "eDP-1");
    }

    #[test]
    fn test_select_drm_output_index_and_clamping() {
        assert_eq!(
            resolve_drm_output_index(0, MonitorSelection::Index(0)),
            None
        );
        assert_eq!(
            resolve_drm_output_index(2, MonitorSelection::Index(0)),
            Some(0)
        );
        assert_eq!(
            resolve_drm_output_index(2, MonitorSelection::Index(1)),
            Some(1)
        );
        assert_eq!(
            resolve_drm_output_index(2, MonitorSelection::Index(5)),
            Some(1)
        );
        assert_eq!(resolve_drm_output_index(2, MonitorSelection::All), Some(0));
    }

    #[test]
    fn test_convert_drm_linear_fourcc_with_pitch() {
        // 2x2 XR24 (BGRX in memory) with 12-byte pitch (4B padding per row).
        let src = [
            10, 20, 30, 0, 40, 50, 60, 0, 0xAA, 0xAA, 0xAA, 0xAA, // row 0
            70, 80, 90, 0, 100, 110, 120, 0, 0xBB, 0xBB, 0xBB, 0xBB, // row 1
        ];
        let mut dst = Vec::new();
        assert!(convert_drm_linear_to_rgba(
            DRM_FORMAT_XRGB8888,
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

        // XB24 (RGBX in memory) preserves RGB order.
        let xb = [1, 2, 3, 0, 4, 5, 6, 0];
        assert!(convert_drm_linear_to_rgba(
            DRM_FORMAT_XBGR8888,
            &xb,
            2,
            1,
            8,
            &mut dst
        ));
        assert_eq!(dst, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
