//! Zero-copy presentation of [`ZeroCopyFrame`]s through EGL and OpenGL ES 3.
//!
//! A VA-API surface exported as a DMA-BUF is imported with
//! `EGL_EXT_image_dma_buf_import` (`eglCreateImageKHR`) and attached to GL
//! textures with `glEGLImageTargetTexture2DOES`: no pixel ever travels
//! through the CPU. Two import paths exist, chosen per format at run time:
//!
//! * [`DmaBufImportPath::TwoPlaneTexture2D`]: luma and chroma become separate
//!   `GL_TEXTURE_2D` images (`R8` + `GR88` for NV12, `R16` + `GR1616` for
//!   P010 when `GL_EXT_texture_norm16` is present) and the shader does the
//!   exact Y'CbCr -> R'G'B' conversion, matching `shader.wgsl`.
//! * [`DmaBufImportPath::ExternalOes`]: one `NV12` / `P010` image sampled
//!   through `samplerExternalOES`; the driver converts with the colour-space
//!   and narrow-range hints, the shader keeps the HDR tone mapping.
//!
//! Both paths crop VA-API's padded surfaces (e.g. 1920x1088 holding a
//! 1920x1080 picture) to the display size and clamp sampling to the last
//! visible texel centre, so padding rows never bleed into the picture, then
//! letterbox per [`FitMode`]. PQ and HLG pictures are tone-mapped to SDR
//! BT.709 with the BT.2390 EETF, exactly like the wgpu presenter.
//!
//! Frames decoded to system memory ([`VideoFrame`]: NV12, P010, RGBA8) take
//! the same shader through plain texture uploads
//! ([`EglDmaBufRenderer::render_cpu_to_current_fb`]), so one renderer can
//! present whatever the engine hands over
//! ([`EglDmaBufRenderer::render_engine_frame_to_current_fb`]), e.g. inside a
//! Wayland EGL subsurface when VA-API is missing or falls back to software.
//!
//! [`EglDmaBufRenderer::new_headless`] owns a surfaceless EGL display and a
//! GLES 3 context (tests, benchmarks, screenshots);
//! [`EglDmaBufRenderer::new_in_current_gl_context`] attaches to a context
//! somebody else made current, such as a GTK `GLArea`.
//!
//! `libEGL.so.1` (and `libGLESv2.so.2` as a fallback symbol source) are
//! opened at run time, so nothing links against GL at build time.
//!
//! On Android the zero-copy pictures are MediaCodec's `AHardwareBuffer`s
//! (`EGL_NATIVE_BUFFER_ANDROID` images on one external texture):
//! [`DmaBufImportPath::HardwareBufferYuv`] samples their raw Y'CbCr through
//! `GL_EXT_YUV_target`, so the shader converts, tone-maps and scales them
//! exactly as CPU frames; without that extension
//! [`DmaBufImportPath::HardwareBufferExternal`] takes the driver's
//! conversion (never for Dolby Vision). Each draw hands the buffer an
//! `EGL_ANDROID_native_fence_sync` release fence (else waits in
//! `glFinish`), since Android has no implicit sync.
//!
//! Zero-copy import is optional: on drivers without
//! `EGL_EXT_image_dma_buf_import` (or the Android extensions above) the
//! renderer still draws CPU frames. On macOS,
//! [`EglDmaBufRenderer::new_in_current_cgl_context`] attaches to the
//! current CGL (desktop OpenGL) context instead of an EGL one.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
#[cfg(target_os = "linux")]
use std::ffi::c_int;
use std::ffi::{c_char, c_void, CStr};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use libloading::Library;

use super::{
    color_range_mode, color_space_mode, dither_lsb, dynamic_source_peak, effective_transfer,
    picture_scissor, rotation_mode, source_peak_nits, tone_mapping_metadata, transfer_mode,
    unmeasured_peak_nits, uv_transform_view, FrameLuminance, PeakTracker, UploadIdentity,
    LUMA_GRID,
};
pub use super::{DmaBufImportPath, DrawInfo, DrawPath};
pub use super::{HdrToneMapMode, OutputGamut, VideoRenderSettings};
use crate::engine::EngineFrame;
use crate::hwdec::{
    DRM_FORMAT_GR1616, DRM_FORMAT_GR88, DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_R16,
    DRM_FORMAT_R8,
};
use crate::render::deinterlace::FieldOrder;
use crate::{
    ChromaLocation, ColorRange, ColorSpace, DmaBufPlane, FitMode, HdrMetadata, PixelFormat,
    PlayerError, Result, TransferFunction, VideoFrame, ZeroCopyFrame,
};

// ---------------------------------------------------------------------------
// EGL / GLES types and constants (from EGL/egl.h, EGL/eglext.h,
// GLES2/gl2.h, GLES2/gl2ext.h, GLES3/gl3.h)
// ---------------------------------------------------------------------------

type EglDisplay = *mut c_void;
type EglContext = *mut c_void;
type EglConfig = *mut c_void;
type EglSurface = *mut c_void;
type EglImage = *mut c_void;
type EglDevice = *mut c_void;
type EglClientBuffer = *mut c_void;
#[cfg(target_os = "android")]
type EglSync = *mut c_void;
type EglInt = i32;
type EglEnum = u32;
type EglBoolean = u32;
type EglAttrib = isize;

type GLenum = u32;
type GLuint = u32;
type GLint = i32;
type GLsizei = i32;
type GLfloat = f32;
type GLboolean = u8;
type GLbitfield = u32;
type GLchar = c_char;
type GLubyte = u8;
type GLsizeiptr = isize;
type GLintptr = isize;
type GLuint64 = u64;
/// Opaque `GLsync` fence handle.
type GLsync = *mut c_void;

const EGL_FALSE: EglBoolean = 0;
const EGL_SUCCESS: EglInt = 0x3000;
const EGL_NONE: EglInt = 0x3038;
const EGL_VENDOR: EglInt = 0x3053;
const EGL_VERSION: EglInt = 0x3054;
const EGL_EXTENSIONS: EglInt = 0x3055;
const EGL_DRAW: EglInt = 0x3059;
const EGL_READ: EglInt = 0x305A;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;
const EGL_OPENGL_ES_API: EglEnum = 0x30A0;
const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;
const EGL_CONTEXT_MAJOR_VERSION: EglInt = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: EglInt = 0x30FB;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_LINUX_DMA_BUF_EXT: EglEnum = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: EglInt = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: EglInt = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: EglInt = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: EglInt = 0x3274;
const EGL_DMA_BUF_PLANE1_FD_EXT: EglInt = 0x3275;
const EGL_DMA_BUF_PLANE1_OFFSET_EXT: EglInt = 0x3276;
const EGL_DMA_BUF_PLANE1_PITCH_EXT: EglInt = 0x3277;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: EglInt = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: EglInt = 0x3444;
const EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT: EglInt = 0x3445;
const EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT: EglInt = 0x3446;
const EGL_YUV_COLOR_SPACE_HINT_EXT: EglInt = 0x327B;
const EGL_SAMPLE_RANGE_HINT_EXT: EglInt = 0x327C;
const EGL_ITU_REC601_EXT: EglInt = 0x327F;
const EGL_ITU_REC709_EXT: EglInt = 0x3280;
const EGL_ITU_REC2020_EXT: EglInt = 0x3281;
const EGL_YUV_FULL_RANGE_EXT: EglInt = 0x3282;
const EGL_YUV_NARROW_RANGE_EXT: EglInt = 0x3283;
const EGL_YUV_CHROMA_HORIZONTAL_SITING_HINT_EXT: EglInt = 0x327D;
const EGL_YUV_CHROMA_VERTICAL_SITING_HINT_EXT: EglInt = 0x327E;
const EGL_YUV_CHROMA_SITING_0_EXT: EglInt = 0x3284;
const EGL_YUV_CHROMA_SITING_0_5_EXT: EglInt = 0x3285;
const EGL_PLATFORM_SURFACELESS_MESA: EglEnum = 0x31DD;
#[cfg(target_os = "linux")]
const EGL_PLATFORM_GBM_KHR: EglEnum = 0x31D7;
const EGL_DEVICE_EXT: EglInt = 0x322C;
const EGL_DRM_RENDER_NODE_FILE_EXT: EglInt = 0x3377;
const EGL_NO_CONTEXT: EglContext = std::ptr::null_mut();
const EGL_NO_DISPLAY: EglDisplay = std::ptr::null_mut();
const EGL_NO_SURFACE: EglSurface = std::ptr::null_mut();
const EGL_NO_CONFIG_KHR: EglConfig = std::ptr::null_mut();
/// `EGL_ANDROID_image_native_buffer`: an `AHardwareBuffer` image target.
#[cfg(target_os = "android")]
const EGL_NATIVE_BUFFER_ANDROID: EglEnum = 0x3140;
#[cfg(target_os = "android")]
const EGL_IMAGE_PRESERVED_KHR: EglInt = 0x30D2;
#[cfg(target_os = "android")]
const EGL_TRUE: EglInt = 1;
/// `EGL_ANDROID_native_fence_sync`.
#[cfg(target_os = "android")]
const EGL_SYNC_NATIVE_FENCE_ANDROID: EglEnum = 0x3144;
#[cfg(target_os = "android")]
const EGL_SYNC_NATIVE_FENCE_FD_ANDROID: EglInt = 0x3145;
#[cfg(target_os = "android")]
const EGL_NO_NATIVE_FENCE_FD_ANDROID: EglInt = -1;
#[cfg(target_os = "android")]
const EGL_NO_SYNC_KHR: EglSync = std::ptr::null_mut();

/// `DRM_FORMAT_MOD_INVALID` (drm_fourcc.h): "no explicit modifier".
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// `DRM_FORMAT_MOD_LINEAR`.
const DRM_FORMAT_MOD_LINEAR: u64 = 0;

const GL_NO_ERROR: GLenum = 0;
const GL_FALSE: GLint = 0;
const GL_TRIANGLES: GLenum = 0x0004;
const GL_COLOR_BUFFER_BIT: GLbitfield = 0x0000_4000;
const GL_CULL_FACE: GLenum = 0x0B44;
const GL_DEPTH_TEST: GLenum = 0x0B71;
const GL_STENCIL_TEST: GLenum = 0x0B90;
const GL_BLEND: GLenum = 0x0BE2;
const GL_SCISSOR_TEST: GLenum = 0x0C11;
const GL_VIEWPORT: GLenum = 0x0BA2;
const GL_PACK_ALIGNMENT: GLenum = 0x0D05;
const GL_TEXTURE_2D: GLenum = 0x0DE1;
const GL_TEXTURE_BINDING_2D: GLenum = 0x8069;
const GL_TEXTURE_EXTERNAL_OES: GLenum = 0x8D65;
const GL_TEXTURE_BINDING_EXTERNAL_OES: GLenum = 0x8D67;
const GL_UNSIGNED_BYTE: GLenum = 0x1401;
const GL_RGBA: GLenum = 0x1908;
const GL_RGBA8: GLint = 0x8058;
const GL_VENDOR: GLenum = 0x1F00;
const GL_RENDERER: GLenum = 0x1F01;
const GL_VERSION: GLenum = 0x1F02;
const GL_EXTENSIONS: GLenum = 0x1F03;
const GL_NUM_EXTENSIONS: GLenum = 0x821D;
const GL_MAJOR_VERSION: GLenum = 0x821B;
const GL_MINOR_VERSION: GLenum = 0x821C;
const GL_NEAREST: GLint = 0x2600;
const GL_LINEAR: GLint = 0x2601;
const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
const GL_CLAMP_TO_EDGE: GLint = 0x812F;
const GL_ACTIVE_TEXTURE: GLenum = 0x84E0;
const GL_TEXTURE0: GLenum = 0x84C0;
const GL_TEXTURE1: GLenum = 0x84C1;
const GL_TEXTURE2: GLenum = 0x84C2;
const GL_PIXEL_PACK_BUFFER: GLenum = 0x88EB;
const GL_PIXEL_PACK_BUFFER_BINDING: GLenum = 0x88ED;
const GL_FRAGMENT_SHADER: GLenum = 0x8B30;
const GL_VERTEX_SHADER: GLenum = 0x8B31;
const GL_COMPILE_STATUS: GLenum = 0x8B81;
const GL_LINK_STATUS: GLenum = 0x8B82;
const GL_INFO_LOG_LENGTH: GLenum = 0x8B84;
const GL_CURRENT_PROGRAM: GLenum = 0x8B8D;
const GL_VERTEX_ARRAY_BINDING: GLenum = 0x85B5;
const GL_FRAMEBUFFER: GLenum = 0x8D40;
const GL_READ_FRAMEBUFFER: GLenum = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: GLenum = 0x8CA9;
const GL_DRAW_FRAMEBUFFER_BINDING: GLenum = 0x8CA6;
const GL_READ_FRAMEBUFFER_BINDING: GLenum = 0x8CAA;
const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
const GL_UNSIGNED_SHORT: GLenum = 0x1403;
const GL_RED: GLenum = 0x1903;
const GL_RG: GLenum = 0x8227;
const GL_R8: GLint = 0x8229;
const GL_RG8: GLint = 0x822B;
/// `GL_R16_EXT` (GL_EXT_texture_norm16) / desktop `GL_R16`.
const GL_R16: GLint = 0x822A;
/// `GL_RG16_EXT` (GL_EXT_texture_norm16) / desktop `GL_RG16`.
const GL_RG16: GLint = 0x822C;
const GL_UNPACK_ROW_LENGTH: GLenum = 0x0CF2;
const GL_UNPACK_SKIP_ROWS: GLenum = 0x0CF3;
const GL_UNPACK_SKIP_PIXELS: GLenum = 0x0CF4;
const GL_UNPACK_ALIGNMENT: GLenum = 0x0CF5;
const GL_PIXEL_UNPACK_BUFFER: GLenum = 0x88EC;
const GL_PIXEL_UNPACK_BUFFER_BINDING: GLenum = 0x88EF;
const GL_SCISSOR_BOX: GLenum = 0x0C10;
const GL_COLOR_CLEAR_VALUE: GLenum = 0x0C22;
const GL_COLOR_WRITEMASK: GLenum = 0x0C23;
const GL_TRUE: GLboolean = 1;
const GL_STREAM_READ: GLenum = 0x88E1;
const GL_STREAM_DRAW: GLenum = 0x88E0;
const GL_DYNAMIC_DRAW: GLenum = 0x88E8;
const GL_UNIFORM_BUFFER: GLenum = 0x8A11;
const GL_UNIFORM_BUFFER_BINDING: GLenum = 0x8A28;
const GL_INVALID_INDEX: GLuint = 0xFFFF_FFFF;
const GL_MAP_READ_BIT: GLbitfield = 0x0001;
const GL_MAP_WRITE_BIT: GLbitfield = 0x0002;
const GL_MAP_INVALIDATE_RANGE_BIT: GLbitfield = 0x0004;
const GL_MAP_UNSYNCHRONIZED_BIT: GLbitfield = 0x0020;
const GL_SYNC_GPU_COMMANDS_COMPLETE: GLenum = 0x9117;
const GL_ALREADY_SIGNALED: GLenum = 0x911A;
const GL_CONDITION_SATISFIED: GLenum = 0x911C;
const GL_COMPLETION_STATUS_KHR: GLenum = 0x91B1;
const GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE: GLenum = 0x8212;
const GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE: GLenum = 0x8211;
const GL_FLOAT: GLenum = 0x1406;
const GL_BACK: GLenum = 0x0405;
const GL_BACK_LEFT: GLenum = 0x0402;
// GL_EXT_disjoint_timer_query / GL_ARB_timer_query.
const GL_TIME_ELAPSED_EXT: GLenum = 0x88BF;
const GL_QUERY_RESULT_EXT: GLenum = 0x8866;
const GL_QUERY_RESULT_AVAILABLE_EXT: GLenum = 0x8867;
const GL_GPU_DISJOINT_EXT: GLenum = 0x8FBB;

/// Capabilities that would change how the fullscreen triangle lands; they
/// are switched off for the draw and restored afterwards.
const DRAW_CAPS: [GLenum; 5] = [
    GL_BLEND,
    GL_DEPTH_TEST,
    GL_SCISSOR_TEST,
    GL_STENCIL_TEST,
    GL_CULL_FACE,
];

fn render_err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Render(msg.into())
}

fn egl_error_name(code: EglInt) -> &'static str {
    match code {
        0x3000 => "EGL_SUCCESS",
        0x3001 => "EGL_NOT_INITIALIZED",
        0x3002 => "EGL_BAD_ACCESS",
        0x3003 => "EGL_BAD_ALLOC",
        0x3004 => "EGL_BAD_ATTRIBUTE",
        0x3005 => "EGL_BAD_CONFIG",
        0x3006 => "EGL_BAD_CONTEXT",
        0x3007 => "EGL_BAD_CURRENT_SURFACE",
        0x3008 => "EGL_BAD_DISPLAY",
        0x3009 => "EGL_BAD_MATCH",
        0x300A => "EGL_BAD_NATIVE_PIXMAP",
        0x300B => "EGL_BAD_NATIVE_WINDOW",
        0x300C => "EGL_BAD_PARAMETER",
        0x300D => "EGL_BAD_SURFACE",
        0x300E => "EGL_CONTEXT_LOST",
        _ => "unknown EGL error",
    }
}

fn gl_error_name(code: GLenum) -> &'static str {
    match code {
        0x0500 => "GL_INVALID_ENUM",
        0x0501 => "GL_INVALID_VALUE",
        0x0502 => "GL_INVALID_OPERATION",
        0x0505 => "GL_OUT_OF_MEMORY",
        0x0506 => "GL_INVALID_FRAMEBUFFER_OPERATION",
        _ => "unknown GL error",
    }
}

// ---------------------------------------------------------------------------
// Run-time loading
// ---------------------------------------------------------------------------

type FnPtr = *mut c_void;

/// Reinterprets a non-null symbol address as the function pointer type `F`.
///
/// # Safety
/// `F` must be an `extern "C"` function pointer whose signature matches the
/// symbol.
unsafe fn fn_from_ptr<F: Copy>(p: FnPtr) -> Option<F> {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<FnPtr>());
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy::<FnPtr, F>(&p))
    }
}

/// `dlsym` of `name` in `lib`, as `F`.
unsafe fn lib_fn<F: Copy>(lib: &Library, name: &str) -> Option<F> {
    let symbol = lib.get::<FnPtr>(name.as_bytes()).ok()?;
    fn_from_ptr(*symbol)
}

type PfnGetProcAddress = unsafe extern "C" fn(*const c_char) -> FnPtr;
type PfnGetPlatformDisplay =
    unsafe extern "C" fn(EglEnum, *mut c_void, *const EglAttrib) -> EglDisplay;
type PfnGetPlatformDisplayExt =
    unsafe extern "C" fn(EglEnum, *mut c_void, *const EglInt) -> EglDisplay;
type PfnQueryDevicesExt = unsafe extern "C" fn(EglInt, *mut EglDevice, *mut EglInt) -> EglBoolean;
type PfnQueryDeviceStringExt = unsafe extern "C" fn(EglDevice, EglInt) -> *const c_char;
type PfnQueryDisplayAttribExt = unsafe extern "C" fn(EglDisplay, EglInt, *mut isize) -> EglBoolean;
type PfnChooseConfig = unsafe extern "C" fn(
    EglDisplay,
    *const EglInt,
    *mut EglConfig,
    EglInt,
    *mut EglInt,
) -> EglBoolean;
type PfnCreateContext =
    unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const EglInt) -> EglContext;
type PfnMakeCurrent =
    unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean;
type PfnCreateImageKhr = unsafe extern "C" fn(
    EglDisplay,
    EglContext,
    EglEnum,
    EglClientBuffer,
    *const EglInt,
) -> EglImage;
type PfnDestroyImageKhr = unsafe extern "C" fn(EglDisplay, EglImage) -> EglBoolean;
/// `eglGetNativeClientBufferANDROID(const AHardwareBuffer *)`.
#[cfg(target_os = "android")]
type PfnGetNativeClientBufferAndroid = unsafe extern "C" fn(*const c_void) -> EglClientBuffer;
#[cfg(target_os = "android")]
type PfnCreateSyncKhr = unsafe extern "C" fn(EglDisplay, EglEnum, *const EglInt) -> EglSync;
#[cfg(target_os = "android")]
type PfnDestroySyncKhr = unsafe extern "C" fn(EglDisplay, EglSync) -> EglBoolean;
#[cfg(target_os = "android")]
type PfnDupNativeFenceFdAndroid = unsafe extern "C" fn(EglDisplay, EglSync) -> EglInt;
type PfnImageTargetTexture2dOes = unsafe extern "C" fn(GLenum, *mut c_void);
type PfnGetStringi = unsafe extern "C" fn(GLenum, GLuint) -> *const GLubyte;
type PfnTexStorage2d = unsafe extern "C" fn(GLenum, GLsizei, GLenum, GLsizei, GLsizei);
type PfnMaxShaderCompilerThreads = unsafe extern "C" fn(GLuint);
type PfnGetFramebufferAttachmentParameteriv =
    unsafe extern "C" fn(GLenum, GLenum, GLenum, *mut GLint);

/// The EGL entry points this module uses.
struct EglApi {
    _lib: Library,
    get_proc_address: PfnGetProcAddress,
    get_error: unsafe extern "C" fn() -> EglInt,
    query_string: unsafe extern "C" fn(EglDisplay, EglInt) -> *const c_char,
    get_display: unsafe extern "C" fn(*mut c_void) -> EglDisplay,
    get_platform_display: Option<PfnGetPlatformDisplay>,
    get_platform_display_ext: Option<PfnGetPlatformDisplayExt>,
    query_devices_ext: Option<PfnQueryDevicesExt>,
    query_device_string_ext: Option<PfnQueryDeviceStringExt>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    query_display_attrib_ext: Option<PfnQueryDisplayAttribExt>,
    initialize: unsafe extern "C" fn(EglDisplay, *mut EglInt, *mut EglInt) -> EglBoolean,
    terminate: unsafe extern "C" fn(EglDisplay) -> EglBoolean,
    bind_api: unsafe extern "C" fn(EglEnum) -> EglBoolean,
    query_api: unsafe extern "C" fn() -> EglEnum,
    choose_config: PfnChooseConfig,
    create_context: PfnCreateContext,
    destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    make_current: PfnMakeCurrent,
    get_current_context: unsafe extern "C" fn() -> EglContext,
    get_current_display: unsafe extern "C" fn() -> EglDisplay,
    get_current_surface: unsafe extern "C" fn(EglInt) -> EglSurface,
    create_image_khr: Option<PfnCreateImageKhr>,
    destroy_image_khr: Option<PfnDestroyImageKhr>,
    /// `EGL_ANDROID_get_native_client_buffer`.
    #[cfg(target_os = "android")]
    get_native_client_buffer: Option<PfnGetNativeClientBufferAndroid>,
    /// `EGL_KHR_fence_sync` + `EGL_ANDROID_native_fence_sync`.
    #[cfg(target_os = "android")]
    create_sync_khr: Option<PfnCreateSyncKhr>,
    #[cfg(target_os = "android")]
    destroy_sync_khr: Option<PfnDestroySyncKhr>,
    #[cfg(target_os = "android")]
    dup_native_fence_fd: Option<PfnDupNativeFenceFdAndroid>,
}

impl EglApi {
    fn load() -> std::result::Result<Self, String> {
        // SAFETY: libEGL is a plain C library with no unsound initialisers.
        let lib = unsafe { Library::new("libEGL.so.1").or_else(|_| Library::new("libEGL.so")) }
            .map_err(|e| format!("cannot load libEGL.so.1: {e}"))?;
        unsafe {
            let get_proc_address: PfnGetProcAddress = lib_fn(&lib, "eglGetProcAddress")
                .ok_or_else(|| "libEGL has no eglGetProcAddress".to_string())?;
            // Extension entry points: eglGetProcAddress only.
            let ext = |name: &str| -> FnPtr {
                let cname = format!("{name}\0");
                get_proc_address(cname.as_ptr().cast())
            };
            macro_rules! core {
                ($name:literal) => {
                    lib_fn(&lib, $name)
                        .or_else(|| fn_from_ptr(ext($name)))
                        .ok_or_else(|| format!("libEGL has no {}", $name))?
                };
            }
            Ok(Self {
                get_error: core!("eglGetError"),
                query_string: core!("eglQueryString"),
                get_display: core!("eglGetDisplay"),
                get_platform_display: lib_fn(&lib, "eglGetPlatformDisplay")
                    .or_else(|| fn_from_ptr(ext("eglGetPlatformDisplay"))),
                get_platform_display_ext: fn_from_ptr(ext("eglGetPlatformDisplayEXT")),
                query_devices_ext: fn_from_ptr(ext("eglQueryDevicesEXT")),
                query_device_string_ext: fn_from_ptr(ext("eglQueryDeviceStringEXT")),
                query_display_attrib_ext: fn_from_ptr(ext("eglQueryDisplayAttribEXT")),
                initialize: core!("eglInitialize"),
                terminate: core!("eglTerminate"),
                bind_api: core!("eglBindAPI"),
                query_api: core!("eglQueryAPI"),
                choose_config: core!("eglChooseConfig"),
                create_context: core!("eglCreateContext"),
                destroy_context: core!("eglDestroyContext"),
                make_current: core!("eglMakeCurrent"),
                get_current_context: core!("eglGetCurrentContext"),
                get_current_display: core!("eglGetCurrentDisplay"),
                get_current_surface: core!("eglGetCurrentSurface"),
                create_image_khr: fn_from_ptr(ext("eglCreateImageKHR")),
                destroy_image_khr: fn_from_ptr(ext("eglDestroyImageKHR")),
                #[cfg(target_os = "android")]
                get_native_client_buffer: fn_from_ptr(ext("eglGetNativeClientBufferANDROID")),
                #[cfg(target_os = "android")]
                create_sync_khr: fn_from_ptr(ext("eglCreateSyncKHR")),
                #[cfg(target_os = "android")]
                destroy_sync_khr: fn_from_ptr(ext("eglDestroySyncKHR")),
                #[cfg(target_os = "android")]
                dup_native_fence_fd: fn_from_ptr(ext("eglDupNativeFenceFDANDROID")),
                get_proc_address,
                _lib: lib,
            })
        }
    }

    /// The DRM render node of the graphics card behind `display`, where EGL says so.
    #[cfg(target_os = "linux")]
    fn card_of(&self, display: EglDisplay) -> Option<String> {
        let (attrib, string) = (
            self.query_display_attrib_ext?,
            self.query_device_string_ext?,
        );
        let mut device: isize = 0;
        // SAFETY: an initialised display and a valid out pointer; the string is EGL's own.
        let node = unsafe {
            if attrib(display, EGL_DEVICE_EXT, &mut device) == EGL_FALSE || device == 0 {
                (self.get_error)();
                return None;
            }
            cstr_lossy(string(device as EglDevice, EGL_DRM_RENDER_NODE_FILE_EXT))
        };
        // A software rasteriser has none, and leaves an error behind.
        unsafe { (self.get_error)() };
        (!node.is_empty()).then_some(node)
    }

    fn error(&self, what: &str) -> PlayerError {
        let code = unsafe { (self.get_error)() };
        render_err(format!(
            "{what} failed: {} ({code:#x})",
            egl_error_name(code)
        ))
    }

    /// `eglQueryString`, empty when unavailable.
    fn string(&self, display: EglDisplay, name: EglInt) -> String {
        let s = unsafe { cstr_lossy((self.query_string)(display, name)) };
        if s.is_empty() {
            // Querying client extensions without support raises an error.
            unsafe { (self.get_error)() };
        }
        s
    }
}

fn egl_api() -> Result<&'static EglApi> {
    static EGL: OnceLock<std::result::Result<EglApi, String>> = OnceLock::new();
    EGL.get_or_init(EglApi::load)
        .as_ref()
        .map_err(|e| render_err(e.clone()))
}

/// Resolves a GL entry point by name: `eglGetProcAddress` with EGL,
/// `dlsym` in `OpenGL.framework` with CGL. Null when unknown.
type ProcLookup = Box<dyn Fn(&CStr) -> *const c_void + Send + Sync>;

/// GLES libraries that back up `eglGetProcAddress`, best first.
#[cfg(target_os = "android")]
const GLES_LIBRARIES: &[&str] = &["libGLESv3.so", "libGLESv2.so", "libGLESv2.so.2"];
#[cfg(not(target_os = "android"))]
const GLES_LIBRARIES: &[&str] = &["libGLESv2.so.2", "libGLESv2.so", "libGLESv3.so"];

macro_rules! gl_api {
    ($( $field:ident = $name:literal : fn($($arg:ty),*) $(-> $ret:ty)?; )*) => {
        /// The OpenGL ES 3 (or desktop GL 3.3) entry points this module uses.
        struct GlApi {
            _lib: Option<Library>,
            lookup: ProcLookup,
            get_stringi: Option<PfnGetStringi>,
            egl_image_target_texture_2d_oes: Option<PfnImageTargetTexture2dOes>,
            /// `glTexStorage2D` (GLES 3.0, GL 4.2, `GL_ARB_texture_storage`);
            /// used only where [`GlFlavor::tex_storage`] says it works.
            tex_storage_2d: Option<PfnTexStorage2d>,
            /// `glMaxShaderCompilerThreadsKHR` / `...ARB`
            /// (`GL_KHR_parallel_shader_compile`).
            max_shader_compiler_threads: Option<PfnMaxShaderCompilerThreads>,
            get_framebuffer_attachment_parameteriv: Option<PfnGetFramebufferAttachmentParameteriv>,
            $( $field: unsafe extern "C" fn($($arg),*) $(-> $ret)?, )*
        }

        impl GlApi {
            /// Every entry point through `lookup`, else `dlsym` in the
            /// first of `fallback_libs` that loads.
            fn load(
                lookup: ProcLookup,
                fallback_libs: &[&str],
            ) -> std::result::Result<Self, String> {
                // SAFETY: libGLESv2 / libGLESv3 are plain C libraries.
                let lib = fallback_libs
                    .iter()
                    .find_map(|name| unsafe { Library::new(*name) }.ok());
                Ok(Self {
                    get_stringi: unsafe { gl_fn(&lookup, lib.as_ref(), "glGetStringi") },
                    egl_image_target_texture_2d_oes: unsafe {
                        gl_fn(&lookup, lib.as_ref(), "glEGLImageTargetTexture2DOES")
                    },
                    tex_storage_2d: unsafe { gl_fn(&lookup, lib.as_ref(), "glTexStorage2D") },
                    max_shader_compiler_threads: unsafe {
                        gl_fn(&lookup, lib.as_ref(), "glMaxShaderCompilerThreadsKHR")
                            .or_else(|| gl_fn(&lookup, lib.as_ref(), "glMaxShaderCompilerThreadsARB"))
                    },
                    get_framebuffer_attachment_parameteriv: unsafe {
                        gl_fn(&lookup, lib.as_ref(), "glGetFramebufferAttachmentParameteriv")
                    },
                    $( $field: unsafe { gl_fn(&lookup, lib.as_ref(), $name) }
                        .ok_or_else(|| format!("no GL entry point {}", $name))?, )*
                    _lib: lib,
                    lookup,
                })
            }
        }
    };
}

/// A GL entry point: `lookup` (`eglGetProcAddress`, where libglvnd
/// dispatches it to the current context's vendor), else `dlsym` in `lib`.
unsafe fn gl_fn<F: Copy>(lookup: &ProcLookup, lib: Option<&Library>, name: &str) -> Option<F> {
    let cname = format!("{name}\0");
    let cname = CStr::from_bytes_with_nul(cname.as_bytes()).ok()?;
    fn_from_ptr(lookup(cname) as FnPtr).or_else(|| lib.and_then(|lib| lib_fn(lib, name)))
}

gl_api! {
    get_string = "glGetString": fn(GLenum) -> *const GLubyte;
    get_integerv = "glGetIntegerv": fn(GLenum, *mut GLint);
    get_error = "glGetError": fn() -> GLenum;
    is_enabled = "glIsEnabled": fn(GLenum) -> GLboolean;
    enable = "glEnable": fn(GLenum);
    disable = "glDisable": fn(GLenum);
    create_shader = "glCreateShader": fn(GLenum) -> GLuint;
    shader_source = "glShaderSource": fn(GLuint, GLsizei, *const *const GLchar, *const GLint);
    compile_shader = "glCompileShader": fn(GLuint);
    get_shaderiv = "glGetShaderiv": fn(GLuint, GLenum, *mut GLint);
    get_shader_info_log = "glGetShaderInfoLog": fn(GLuint, GLsizei, *mut GLsizei, *mut GLchar);
    delete_shader = "glDeleteShader": fn(GLuint);
    create_program = "glCreateProgram": fn() -> GLuint;
    attach_shader = "glAttachShader": fn(GLuint, GLuint);
    link_program = "glLinkProgram": fn(GLuint);
    get_programiv = "glGetProgramiv": fn(GLuint, GLenum, *mut GLint);
    get_program_info_log = "glGetProgramInfoLog": fn(GLuint, GLsizei, *mut GLsizei, *mut GLchar);
    delete_program = "glDeleteProgram": fn(GLuint);
    use_program = "glUseProgram": fn(GLuint);
    get_uniform_location = "glGetUniformLocation": fn(GLuint, *const GLchar) -> GLint;
    uniform1i = "glUniform1i": fn(GLint, GLint);
    uniform1f = "glUniform1f": fn(GLint, GLfloat);
    uniform2f = "glUniform2f": fn(GLint, GLfloat, GLfloat);
    uniform3f = "glUniform3f": fn(GLint, GLfloat, GLfloat, GLfloat);
    uniform4f = "glUniform4f": fn(GLint, GLfloat, GLfloat, GLfloat, GLfloat);
    gen_vertex_arrays = "glGenVertexArrays": fn(GLsizei, *mut GLuint);
    bind_vertex_array = "glBindVertexArray": fn(GLuint);
    delete_vertex_arrays = "glDeleteVertexArrays": fn(GLsizei, *const GLuint);
    gen_textures = "glGenTextures": fn(GLsizei, *mut GLuint);
    bind_texture = "glBindTexture": fn(GLenum, GLuint);
    delete_textures = "glDeleteTextures": fn(GLsizei, *const GLuint);
    tex_parameteri = "glTexParameteri": fn(GLenum, GLenum, GLint);
    tex_image_2d = "glTexImage2D": fn(GLenum, GLint, GLint, GLsizei, GLsizei, GLint, GLenum, GLenum, *const c_void);
    tex_sub_image_2d = "glTexSubImage2D": fn(GLenum, GLint, GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *const c_void);
    get_floatv = "glGetFloatv": fn(GLenum, *mut GLfloat);
    get_booleanv = "glGetBooleanv": fn(GLenum, *mut GLboolean);
    color_mask = "glColorMask": fn(GLboolean, GLboolean, GLboolean, GLboolean);
    scissor = "glScissor": fn(GLint, GLint, GLsizei, GLsizei);
    bind_buffer = "glBindBuffer": fn(GLenum, GLuint);
    active_texture = "glActiveTexture": fn(GLenum);
    gen_framebuffers = "glGenFramebuffers": fn(GLsizei, *mut GLuint);
    bind_framebuffer = "glBindFramebuffer": fn(GLenum, GLuint);
    framebuffer_texture_2d = "glFramebufferTexture2D": fn(GLenum, GLenum, GLenum, GLuint, GLint);
    check_framebuffer_status = "glCheckFramebufferStatus": fn(GLenum) -> GLenum;
    delete_framebuffers = "glDeleteFramebuffers": fn(GLsizei, *const GLuint);
    viewport = "glViewport": fn(GLint, GLint, GLsizei, GLsizei);
    clear_color = "glClearColor": fn(GLfloat, GLfloat, GLfloat, GLfloat);
    clear = "glClear": fn(GLbitfield);
    draw_arrays = "glDrawArrays": fn(GLenum, GLint, GLsizei);
    flush = "glFlush": fn();
    read_pixels = "glReadPixels": fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void);
    pixel_storei = "glPixelStorei": fn(GLenum, GLint);
    get_uniform_block_index = "glGetUniformBlockIndex": fn(GLuint, *const GLchar) -> GLuint;
    uniform_block_binding = "glUniformBlockBinding": fn(GLuint, GLuint, GLuint);
    bind_buffer_base = "glBindBufferBase": fn(GLenum, GLuint, GLuint);
    buffer_sub_data = "glBufferSubData": fn(GLenum, GLintptr, GLsizeiptr, *const c_void);
    gen_buffers = "glGenBuffers": fn(GLsizei, *mut GLuint);
    delete_buffers = "glDeleteBuffers": fn(GLsizei, *const GLuint);
    buffer_data = "glBufferData": fn(GLenum, GLsizeiptr, *const c_void, GLenum);
    map_buffer_range = "glMapBufferRange": fn(GLenum, GLintptr, GLsizeiptr, GLbitfield) -> *mut c_void;
    unmap_buffer = "glUnmapBuffer": fn(GLenum) -> GLboolean;
    fence_sync = "glFenceSync": fn(GLenum, GLbitfield) -> GLsync;
    client_wait_sync = "glClientWaitSync": fn(GLsync, GLbitfield, GLuint64) -> GLenum;
    delete_sync = "glDeleteSync": fn(GLsync);
}

fn gl_api() -> Result<&'static GlApi> {
    static GL: OnceLock<std::result::Result<GlApi, String>> = OnceLock::new();
    let egl = egl_api()?;
    GL.get_or_init(|| {
        let lookup: ProcLookup = Box::new(move |name: &CStr| {
            // SAFETY: a NUL-terminated name; eglGetProcAddress has no
            // other preconditions.
            unsafe { (egl.get_proc_address)(name.as_ptr()) as *const c_void }
        });
        GlApi::load(lookup, GLES_LIBRARIES)
    })
    .as_ref()
    .map_err(|e| render_err(e.clone()))
}

impl GlApi {
    /// An entry point through the context's own lookup only
    /// (`eglGetProcAddress` / CGL `dlsym`), as `F`.
    ///
    /// # Safety
    /// `F` must be the `extern "C"` type of the named entry point.
    unsafe fn lookup_fn<F: Copy>(&self, name: &str) -> Option<F> {
        let cname = format!("{name}\0");
        let cname = CStr::from_bytes_with_nul(cname.as_bytes()).ok()?;
        fn_from_ptr((self.lookup)(cname) as FnPtr)
    }

    fn integer(&self, pname: GLenum) -> GLint {
        let mut v = 0;
        unsafe { (self.get_integerv)(pname, &mut v) };
        v
    }

    fn string(&self, name: GLenum) -> String {
        unsafe { cstr_lossy((self.get_string)(name).cast()) }
    }

    /// Clears the error flags left behind by earlier GL calls.
    fn drain_errors(&self) {
        for _ in 0..32 {
            let e = unsafe { (self.get_error)() };
            if e == GL_NO_ERROR {
                break;
            }
            log::debug!("dmabuf_egl: cleared stale {} ({e:#x})", gl_error_name(e));
        }
    }

    fn check(&self, what: &str) -> Result<()> {
        let mut errors = Vec::new();
        for _ in 0..32 {
            let e = unsafe { (self.get_error)() };
            if e == GL_NO_ERROR {
                break;
            }
            errors.push(format!("{} ({e:#x})", gl_error_name(e)));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(render_err(format!("{what}: {}", errors.join(", "))))
        }
    }

    /// [`check`](Self::check) for a routine per-frame step (an upload into
    /// storage that already took one, a draw, a clear, a queued luminance
    /// readback). `glGetError` waits for the driver to catch up (a
    /// pipeline sync under Mesa's `glthread` and threaded vendor drivers),
    /// so release builds skip it: an error still surfaces through the
    /// checks that stay (storage allocation, shader builds, framebuffers,
    /// readbacks, EGL image imports), and each render call drains errors
    /// left over from before it. Debug builds and tests check every step.
    #[inline]
    fn check_routine(&self, what: &str) -> Result<()> {
        #[cfg(debug_assertions)]
        {
            self.check(what)
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = what;
            Ok(())
        }
    }
}

unsafe fn cstr_lossy(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

fn has_word(list: &str, name: &str) -> bool {
    list.split_ascii_whitespace().any(|w| w == name)
}

/// The CGL entry points this module uses (macOS `OpenGL.framework`).
#[cfg(target_os = "macos")]
struct CglApi {
    lib: Library,
    get_current_context: unsafe extern "C" fn() -> *mut c_void,
}

#[cfg(target_os = "macos")]
impl CglApi {
    fn load() -> std::result::Result<Self, String> {
        const OPENGL: &str = "/System/Library/Frameworks/OpenGL.framework/OpenGL";
        // SAFETY: the system OpenGL framework has no unsound initialisers.
        let lib =
            unsafe { Library::new(OPENGL) }.map_err(|e| format!("cannot load {OPENGL}: {e}"))?;
        // SAFETY: `CGLContextObj CGLGetCurrentContext(void)`.
        let get_current_context = unsafe { lib_fn(&lib, "CGLGetCurrentContext") }
            .ok_or_else(|| "OpenGL.framework has no CGLGetCurrentContext".to_string())?;
        Ok(Self {
            lib,
            get_current_context,
        })
    }

    /// Whether a CGL context is current on this thread.
    fn has_current_context(&self) -> bool {
        // SAFETY: no preconditions.
        !unsafe { (self.get_current_context)() }.is_null()
    }
}

#[cfg(target_os = "macos")]
fn cgl_api() -> Result<&'static CglApi> {
    static CGL: OnceLock<std::result::Result<CglApi, String>> = OnceLock::new();
    CGL.get_or_init(CglApi::load)
        .as_ref()
        .map_err(|e| render_err(e.clone()))
}

/// GL entry points of CGL contexts: `dlsym` in `OpenGL.framework`, which
/// exports every core function of the desktop profiles.
#[cfg(target_os = "macos")]
fn cgl_gl_api() -> Result<&'static GlApi> {
    static GL: OnceLock<std::result::Result<GlApi, String>> = OnceLock::new();
    let cgl = cgl_api()?;
    GL.get_or_init(|| {
        let lookup: ProcLookup = Box::new(move |name: &CStr| {
            // SAFETY: looking a symbol up does not call it.
            unsafe { cgl.lib.get::<FnPtr>(name.to_bytes_with_nul()) }
                .map_or(std::ptr::null(), |sym| *sym as *const c_void)
        });
        GlApi::load(lookup, &[])
    })
    .as_ref()
    .map_err(|e| render_err(e.clone()))
}

// ---------------------------------------------------------------------------
// Displays and contexts
// ---------------------------------------------------------------------------

/// Process-wide `eglInitialize` reference counts per display, so one owner
/// dropping never terminates a display another owner still uses.
static DISPLAY_REFS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn display_ref(egl: &EglApi, display: EglDisplay) -> Result<(EglInt, EglInt)> {
    let mut refs = DISPLAY_REFS.lock().unwrap_or_else(|e| e.into_inner());
    let (mut major, mut minor) = (0, 0);
    if unsafe { (egl.initialize)(display, &mut major, &mut minor) } == EGL_FALSE {
        return Err(egl.error("eglInitialize"));
    }
    let key = display as usize;
    match refs.iter_mut().find(|(k, _)| *k == key) {
        Some((_, count)) => *count += 1,
        None => refs.push((key, 1)),
    }
    Ok((major, minor))
}

fn display_unref(egl: &EglApi, display: EglDisplay) {
    let mut refs = DISPLAY_REFS.lock().unwrap_or_else(|e| e.into_inner());
    let key = display as usize;
    if let Some(i) = refs.iter().position(|(k, _)| *k == key) {
        refs[i].1 -= 1;
        if refs[i].1 == 0 {
            refs.swap_remove(i);
            unsafe { (egl.terminate)(display) };
        }
    }
}

/// A GBM device on a DRM render node, the native display of
/// `EGL_PLATFORM_GBM_KHR`.
#[cfg(target_os = "linux")]
struct GbmDevice {
    device: *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    _lib: Library,
    _node: std::fs::File,
}

#[cfg(target_os = "linux")]
impl GbmDevice {
    fn open() -> Option<Self> {
        // SAFETY: libgbm is a plain C library.
        let lib = unsafe { Library::new("libgbm.so.1") }.ok()?;
        let create: unsafe extern "C" fn(c_int) -> *mut c_void =
            unsafe { lib_fn(&lib, "gbm_create_device")? };
        let destroy = unsafe { lib_fn(&lib, "gbm_device_destroy")? };
        for minor in 128..192 {
            let path = format!("/dev/dri/renderD{minor}");
            let Ok(node) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            else {
                continue;
            };
            let device = unsafe { create(node.as_raw_fd()) };
            if !device.is_null() {
                return Some(Self {
                    device,
                    destroy,
                    _lib: lib,
                    _node: node,
                });
            }
        }
        None
    }
}

#[cfg(target_os = "linux")]
impl Drop for GbmDevice {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.device) };
    }
}

/// An initialised EGL display this module owns a reference to.
struct OwnedDisplay {
    egl: &'static EglApi,
    raw: EglDisplay,
    platform: &'static str,
    // Dropped after the display is terminated (fields drop after `drop`).
    #[cfg(target_os = "linux")]
    _gbm: Option<GbmDevice>,
}

impl Drop for OwnedDisplay {
    fn drop(&mut self) {
        display_unref(self.egl, self.raw);
    }
}

/// The first DRM device with a render node (the GPU rather than a software
/// rasteriser), when the EGL device extensions are present.
fn hardware_device(egl: &EglApi) -> Option<EglDevice> {
    let query_devices = egl.query_devices_ext?;
    let query_string = egl.query_device_string_ext?;
    let mut count = 0;
    unsafe {
        if query_devices(0, std::ptr::null_mut(), &mut count) == EGL_FALSE || count <= 0 {
            return None;
        }
        let mut devices = vec![std::ptr::null_mut(); count as usize];
        if query_devices(count, devices.as_mut_ptr(), &mut count) == EGL_FALSE {
            return None;
        }
        devices.truncate(count.max(0) as usize);
        let found = devices
            .into_iter()
            .find(|&d| !query_string(d, EGL_DRM_RENDER_NODE_FILE_EXT).is_null());
        // Devices without a render node leave EGL_BAD_PARAMETER behind.
        (egl.get_error)();
        found
    }
}

#[derive(Debug, Clone, Copy)]
enum HeadlessPlatform {
    /// Surfaceless on an explicit hardware device. The attribute list also
    /// makes it a display of its own, isolated from other surfaceless users
    /// in the process (e.g. wgpu's GL backend) that may terminate theirs.
    SurfacelessDevice,
    Surfaceless,
    Gbm,
    Default,
}

impl HeadlessPlatform {
    fn name(self) -> &'static str {
        match self {
            Self::SurfacelessDevice => "surfaceless (hardware device)",
            Self::Surfaceless => "surfaceless",
            Self::Gbm => "gbm",
            Self::Default => "default",
        }
    }

    fn open(self, egl: &'static EglApi, client_exts: &str) -> Result<OwnedDisplay> {
        let none_attrib = [EGL_NONE as EglAttrib];
        let none_int = [EGL_NONE];
        #[cfg(target_os = "linux")]
        let mut gbm = None;
        let raw = unsafe {
            match self {
                Self::SurfacelessDevice => {
                    let get = egl
                        .get_platform_display
                        .ok_or_else(|| render_err("no eglGetPlatformDisplay"))?;
                    if !has_word(client_exts, "EGL_MESA_platform_surfaceless")
                        || !has_word(client_exts, "EGL_EXT_explicit_device")
                    {
                        return Err(render_err("no EGL_EXT_explicit_device"));
                    }
                    let device = hardware_device(egl)
                        .ok_or_else(|| render_err("no EGL device with a render node"))?;
                    let attribs = [
                        EGL_DEVICE_EXT as EglAttrib,
                        device as EglAttrib,
                        EGL_NONE as EglAttrib,
                    ];
                    get(
                        EGL_PLATFORM_SURFACELESS_MESA,
                        std::ptr::null_mut(),
                        attribs.as_ptr(),
                    )
                }
                Self::Surfaceless => {
                    if !has_word(client_exts, "EGL_MESA_platform_surfaceless") {
                        return Err(render_err("no EGL_MESA_platform_surfaceless"));
                    }
                    if let Some(get) = egl.get_platform_display {
                        get(
                            EGL_PLATFORM_SURFACELESS_MESA,
                            std::ptr::null_mut(),
                            none_attrib.as_ptr(),
                        )
                    } else if let Some(get) = egl.get_platform_display_ext {
                        get(
                            EGL_PLATFORM_SURFACELESS_MESA,
                            std::ptr::null_mut(),
                            none_int.as_ptr(),
                        )
                    } else {
                        return Err(render_err("no eglGetPlatformDisplay"));
                    }
                }
                #[cfg(not(target_os = "linux"))]
                Self::Gbm => return Err(render_err("GBM is Linux-only")),
                #[cfg(target_os = "linux")]
                Self::Gbm => {
                    if !has_word(client_exts, "EGL_KHR_platform_gbm")
                        && !has_word(client_exts, "EGL_MESA_platform_gbm")
                    {
                        return Err(render_err("no EGL_KHR_platform_gbm"));
                    }
                    let device =
                        GbmDevice::open().ok_or_else(|| render_err("no GBM render node"))?;
                    let native = device.device;
                    gbm = Some(device);
                    if let Some(get) = egl.get_platform_display {
                        get(EGL_PLATFORM_GBM_KHR, native, none_attrib.as_ptr())
                    } else if let Some(get) = egl.get_platform_display_ext {
                        get(EGL_PLATFORM_GBM_KHR, native, none_int.as_ptr())
                    } else {
                        return Err(render_err("no eglGetPlatformDisplay"));
                    }
                }
                Self::Default => (egl.get_display)(std::ptr::null_mut()),
            }
        };
        if raw.is_null() {
            return Err(egl.error("eglGetPlatformDisplay"));
        }
        display_ref(egl, raw)?;
        Ok(OwnedDisplay {
            egl,
            raw,
            platform: self.name(),
            #[cfg(target_os = "linux")]
            _gbm: gbm,
        })
    }
}

/// A GLES 3 context on a display this module owns.
struct OwnedContext {
    context: EglContext,
    // Dropped (terminated) after the context is destroyed.
    display: OwnedDisplay,
}

impl OwnedContext {
    /// Surfaceless (hardware device first), then GBM, then the default
    /// display; the first that yields a GLES 3 context wins.
    fn new_headless(egl: &'static EglApi) -> Result<Self> {
        let client_exts = egl.string(EGL_NO_DISPLAY, EGL_EXTENSIONS);
        let mut errors = Vec::new();
        for platform in [
            HeadlessPlatform::SurfacelessDevice,
            HeadlessPlatform::Surfaceless,
            HeadlessPlatform::Gbm,
            HeadlessPlatform::Default,
        ] {
            match platform
                .open(egl, &client_exts)
                .and_then(|display| Self::create(egl, display))
            {
                Ok(ctx) => return Ok(ctx),
                Err(e) => errors.push(format!("{}: {e}", platform.name())),
            }
        }
        Err(render_err(format!(
            "no headless EGL display with a GLES 3 context ({})",
            errors.join("; ")
        )))
    }

    fn create(egl: &'static EglApi, display: OwnedDisplay) -> Result<Self> {
        Self::create_with(egl, display, None)
    }

    /// [`Self::create`]; without a configless context, a context of
    /// `window_config` (one that can be made current with a window surface
    /// of that config, see `android_window.rs`) instead of any GLES 3 one.
    fn create_with(
        egl: &'static EglApi,
        display: OwnedDisplay,
        window_config: Option<EglConfig>,
    ) -> Result<Self> {
        let exts = egl.string(display.raw, EGL_EXTENSIONS);
        if !has_word(&exts, "EGL_KHR_surfaceless_context") {
            return Err(render_err("display lacks EGL_KHR_surfaceless_context"));
        }
        let config = if has_word(&exts, "EGL_KHR_no_config_context")
            || has_word(&exts, "EGL_MESA_configless_context")
        {
            EGL_NO_CONFIG_KHR
        } else if let Some(config) = window_config {
            config
        } else {
            let attribs = [
                EGL_RENDERABLE_TYPE,
                EGL_OPENGL_ES3_BIT,
                EGL_SURFACE_TYPE,
                0,
                EGL_NONE,
            ];
            let mut config = std::ptr::null_mut();
            let mut count = 0;
            let ok = unsafe {
                (egl.choose_config)(display.raw, attribs.as_ptr(), &mut config, 1, &mut count)
            };
            if ok == EGL_FALSE || count < 1 {
                return Err(egl.error("eglChooseConfig (GLES 3)"));
            }
            config
        };
        // eglBindAPI is per-thread state: put the caller's choice back.
        let previous_api = unsafe { (egl.query_api)() };
        if unsafe { (egl.bind_api)(EGL_OPENGL_ES_API) } == EGL_FALSE {
            return Err(egl.error("eglBindAPI(EGL_OPENGL_ES_API)"));
        }
        let mut context = EGL_NO_CONTEXT;
        for minor in [2, 1, 0] {
            let attribs = [
                EGL_CONTEXT_MAJOR_VERSION,
                3,
                EGL_CONTEXT_MINOR_VERSION,
                minor,
                EGL_NONE,
            ];
            context = unsafe {
                (egl.create_context)(display.raw, config, EGL_NO_CONTEXT, attribs.as_ptr())
            };
            if !context.is_null() {
                break;
            }
        }
        if context.is_null() {
            let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
            context = unsafe {
                (egl.create_context)(display.raw, config, EGL_NO_CONTEXT, attribs.as_ptr())
            };
        }
        let error = context
            .is_null()
            .then(|| egl.error("eglCreateContext (GLES 3)"));
        if previous_api != 0 && previous_api != EGL_OPENGL_ES_API {
            unsafe { (egl.bind_api)(previous_api) };
        }
        match error {
            Some(e) => Err(e),
            None => Ok(Self { context, display }),
        }
    }
}

impl Drop for OwnedContext {
    fn drop(&mut self) {
        let egl = self.display.egl;
        unsafe {
            if (egl.get_current_context)() == self.context {
                (egl.make_current)(
                    self.display.raw,
                    EGL_NO_SURFACE,
                    EGL_NO_SURFACE,
                    EGL_NO_CONTEXT,
                );
            }
            (egl.destroy_context)(self.display.raw, self.context);
        }
    }
}

/// Makes an owned context current and restores whatever was current before
/// (another context stays untouched; with nothing before, ours stays bound).
struct CurrentGuard {
    egl: &'static EglApi,
    previous: Option<(EglDisplay, EglSurface, EglSurface, EglContext)>,
}

impl CurrentGuard {
    fn bind(egl: &'static EglApi, display: EglDisplay, context: EglContext) -> Result<Self> {
        unsafe {
            let current = (egl.get_current_context)();
            if current == context {
                return Ok(Self {
                    egl,
                    previous: None,
                });
            }
            let previous = (!current.is_null()).then(|| {
                (
                    (egl.get_current_display)(),
                    (egl.get_current_surface)(EGL_DRAW),
                    (egl.get_current_surface)(EGL_READ),
                    current,
                )
            });
            if (egl.make_current)(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context) == EGL_FALSE {
                return Err(egl.error("eglMakeCurrent"));
            }
            Ok(Self { egl, previous })
        }
    }
}

impl Drop for CurrentGuard {
    fn drop(&mut self) {
        if let Some((display, draw, read, context)) = self.previous {
            unsafe { (self.egl.make_current)(display, draw, read, context) };
        }
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// What EGL and GL on this machine offer for DMA-BUF import.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EglDmaBufProbe {
    /// Which EGL platform the display came from (e.g. `surfaceless`), or
    /// `current` for a context somebody else created.
    pub egl_platform: String,
    pub egl_vendor: String,
    pub egl_version: String,
    pub gl_renderer: String,
    pub gl_version: String,
    /// `EGL_EXT_image_dma_buf_import`.
    pub has_dmabuf_import: bool,
    /// `EGL_EXT_image_dma_buf_import_modifiers`.
    pub has_dmabuf_modifiers: bool,
    /// `GL_OES_EGL_image_external` or `GL_OES_EGL_image_external_essl3`.
    pub has_external_oes: bool,
    /// `GL_EXT_texture_norm16` (or a desktop GL context, where `R16` is core).
    pub has_r16_norm: bool,
}

/// GL facts the renderer needs beyond the public probe.
#[derive(Debug, Clone, Copy)]
struct GlFlavor {
    gles: bool,
    /// `samplerExternalOES` usable from `#version 300 es` shaders.
    external_essl3: bool,
    /// GPU timer queries: `GL_EXT_disjoint_timer_query` (GLES), or
    /// `GL_ARB_timer_query` / core GL 3.3 (desktop GL).
    timer_query: bool,
    /// Immutable texture storage (`glTexStorage2D`): GLES 3.0, GL 4.2 or
    /// `GL_ARB_texture_storage`, with the entry point resolved.
    tex_storage: bool,
    /// `GL_KHR_parallel_shader_compile` / `GL_ARB_parallel_shader_compile`:
    /// shaders compile on driver threads and `GL_COMPLETION_STATUS_KHR`
    /// says, without waiting, when a program has linked.
    parallel_compile: bool,
    /// `GL_EXT_YUV_target` with `samplerExternalOES` (ESSL 3): external
    /// images can be sampled as raw Y'CbCr (`__samplerExternal2DY2YEXT`).
    yuv_target: bool,
    /// `EGL_ANDROID_get_native_client_buffer` and
    /// `EGL_ANDROID_image_native_buffer`: `AHardwareBuffer`s import as
    /// EGL images.
    #[cfg(target_os = "android")]
    native_buffer: bool,
    /// `EGL_KHR_fence_sync` and `EGL_ANDROID_native_fence_sync`: a draw
    /// can hand out a sync fd that signals once the GPU is done with it.
    #[cfg(target_os = "android")]
    native_fence: bool,
}

/// Queries the display and the current GL context.
/// `egl` is `None` for a CGL context (no EGL strings or extensions).
fn collect_probe(
    egl: Option<&EglApi>,
    gl: &GlApi,
    display: EglDisplay,
    platform: &str,
) -> (EglDmaBufProbe, GlFlavor) {
    gl.drain_errors();
    let egl_string = |name| egl.map(|egl| egl.string(display, name)).unwrap_or_default();
    let egl_exts = egl_string(EGL_EXTENSIONS);
    let gl_version = gl.string(GL_VERSION);
    let gles = gl_version.starts_with("OpenGL ES");
    let major = gl.integer(GL_MAJOR_VERSION);
    let minor = gl.integer(GL_MINOR_VERSION);
    let mut gl_exts = Vec::new();
    match gl.get_stringi {
        Some(get_stringi) if major >= 3 => {
            let count = gl.integer(GL_NUM_EXTENSIONS).max(0) as GLuint;
            for i in 0..count {
                let ext = unsafe { cstr_lossy(get_stringi(GL_EXTENSIONS, i).cast()) };
                if !ext.is_empty() {
                    gl_exts.push(ext);
                }
            }
        }
        _ => gl_exts.extend(
            gl.string(GL_EXTENSIONS)
                .split_ascii_whitespace()
                .map(str::to_string),
        ),
    }
    gl.drain_errors();
    let has_gl = |name: &str| gl_exts.iter().any(|e| e == name);
    let external_essl3 = gles && has_gl("GL_OES_EGL_image_external_essl3");
    let renderer = gl.string(GL_RENDERER);
    let vendor = gl.string(GL_VENDOR);
    let probe = EglDmaBufProbe {
        egl_platform: platform.to_string(),
        egl_vendor: egl_string(EGL_VENDOR),
        egl_version: egl_string(EGL_VERSION),
        gl_renderer: if vendor.is_empty() || renderer.contains(&vendor) {
            renderer
        } else {
            format!("{renderer} ({vendor})")
        },
        gl_version,
        has_dmabuf_import: has_word(&egl_exts, "EGL_EXT_image_dma_buf_import"),
        has_dmabuf_modifiers: has_word(&egl_exts, "EGL_EXT_image_dma_buf_import_modifiers"),
        has_external_oes: has_gl("GL_OES_EGL_image_external") || external_essl3,
        has_r16_norm: has_gl("GL_EXT_texture_norm16") || !gles,
    };
    (
        probe,
        GlFlavor {
            gles,
            external_essl3,
            timer_query: if gles {
                has_gl("GL_EXT_disjoint_timer_query")
            } else {
                // GL_TIME_ELAPSED queries are core since GL 3.3.
                has_gl("GL_ARB_timer_query") || major > 3 || (major == 3 && minor >= 3)
            },
            tex_storage: gl.tex_storage_2d.is_some()
                && if gles {
                    major >= 3
                } else {
                    major > 4 || (major == 4 && minor >= 2) || has_gl("GL_ARB_texture_storage")
                },
            parallel_compile: gl.max_shader_compiler_threads.is_some()
                && (has_gl("GL_KHR_parallel_shader_compile")
                    || has_gl("GL_ARB_parallel_shader_compile")),
            yuv_target: external_essl3 && has_gl("GL_EXT_YUV_target"),
            #[cfg(target_os = "android")]
            native_buffer: has_word(&egl_exts, "EGL_ANDROID_get_native_client_buffer")
                && has_word(&egl_exts, "EGL_ANDROID_image_native_buffer"),
            #[cfg(target_os = "android")]
            native_fence: has_word(&egl_exts, "EGL_KHR_fence_sync")
                && has_word(&egl_exts, "EGL_ANDROID_native_fence_sync"),
        },
    )
}

/// Opens a headless (surfaceless, else GBM, else default) EGL display with a
/// GLES 3 context, reports its DMA-BUF import capabilities and tears it all
/// down again.
pub fn probe_egl_dmabuf() -> Result<EglDmaBufProbe> {
    let egl = egl_api()?;
    let gl = gl_api()?;
    let owned = OwnedContext::new_headless(egl)?;
    let _current = CurrentGuard::bind(egl, owned.display.raw, owned.context)?;
    Ok(collect_probe(Some(egl), gl, owned.display.raw, owned.display.platform).0)
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// Sampling geometry of one DMA-BUF picture in a target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DmaBufGeometry {
    /// `[scale_x, scale_y, offset_x, offset_y]` mapping target UVs to
    /// visible-picture UVs (see [`super::uv_transform`]); outside `[0, 1]` is
    /// letterbox.
    pub transform: [f32; 4],
    /// Visible share of the coded surface, `display / coded` per axis:
    /// `texture_uv = picture_uv * crop + crop_offset`.
    pub crop: [f32; 2],
    /// Top-left corner of the visible rectangle in coded-surface UVs
    /// (`[left / coded_w, top / coded_h]`); zero for pictures whose
    /// visible part starts at the surface origin (every DMA-BUF).
    pub crop_offset: [f32; 2],
    /// Luma texture-coordinate clamp `[min_u, min_v, max_u, max_v]`: the
    /// first and last visible texel centres.
    pub luma_bounds: [f32; 4],
    /// Chroma (half-resolution) texture-coordinate clamp, as `luma_bounds`.
    pub chroma_bounds: [f32; 4],
    /// One luma texel of the coded surface.
    pub texel: [f32; 2],
    /// Clockwise display rotation in quarter turns (0..=3): display UVs
    /// (after `transform`) become picture UVs through
    /// [`super::rotate_display_uv`].
    pub rotation: u32,
}

/// Geometry for a `coded` (width, height) surface whose top-left `display`
/// (width, height) is the picture, drawn into a `target` (width, height).
/// A zero display size means the whole surface is visible.
pub fn dmabuf_geometry(
    coded: (u32, u32),
    display: (u32, u32),
    target: (u32, u32),
    fit: FitMode,
) -> DmaBufGeometry {
    dmabuf_geometry_oriented(coded, display, (1, 1), 0, target, fit)
}

/// [`dmabuf_geometry`] for a picture with sample aspect ratio `sar`
/// (`(num, den)`), shown rotated clockwise by `rotation_deg`: the display
/// aspect is `display_w * sar.0 / (display_h * sar.1)`, with width and
/// height swapped for 90 and 270 degrees.
pub fn dmabuf_geometry_oriented(
    coded: (u32, u32),
    display: (u32, u32),
    sar: (u32, u32),
    rotation_deg: u16,
    target: (u32, u32),
    fit: FitMode,
) -> DmaBufGeometry {
    dmabuf_geometry_view(
        coded,
        display,
        sar,
        rotation_deg,
        target,
        fit,
        &VideoRenderSettings::default(),
    )
}

/// [`dmabuf_geometry_oriented`] with the zoom, pan and aspect override of
/// `settings` applied to the transform (see [`super::uv_transform_view`]).
/// The crop and texel clamps are those of the visible picture whatever the
/// view, so a zoomed or panned picture never shows coded padding.
pub fn dmabuf_geometry_view(
    coded: (u32, u32),
    display: (u32, u32),
    sar: (u32, u32),
    rotation_deg: u16,
    target: (u32, u32),
    fit: FitMode,
    settings: &VideoRenderSettings,
) -> DmaBufGeometry {
    dmabuf_geometry_rect(
        coded,
        (0, 0, display.0, display.1),
        sar,
        rotation_deg,
        target,
        fit,
        settings,
    )
}

/// [`dmabuf_geometry_view`] for a visible rectangle `(left, top, width,
/// height)` anywhere in the `coded` surface (Android: an
/// `AHardwareBuffer`'s crop rectangle, which may start past the origin).
/// A zero width / height means "to the surface's edge"; the rectangle is
/// clamped to the surface. Texel clamps keep both planes inside the
/// rectangle (4:2:0 chroma: from the chroma texel holding `left / 2` to the
/// one holding the last visible column), so neither the padding nor the
/// rows / columns cropped off the top-left bleed into the filter.
pub fn dmabuf_geometry_rect(
    coded: (u32, u32),
    visible: (u32, u32, u32, u32),
    sar: (u32, u32),
    rotation_deg: u16,
    target: (u32, u32),
    fit: FitMode,
    settings: &VideoRenderSettings,
) -> DmaBufGeometry {
    let coded_w = coded.0.max(1);
    let coded_h = coded.1.max(1);
    let left = visible.0.min(coded_w - 1);
    let top = visible.1.min(coded_h - 1);
    let extent = |d: u32, room: u32| if d == 0 { room } else { d.min(room) };
    let display_w = extent(visible.2, coded_w - left);
    let display_h = extent(visible.3, coded_h - top);
    let (chroma_w, chroma_h) = (coded_w.div_ceil(2), coded_h.div_ceil(2));
    // First and one-past-last texel of each plane inside the rectangle.
    let luma = (left, top, left + display_w, top + display_h);
    let chroma = (
        left / 2,
        top / 2,
        (left + display_w).div_ceil(2),
        (top + display_h).div_ceil(2),
    );
    let bounds = |(x0, y0, x1, y1): (u32, u32, u32, u32), w: u32, h: u32| {
        let (w, h) = (w as f32, h as f32);
        [
            (x0 as f32 + 0.5) / w,
            (y0 as f32 + 0.5) / h,
            (x1 as f32 - 0.5) / w,
            (y1 as f32 - 0.5) / h,
        ]
    };
    DmaBufGeometry {
        transform: uv_transform_view(
            display_w,
            display_h,
            sar,
            rotation_deg,
            target.0,
            target.1,
            fit,
            settings,
        ),
        crop: [
            display_w as f32 / coded_w as f32,
            display_h as f32 / coded_h as f32,
        ],
        crop_offset: [left as f32 / coded_w as f32, top as f32 / coded_h as f32],
        luma_bounds: bounds(luma, coded_w, coded_h),
        chroma_bounds: bounds(chroma, chroma_w, chroma_h),
        texel: [1.0 / coded_w as f32, 1.0 / coded_h as f32],
        rotation: rotation_mode(rotation_deg),
    }
}

// ---------------------------------------------------------------------------
// Shaders
// ---------------------------------------------------------------------------

const VERTEX_BODY: &str = r#"
uniform vec4 u_transform;
uniform float u_flip_y;
out vec2 v_uv;

void main() {
    // (-1,-1), (3,-1), (-1,3): one triangle that covers the whole clip space.
    float x = float((gl_VertexID << 1) & 2) * 2.0 - 1.0;
    float y = float(gl_VertexID & 2) * 2.0 - 1.0;
    // Surface UV with the origin at the picture's top-left corner.
    vec2 surface_uv = vec2(x * 0.5 + 0.5, 0.5 - y * 0.5);
    // u_flip_y = -1 puts the picture's top row at framebuffer row 0, the
    // first row glReadPixels returns.
    gl_Position = vec4(x, y * u_flip_y, 0.0, 1.0);
    v_uv = surface_uv * u_transform.xy + u_transform.zw;
}
"#;

/// GLSL port of `shader.wgsl`'s colour pipeline. `VEYLO_EXTERNAL` selects
/// one driver-converted `samplerExternalOES` image instead of two planes.
///
/// Without defines this is the full uber-shader. The `VEYLO_NO_*` defines
/// ([`ShaderFeatures`]) compile optional stages out, so a frame that does
/// not use a stage never pays for it in compile time (software GL such as
/// SwiftShader JIT-compiles the whole program on its first draw), registers
/// or battery. A stage is only compiled out where its uniforms would skip
/// it anyway, so every variant draws exactly what the full shader does.
pub(super) const FRAGMENT_BODY: &str = r#"
in vec2 v_uv;
out vec4 frag_color;

// A specialised program (ShaderKey::spec) defines VEYLO_<MODE> for the
// per-stream modes: each is then a compile-time constant, and the
// compiler folds every branch on it.
#ifdef VEYLO_FORMAT
const int u_format = VEYLO_FORMAT;
#else
#ifdef VEYLO_BYTE_SPLIT
// A byte-split program draws nothing but byte-split P010.
const int u_format = 3;
#else
uniform int u_format;        // 0 = NV12 (8-bit), 1 = RGBA8, 2 = P010 (16-bit unorm), 3 = P010 as bytes (RG8 / RGBA8)
#endif
#endif
#ifdef VEYLO_COLOR_SPACE
const int u_color_space = VEYLO_COLOR_SPACE;
#else
uniform int u_color_space;   // 0 = BT.709, 1 = BT.601, 2 = BT.2020, 3 = DV IPT-PQ-c2
#endif
#ifdef VEYLO_TRANSFER
const int u_transfer = VEYLO_TRANSFER;
#else
uniform int u_transfer;      // 0 = SDR, 1 = PQ, 2 = HLG
#endif
#ifdef VEYLO_HDR_MODE
const int u_hdr_mode = VEYLO_HDR_MODE;
#else
uniform int u_hdr_mode;      // 0 = BT.2390, 1 = Hable, 2 = Reinhard, 3 = passthrough, 4 = spline
#endif
#ifdef VEYLO_OUTPUT_GAMUT
const int u_output_gamut = VEYLO_OUTPUT_GAMUT;
#else
uniform int u_output_gamut;  // 0 = BT.709, 1 = Display P3
#endif
#ifdef VEYLO_RANGE
const int u_range = VEYLO_RANGE;
#else
uniform int u_range;         // 0 = limited ("TV"), 1 = full ("PC") range
#endif
// Dither amplitude: one LSB of the target (1/255 for 8 bits, 1/1023 for
// 10 bits), 0 for a floating-point target.
uniform float u_dither_lsb;
uniform float u_ref_white;   // HDR target: nits shown as output white (1.0)
uniform float u_peak;        // brightest source nits
// PQ signals of max(u_peak, white) and of the white (max(u_ref_white, 1)),
// computed once on the CPU instead of in every fragment.
uniform vec2 u_tone_pq;
uniform vec2 u_crop;         // visible share of the coded surface
uniform vec2 u_crop_offset;  // its top-left corner (coded-surface UV)
uniform vec4 u_luma_bounds;  // min.xy, max.xy texel centres
uniform vec4 u_chroma_bounds;
uniform vec2 u_texel;        // one luma texel of the coded surface (UV)
// Chroma lookup offset in chroma texels for the stream's 4:2:0 chroma
// location (ChromaLocation::texel_shift): (0.25, 0) for type 0 (left).
uniform vec2 u_chroma_shift;
// Field deinterlacing: x = 0 draws the frame as it is, 1 rebuilds it from
// the even (top) rows, 2 from the odd (bottom) rows; y / z = luma / chroma
// rows of the coded planes.
uniform vec3 u_field;
uniform int u_perceptual_gamut; // 1 = Oklab soft gamut mapping, 0 = desaturating clip
uniform float u_contrast_recovery; // 0 = off; needs this frame's u_luma_low
uniform vec2 u_analysis_size;  // luminance grid (VEYLO_ANALYSIS)
// Luminance grid of this frame, filtered bilinearly: R + B / 255 = mean
// PQ luminance of a tile (a cheap low-pass of the picture), G = maximum.
uniform highp sampler2D u_luma_low;
uniform vec4 u_bcsg;         // brightness, contrast, saturation, gamma
uniform float u_sharpness;   // CAS strength, 0 = off
uniform float u_deband;      // debanding strength, 0 = off
uniform int u_rotation;      // clockwise display rotation, quarter turns
uniform int u_hq;            // 1 = Catmull-Rom bicubic luma / RGBA
#ifdef VEYLO_EXTERNAL
uniform highp samplerExternalOES ext_tex;
#else
#ifdef VEYLO_YUV_TARGET
// One external image sampled as raw Y'CbCr (GL_EXT_YUV_target): .r = Y',
// .g = Cb, .b = Cr, normalised to the buffer's own bit depth, with no
// driver conversion. Its coded size comes as a uniform (textureSize is not
// promised for this sampler type).
uniform highp __samplerExternal2DY2YEXT yuv_tex;
uniform vec2 u_yuv_size;
#else
uniform highp sampler2D y_tex;
uniform highp sampler2D uv_tex;
#endif
#endif

// Plane taps of the Y'CbCr paths: LUMA_TAP returns the luma (or RGBA)
// texel in .r (.rgba), CHROMA_TAP the Cb / Cr texel in .rg (byte-split
// P010: the joined 16-bit values, VEYLO_BYTE_SPLIT; the raw bytes in
// .rg / .rgba in any other program), P010_SCALE turns a P010 sample into
// its 10-bit code.
// (Unused by the driver-converted VEYLO_EXTERNAL path.)
#ifdef VEYLO_YUV_TARGET
#define LUMA_TAP(p) texture(yuv_tex, p)
#define CHROMA_TAP(p) texture(yuv_tex, p).gbgb
#define LUMA_SIZE u_yuv_size
// Each plane is filtered at its own resolution (as with two planes), so
// the chroma siting shift below applies alike.
#define CHROMA_SIZE max(ceil(0.5 * u_yuv_size), vec2(1.0))
// 10-bit samples come back as code / 1023.
#define P010_SCALE 1023.0
#else
#ifdef VEYLO_BYTE_SPLIT
// Byte-split P010: bilinear in the shader on joined 16-bit texels (see
// luma_bilinear), returned as an R16 / RG16 tap would return them.
#define LUMA_TAP(p) vec4(luma_bilinear(p), 0.0, 0.0, 1.0)
#define CHROMA_TAP(p) vec4(chroma_bilinear(p), 0.0, 1.0)
#else
#define LUMA_TAP(p) textureLod(y_tex, p, 0.0)
#define CHROMA_TAP(p) textureLod(uv_tex, p, 0.0)
#endif
#define LUMA_SIZE vec2(textureSize(y_tex, 0))
#define CHROMA_SIZE vec2(textureSize(uv_tex, 0))
// R16 unorm returns v / 65535; P010 keeps the 10-bit code in bits 6..15.
#define P010_SCALE (65535.0 / 64.0)
#endif

const int FORMAT_RGBA = 1;
const int FORMAT_P010 = 2;
const int FORMAT_P010_RG8 = 3;
const int CS_BT601 = 1;
const int CS_BT2020 = 2;
// Dolby Vision Profile 5 IPT-PQ-c2 (full range, PQ; never ExternalOes).
const int CS_DV_IPT = 3;
const int TRANSFER_PQ = 1;
const int TRANSFER_HLG = 2;
const int HDR_HABLE = 1;
const int HDR_REINHARD = 2;
const int HDR_PASSTHROUGH = 3;
const int HDR_SPLINE = 4;
const int GAMUT_P3 = 1;
const int RANGE_FULL = 1;

const vec3 LUMA_709 = vec3(0.2126, 0.7152, 0.0722);
const vec3 LUMA_601 = vec3(0.299, 0.587, 0.114);
const vec3 LUMA_2020 = vec3(0.2627, 0.6780, 0.0593);
const vec3 LUMA_P3 = vec3(0.2289746, 0.6917385, 0.0792869);

// Spline tone curve: the knee sits where the Hermite roll-off's start
// slope (1) is SPLINE_KNEE_ALPHA times its secant; the slope at the peak is
// SPLINE_END_BETA times the secant (inside the Fritsch-Carlson region, so
// the curve is strictly monotonic).
const float SPLINE_KNEE_ALPHA = 3.6;
const float SPLINE_END_BETA = 1.2;
// Share of the in-gamut chroma left untouched by the soft gamut knee.
const float GAMUT_KNEE = 0.82;
// Half-width (PQ) of the finite difference that measures the tone curve's
// local slope for contrast recovery.
const float SLOPE_STEP = 0.01;
// Most of it (PQ) that counts as local detail.
const float DETAIL_MAX = 0.05;

// SMPTE ST 2084.
const float PQ_M1 = 0.1593017578125;
const float PQ_M2 = 78.84375;
const float PQ_C1 = 0.8359375;
const float PQ_C2 = 18.8515625;
const float PQ_C3 = 18.6875;
const float PQ_MAX_NITS = 10000.0;

// ARIB STD-B67 / BT.2100 HLG.
const float HLG_A = 0.17883277;
const float HLG_B = 0.28466892;
const float HLG_C = 0.55991073;
const float HLG_GAMMA = 1.2;
const float HLG_NOMINAL_PEAK_NITS = 1000.0;

const float HIGHLIGHT_DESAT = 0.4;
const float TINY = 1e-20;

// Largest neighbour difference (unorm luma) still treated as banding.
const float DEBAND_THRESHOLD = 0.035;
// Hable filmic curve exposure bias.
const float HABLE_EXPOSURE = 2.0;

// VEYLO_SAFE_MATH_BEGIN
// Domain-safe pow / sqrt / tanh: every one the shader takes goes through
// these (a test checks the source). GLSL leaves pow(x, y) undefined for
// x < 0 and for x = 0 with y <= 0, and lets drivers build it as
// exp2(y * log2(x)) (log2(0) = -inf, log2(x < 0) = NaN), sqrt as
// x * inversesqrt(x) (NaN at 0) and tanh as (e^2x - 1) / (e^2x + 1) (NaN
// once e^2x overflows); Mesa and Adreno guard these themselves, PowerVR
// need not. A NaN that reaches a fixed-point surface lands as an arbitrary
// code, e.g. a full-scale red or green dot. For in-domain arguments each
// helper returns exactly what the bare builtin does.
float spow(float x, float e) {
    return pow(max(x, TINY), e);
}

vec3 spow(vec3 x, vec3 e) {
    return pow(max(x, vec3(TINY)), e);
}

// spow that keeps zero (and anything below) at exactly 0, for e > 0.
vec3 spow0(vec3 x, vec3 e) {
    return mix(vec3(0.0), spow(x, e), greaterThan(x, vec3(0.0)));
}

float ssqrt(float x) {
    return x > 0.0 ? sqrt(x) : 0.0;
}

// tanh(+-10) is +-1 in single precision already.
float stanh(float x) {
    return tanh(clamp(x, -10.0, 10.0));
}

// Final colour: NaN to 0, then [0, 1]. The NaN test works on the bits (a
// NaN in any channel makes the channel sum NaN), so no fast-math compiler
// can fold it away, and clamp() never sees a NaN (what it returns for one
// is up to the GPU). Exact for every finite colour already in [0, 1].
vec3 finite01(vec3 c) {
    bool bad = (floatBitsToUint(c.r + c.g + c.b) & 0x7fffffffu) > 0x7f800000u;
    return clamp(bad ? vec3(0.0) : c, 0.0, 1.0);
}
// VEYLO_SAFE_MATH_END

#ifndef VEYLO_NO_HDR
// Dolby Vision IPT-PQ-c2 -> PQ-coded L'M'S' (libplacebo pl_ipt_ipt2lms,
// the inverse of the Ebner & Fairchild LMS -> IPT matrix: the first column
// is 1, so I with P = T = 0 is a neutral L' = M' = S' = I).
vec3 dv_ipt_to_lms_pq(float i, float p, float t) {
    vec3 c = vec3(i, p, t);
    return vec3(
        dot(vec3(1.0, 0.0975689305, 0.2052264332), c),
        dot(vec3(1.0, -0.1138764855, 0.1332171584), c),
        dot(vec3(1.0, 0.0326151099, -0.6768871831), c));
}

// Linear Dolby IPT LMS -> linear BT.2020: the inverse of BT.2020 -> HPE
// LMS with the 2% crosstalk of IPT-PQ-c2 (every Profile 5 RPU states it;
// ICtCp has 4%), normalised so D65 white is LMS (1, 1, 1): every row sums
// to 1, so greys stay grey.
vec3 dv_lms_to_bt2020(vec3 c) {
    return vec3(
        dot(vec3(3.2387314573, -2.3254943749, 0.0867629176), c),
        dot(vec3(-0.7192911118, 1.8782684789, -0.1589773671), c),
        dot(vec3(-0.0028079651, -0.0715369729, 1.0743449380), c));
}

// Dolby Vision RPU reshaping (libplacebo pl_shader_dovi_reshape): the
// frame's curves (DoviReshape::gpu_data in the DoviReshaping block) turn
// the base layer into I'P'T'. u_dovi = 0 (no RPU) takes the base layer as
// IPT-PQ-c2 as it is. A uniform block rather than a texture: each
// component's bounds and pivots sit at fixed indices the GPU keeps in its
// constant registers, and a 4K picture would otherwise cost some 25
// texture fetches a pixel, too many for a TV's GPU.
uniform int u_dovi;
const int DOVI_VEC4S = 178;
const int DOVI_COMP_VEC4S = 59;
const int DOVI_MAX_PIECES = 8;
layout(std140) uniform DoviReshaping {
    highp vec4 u_dovi_data[DOVI_VEC4S];
};

vec4 dovi_texel(int i) {
    return u_dovi_data[i];
}

// Component c of the reshaped signal; s is that component of sig, the
// clamped base layer sample as fractions of full scale.
float dovi_component(int c, float s, vec3 sig) {
    int base = 1 + c * DOVI_COMP_VEC4S;
    vec4 bounds = dovi_texel(base);
    // The piece: one past each interior pivot s reaches (unused pivot
    // slots hold 1e9).
    int piece = int(dot(step(dovi_texel(base + 1), vec4(s)), vec4(1.0))
        + dot(step(dovi_texel(base + 2), vec4(s)), vec4(1.0)));
    vec4 k = dovi_texel(base + 3 + piece);
    float v;
    if (k.w == 0.0) {
        // Polynomial of the component itself.
        v = (k.z * s + k.y) * s + k.x;
    } else {
        // MMR (k.w = order) of all three components and their products.
        int m = base + 3 + DOVI_MAX_PIECES + 6 * piece;
        vec4 x = vec4(sig.x * sig.y, sig.x * sig.z, sig.y * sig.z, sig.x * sig.y * sig.z);
        v = k.x + dot(dovi_texel(m).xyz, sig) + dot(dovi_texel(m + 1), x);
        if (k.w >= 2.0) {
            v += dot(dovi_texel(m + 2).xyz, sig * sig) + dot(dovi_texel(m + 3), x * x);
            if (k.w >= 3.0) {
                v += dot(dovi_texel(m + 4).xyz, sig * sig * sig)
                    + dot(dovi_texel(m + 5), x * x * x);
            }
        }
    }
    return clamp(v, bounds.x, bounds.y);
}

// A Dolby Vision base layer sample (fractions of full scale) -> reshaped
// I'P'T' less the RPU's offsets -> PQ-coded L'M'S'.
vec3 dovi_to_lms_pq(vec3 sig) {
    sig = clamp(sig, 0.0, 1.0);
    vec3 ipt = vec3(
        dovi_component(0, sig.x, sig),
        dovi_component(1, sig.y, sig),
        dovi_component(2, sig.z, sig)) - dovi_texel(0).xyz;
    return clamp(dv_ipt_to_lms_pq(ipt.x, ipt.y, ipt.z), 0.0, 1.0);
}
#endif

// Y' in [0, 1], Cb/Cr in [-0.5, 0.5]; returns non-linear RGB in [0, 1]
// (for CS_DV_IPT: I, P, T in -> PQ-coded L'M'S' out).
vec3 ycbcr_norm_to_rgb(float y, float cb, float cr, int cs) {
    vec3 rgb;
#ifndef VEYLO_NO_HDR
    if (cs == CS_DV_IPT) {
        rgb = dv_ipt_to_lms_pq(y, cb, cr);
    } else
#endif
    if (cs == CS_BT601) {
        rgb = vec3(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb);
    } else if (cs == CS_BT2020) {
        rgb = vec3(y + 1.4746 * cr, y - 0.164553 * cb - 0.571353 * cr, y + 1.8814 * cb);
    } else {
        rgb = vec3(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb);
    }
    return clamp(rgb, 0.0, 1.0);
}

// Limited (16..235 / 16..240) or full (0..255) range 8-bit, given as unorm
// samples.
vec3 ycbcr8_to_rgb(vec3 s, int cs) {
#ifndef VEYLO_NO_HDR
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(s);
    }
#endif
    if (u_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(s.x, s.y - 128.0 / 255.0, s.z - 128.0 / 255.0, cs);
    }
    return ycbcr_norm_to_rgb(
        (s.x * 255.0 - 16.0) / 219.0,
        (s.y * 255.0 - 128.0) / 224.0,
        (s.z * 255.0 - 128.0) / 224.0,
        cs);
}

// Limited (64..940 / 64..960) or full (0..1023) range 10-bit, given as
// code values.
vec3 p010_to_rgb(vec3 codes, int cs) {
#ifndef VEYLO_NO_HDR
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(codes / 1023.0);
    }
#endif
    if (u_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(
            codes.x / 1023.0,
            (codes.y - 512.0) / 1023.0,
            (codes.z - 512.0) / 1023.0,
            cs);
    }
    return ycbcr_norm_to_rgb(
        (codes.x - 64.0) / 876.0,
        (codes.y - 512.0) / 896.0,
        (codes.z - 512.0) / 896.0,
        cs);
}

vec3 luma_weights(int cs) {
    // Dolby Vision IPT is linear BT.2020 once decoded (signal_to_nits).
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return LUMA_2020;
    }
    if (cs == CS_BT601) {
        return LUMA_601;
    }
    return LUMA_709;
}

#ifndef VEYLO_NO_HDR
float pq_eotf(float e) {
    float p = spow(clamp(e, 0.0, 1.0), 1.0 / PQ_M2);
    float num = max(p - PQ_C1, 0.0);
    float den = PQ_C2 - PQ_C3 * p;
    return spow(num / den, 1.0 / PQ_M1);
}

float pq_inverse_eotf(float l) {
    float p = spow(clamp(l, 0.0, 1.0), PQ_M1);
    return spow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

vec3 pq_to_nits(vec3 rgb) {
    return vec3(pq_eotf(rgb.r), pq_eotf(rgb.g), pq_eotf(rgb.b)) * PQ_MAX_NITS;
}

float hlg_inverse_oetf(float e) {
    float x = clamp(e, 0.0, 1.0);
    if (x <= 0.5) {
        return x * x / 3.0;
    }
    return (exp((x - HLG_C) / HLG_A) + HLG_B) / 12.0;
}

vec3 hlg_to_nits(vec3 rgb, int cs) {
    vec3 scene = vec3(hlg_inverse_oetf(rgb.r), hlg_inverse_oetf(rgb.g), hlg_inverse_oetf(rgb.b));
    float ys = dot(luma_weights(cs), scene);
    return HLG_NOMINAL_PEAK_NITS * spow(ys, HLG_GAMMA - 1.0) * scene;
}

// HDR signal (PQ / HLG R'G'B', or Dolby Vision PQ L'M'S') -> linear
// display light in nits, in the source primaries (BT.2020 for CS_DV_IPT).
vec3 signal_to_nits(vec3 rgb, int cs) {
    if (cs == CS_DV_IPT) {
        return dv_lms_to_bt2020(pq_to_nits(rgb));
    }
    return u_transfer == TRANSFER_HLG ? hlg_to_nits(rgb, cs) : pq_to_nits(rgb);
}
#endif

vec3 bt2020_to_bt709(vec3 c) {
    return vec3(
        dot(vec3(1.6604910, -0.5876411, -0.0728499), c),
        dot(vec3(-0.1245505, 1.1328999, -0.0083494), c),
        dot(vec3(-0.0181508, -0.1005789, 1.1187297), c));
}

// Exact CIE 1931 D65 linear BT.2020 -> linear Display P3 (rows sum to 1).
vec3 bt2020_to_display_p3(vec3 c) {
    return vec3(
        dot(vec3(1.3435782526, -0.2821796705, -0.0613985821), c),
        dot(vec3(-0.0652974528, 1.0757879158, -0.0104904631), c),
        dot(vec3(0.0028217873, -0.0195984945, 1.0167767073), c));
}

// Linear BT.709 -> linear Display P3 (BT.709 lies inside P3).
vec3 bt709_to_display_p3(vec3 c) {
    return vec3(
        dot(vec3(0.8224619687, 0.1775380313, 0.0), c),
        dot(vec3(0.0331941989, 0.9668058011, 0.0), c),
        dot(vec3(0.0170826307, 0.0723974407, 0.9105199286), c));
}

vec3 target_luma() {
    return u_output_gamut == GAMUT_P3 ? LUMA_P3 : LUMA_709;
}

// Linear light in the source primaries -> the output primaries; BT.601 /
// BT.709 sources are taken as BT.709 primaries.
vec3 to_target_primaries(vec3 c, int cs) {
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return u_output_gamut == GAMUT_P3 ? bt2020_to_display_p3(c) : bt2020_to_bt709(c);
    }
    return u_output_gamut == GAMUT_P3 ? bt709_to_display_p3(c) : c;
}

#ifndef VEYLO_NO_OKLAB
// Linear output-gamut RGB -> Oklab LMS, and back.
vec3 target_to_lms(vec3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return vec3(
            dot(vec3(0.4813798544, 0.4621183697, 0.0565017758), c),
            dot(vec3(0.2288319449, 0.6532168128, 0.1179512422), c),
            dot(vec3(0.0839457557, 0.2241652689, 0.6918889754), c));
    }
    return vec3(
        dot(vec3(0.4122214708, 0.5363325363, 0.0514459929), c),
        dot(vec3(0.2119034982, 0.6806995451, 0.1073969566), c),
        dot(vec3(0.0883024619, 0.2817188376, 0.6299787005), c));
}

vec3 lms_to_target(vec3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return vec3(
            dot(vec3(3.1277689867, -2.2571357955, 0.1293668086), c),
            dot(vec3(-1.0910090474, 2.4133317583, -0.3223227107), c),
            dot(vec3(-0.0260108132, -0.5080413257, 1.5340521389), c));
    }
    return vec3(
        dot(vec3(4.0767416613, -3.3077115904, 0.2309699287), c),
        dot(vec3(-1.2684380041, 2.6097574007, -0.3413193963), c),
        dot(vec3(-0.0041960865, -0.7034186145, 1.7076147009), c));
}

// Sign-keeping cube root (out-of-gamut colour has negative LMS).
vec3 cbrt3(vec3 v) {
    return sign(v) * spow(abs(v), vec3(1.0 / 3.0));
}

// Oklab of the cube-root LMS `q`: L, a, b. The inverse matrix's first
// column is all ones, so the colour of the same L and hue at s times the
// chroma has cube-root LMS L + s * (q - L): chroma search works on q alone.
const vec3 OKLAB_L = vec3(0.2104542553, 0.7936177850, -0.0040720468);
const vec3 OKLAB_A = vec3(1.9779984951, -2.4285922050, 0.4505937099);
const vec3 OKLAB_B = vec3(0.0259040371, 0.7827717662, -0.8086757660);

// How far linear RGB is outside the [0, 1] cube (<= 0 inside).
float gamut_excess(vec3 c) {
    return max(max(c.r, max(c.g, c.b)) - 1.0, -min(c.r, min(c.g, c.b)));
}

// Tolerance of the gamut tests.
const float GAMUT_EPS = 1e-4;

// Linear target RGB of lightness `l` (cube root LMS `l`) and chroma
// `s` times that of `dq` = q - l.
vec3 chroma_scaled(float l, vec3 dq, float s) {
    vec3 q = vec3(l) + s * dq;
    return lms_to_target(q * q * q);
}

// Fast path of gamut_map_oklab, no cube roots: RGB whose largest channel
// is at most GAMUT_FAST_RATIO times its smallest and with
// max + GAMUT_FAST_SPREAD * (max - min) <= GAMUT_FAST_MAX stays inside the
// cube with chroma / GAMUT_KNEE, so the mapping leaves it untouched. The
// knee point's largest channel is at most max * (1 + 0.2895 * (1 - min /
// max)) and its smallest at least 0.039 * max over the whole ratio range,
// for BT.709 and P3 targets (hdr_math_tests checks it). Covers nearly all
// natural colour, neutral highlights up to 0.98 included.
const float GAMUT_FAST_RATIO = 6.0;
const float GAMUT_FAST_SPREAD = 0.3;
const float GAMUT_FAST_MAX = 0.98;

// Perceptual gamut mapping of linear output-gamut RGB: keeps Oklab
// lightness and hue angle, finds the chroma limit C_max(L, h) of the
// [0, 1] cube and compresses chroma with a soft knee: untouched below
// GAMUT_KNEE * C_max, then a tanh roll-off (C1 at the knee) that approaches
// C_max, so saturated reds, neon and blues keep their hue and smooth
// gradients instead of clipping. C_max: 6 bisection steps on the chroma
// scale, then one regula falsi step on the gamut excess (more accurate
// than 9 plain steps; the bracket ends' excess is known up front).
vec3 gamut_map_oklab(vec3 rgb) {
    float hi_c = max(rgb.r, max(rgb.g, rgb.b));
    float lo_c = min(rgb.r, min(rgb.g, rgb.b));
    if (hi_c + GAMUT_FAST_SPREAD * (hi_c - lo_c) <= GAMUT_FAST_MAX
            && hi_c <= GAMUT_FAST_RATIO * lo_c) {
        return rgb;
    }
    vec3 q = cbrt3(target_to_lms(rgb));
    float l = dot(OKLAB_L, q);
    if (l <= 0.0) {
        return vec3(0.0);
    }
    vec2 ab = vec2(dot(OKLAB_A, q), dot(OKLAB_B, q));
    float c = ssqrt(dot(ab, ab));
    if (c < 1e-6) {
        return clamp(rgb, 0.0, 1.0);
    }
    vec3 dq = q - vec3(l);
    // Still inside with chroma / knee: C <= knee * C_max, nothing to do.
    float e_knee = gamut_excess(chroma_scaled(l, dq, 1.0 / GAMUT_KNEE));
    if (e_knee <= GAMUT_EPS) {
        return clamp(rgb, 0.0, 1.0);
    }
    // Bracket of C_max / C: [1, 1 / knee] when the colour is inside,
    // else [0, 1] (scale 0 is the grey of lightness l).
    float e_rgb = gamut_excess(rgb);
    float lo = 0.0;
    float hi = 1.0;
    float g = l * l * l;
    float e_lo = max(g - 1.0, -g);
    float e_hi = e_rgb;
    if (e_rgb <= GAMUT_EPS) {
        lo = 1.0;
        hi = 1.0 / GAMUT_KNEE;
        e_lo = e_rgb;
        e_hi = e_knee;
    }
    for (int i = 0; i < 6; i++) {
        float mid = 0.5 * (lo + hi);
        float e = gamut_excess(chroma_scaled(l, dq, mid));
        if (e <= GAMUT_EPS) {
            lo = mid;
            e_lo = e;
        } else {
            hi = mid;
            e_hi = e;
        }
    }
    float t = clamp((GAMUT_EPS - e_lo) / max(e_hi - e_lo, 1e-9), 0.0, 1.0);
    float s_max = max(lo + (hi - lo) * t, 1e-6 / c);
    float d = 1.0 / s_max;
    if (d > GAMUT_KNEE) {
        d = GAMUT_KNEE + (1.0 - GAMUT_KNEE) * stanh((d - GAMUT_KNEE) / (1.0 - GAMUT_KNEE));
    }
    return clamp(chroma_scaled(l, dq, d * s_max), 0.0, 1.0);
}
#endif

vec3 gamut_clip(vec3 rgb, float y_in);

// Brings linear output-gamut RGB into [0, 1]: the Oklab soft mapping or
// the desaturating clip, per u_perceptual_gamut.
vec3 map_gamut(vec3 rgb) {
#ifndef VEYLO_NO_OKLAB
    if (u_perceptual_gamut == 1) {
        return gamut_map_oklab(rgb);
    }
#endif
    return gamut_clip(rgb, dot(target_luma(), rgb));
}

vec3 gamut_clip(vec3 rgb, float y_in) {
    float y = clamp(y_in, 0.0, 1.0);
    float hi = max(rgb.r, max(rgb.g, rgb.b));
    float lo = min(rgb.r, min(rgb.g, rgb.b));
    float s = 1.0;
    if (hi > 1.0) {
        s = min(s, (1.0 - y) / max(hi - y, 1e-6));
    }
    if (lo < 0.0) {
        s = min(s, y / max(y - lo, 1e-6));
    }
    vec3 mapped = vec3(y) + (rgb - vec3(y)) * clamp(s, 0.0, 1.0);
    return clamp(mapped, 0.0, 1.0);
}

#ifndef VEYLO_NO_HDR
float bt2390_eetf(float e1, float max_lum) {
    float ks = max(1.5 * max_lum - 0.5, 0.0);
    if (e1 <= ks || ks >= 1.0) {
        return e1;
    }
    float t = (e1 - ks) / (1.0 - ks);
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * ks
        + (t3 - 2.0 * t2 + t) * (1.0 - ks)
        + (-2.0 * t3 + 3.0 * t2) * max_lum;
}

// Monotonic Hermite spline in absolute PQ: 1:1 below the knee, then a
// cubic from (knee, knee) with slope 1 to (src, dst) with slope
// SPLINE_END_BETA * secant (mirrors shader.wgsl).
float spline_pq(float x, float src, float dst) {
    if (src <= dst) {
        return x;
    }
    float k = max((SPLINE_KNEE_ALPHA * dst - src) / (SPLINE_KNEE_ALPHA - 1.0), 0.0);
    if (x <= k) {
        return x;
    }
    float w = src - k;
    float t = clamp((x - k) / w, 0.0, 1.0);
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * k
        + (t3 - 2.0 * t2 + t) * w
        + (-2.0 * t3 + 3.0 * t2) * dst
        + (t3 - t2) * SPLINE_END_BETA * (dst - k);
}

// Hable / Uncharted 2 filmic curve.
float hable(float x) {
    const float A = 0.15;
    const float B = 0.50;
    const float C = 0.10;
    const float D = 0.20;
    const float E = 0.02;
    const float F = 0.30;
    return (x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F) - E / F;
}

// The PQ-domain tone curves (spline, BT.2390 EETF per u_hdr_mode) from PQ
// signal to PQ signal, for the source peak and white in u_tone_pq: at most
// the white's PQ, the cap tone_curve applies in linear light.
float tone_pq(float x) {
    // Never 0 (the CPU sends the PQ of at least 1 nit): guarded anyway,
    // as 0 / 0 would be NaN.
    float src_pq = max(u_tone_pq.x, 1e-6);
    float dst_pq = u_tone_pq.y;
    if (u_hdr_mode == HDR_SPLINE) {
        return min(spline_pq(min(x, src_pq), src_pq, dst_pq), dst_pq);
    }
    float e1 = min(x / src_pq, 1.0);
    return min(bt2390_eetf(e1, dst_pq / src_pq) * src_pq, dst_pq);
}

// The tone curve (BT.2390 EETF, spline, Hable or extended Reinhard per
// u_hdr_mode): luminance in nits -> linear output relative to the target
// white, in [0, 1].
float tone_curve(float y_in, float ref_white, float peak) {
    if (u_hdr_mode == HDR_HABLE) {
        float white = hable(peak / ref_white * HABLE_EXPOSURE);
        return min(hable(y_in / ref_white * HABLE_EXPOSURE) / max(white, 1e-6), 1.0);
    }
    if (u_hdr_mode == HDR_REINHARD) {
        float l = y_in / ref_white;
        float lw = peak / ref_white;
        return min(l * (1.0 + l / (lw * lw)) / (1.0 + l), 1.0);
    }
    float x = pq_inverse_eotf(y_in / PQ_MAX_NITS);
    return min(pq_eotf(tone_pq(x)) * PQ_MAX_NITS / ref_white, 1.0);
}

// The tone curve from PQ signal to PQ signal (output in absolute nits).
float tone_curve_pq(float x, float ref_white, float peak) {
    float y = tone_curve(pq_eotf(x) * PQ_MAX_NITS, ref_white, peak);
    return pq_inverse_eotf(y * ref_white / PQ_MAX_NITS);
}
#endif

// Picture UV of the fragment being shaded, for the luminance grid.
vec2 g_pic_uv = vec2(0.5);

#ifndef VEYLO_NO_HDR
// Tone curve on luminance, in the source primaries (`weights` are their
// luma coefficients), so saturated BT.2020 colours never feed negative
// BT.709 components into the luminance. With u_contrast_recovery, the
// local detail of the PQ luminance against the frame's low-pass grid is
// added back in proportion to how much the curve compressed it there
// (1 - local slope): highlight texture (clouds, speculars) comes back,
// flat areas and the uncompressed range are untouched. Beside something
// dark (a letterbox bar, a silhouette) the grid says little of an area:
// more than DETAIL_MAX is no texture and would be a glow. Returns linear
// light relative to the target white (u_ref_white nits), still in the
// source primaries and not yet gamut-mapped.
float detail(float x, float low_pq) {
    return clamp(x - low_pq, -DETAIL_MAX, DETAIL_MAX);
}

vec3 tone_map(vec3 nits, vec3 weights) {
    float ref_white = max(u_ref_white, 1.0);
    float peak = max(u_peak, ref_white);
    float y_in = dot(weights, nits);
    if (y_in <= 1e-6) {
        return vec3(0.0);
    }
    float y_out;
    if (u_hdr_mode != HDR_HABLE && u_hdr_mode != HDR_REINHARD) {
        // PQ-domain curve: two pow pairs in all, the slope for contrast
        // recovery straight from the curve (no PQ round trips).
        float x = pq_inverse_eotf(y_in / PQ_MAX_NITS);
        float out_pq = tone_pq(x);
#ifndef VEYLO_NO_CONTRAST
        if (u_contrast_recovery > 0.0) {
            vec4 grid = textureLod(u_luma_low, g_pic_uv, 0.0);
            float low_pq = grid.r + grid.b / 255.0;
            float xa = max(x - SLOPE_STEP, 0.0);
            float xb = min(x + SLOPE_STEP, 1.0);
            float slope = (tone_pq(xb) - tone_pq(xa)) / max(xb - xa, 1e-4);
            out_pq = clamp(
                out_pq + u_contrast_recovery * clamp(1.0 - slope, 0.0, 1.0) * detail(x, low_pq),
                0.0,
                1.0);
        }
#endif
        y_out = clamp(pq_eotf(out_pq) * PQ_MAX_NITS / ref_white, 0.0, 1.0);
    } else {
        // Hable / Reinhard work in linear light.
        y_out = tone_curve(y_in, ref_white, peak);
#ifndef VEYLO_NO_CONTRAST
        if (u_contrast_recovery > 0.0) {
            vec4 grid = textureLod(u_luma_low, g_pic_uv, 0.0);
            float low_pq = grid.r + grid.b / 255.0;
            float x = pq_inverse_eotf(y_in / PQ_MAX_NITS);
            float xa = max(x - SLOPE_STEP, 0.0);
            float xb = min(x + SLOPE_STEP, 1.0);
            float slope = (tone_curve_pq(xb, ref_white, peak) - tone_curve_pq(xa, ref_white, peak))
                / max(xb - xa, 1e-4);
            float out_pq = pq_inverse_eotf(y_out * ref_white / PQ_MAX_NITS)
                + u_contrast_recovery * clamp(1.0 - slope, 0.0, 1.0) * detail(x, low_pq);
            y_out = clamp(pq_eotf(clamp(out_pq, 0.0, 1.0)) * PQ_MAX_NITS / ref_white, 0.0, 1.0);
        }
#endif
    }
    vec3 rgb = nits * (y_out / y_in);
    float desat = HIGHLIGHT_DESAT * clamp(1.0 - ref_white / y_in, 0.0, 1.0);
    return mix(rgb, vec3(y_out), desat);
}
#endif

vec3 srgb_oetf(vec3 c) {
    vec3 lo = c * 12.92;
    vec3 hi = 1.055 * spow(max(c, vec3(0.0031308)), vec3(1.0 / 2.4)) - 0.055;
    return mix(hi, lo, vec3(lessThanEqual(c, vec3(0.0031308))));
}

vec3 srgb_eotf(vec3 c) {
    vec3 lo = c / 12.92;
    vec3 hi = spow((max(c, vec3(0.04045)) + 0.055) / 1.055, vec3(2.4));
    return mix(hi, lo, vec3(lessThanEqual(c, vec3(0.04045))));
}

vec3 to_display(vec3 rgb) {
#ifndef VEYLO_NO_HDR
    // Dolby Vision IPT-PQ-c2 is always PQ.
    if (u_transfer == TRANSFER_PQ || u_transfer == TRANSFER_HLG || u_color_space == CS_DV_IPT) {
        if (u_hdr_mode == HDR_PASSTHROUGH) {
            if (u_color_space == CS_DV_IPT) {
                // Native HDR output wants BT.2020 PQ, not L'M'S'.
                vec3 l = clamp(signal_to_nits(rgb, CS_DV_IPT) / PQ_MAX_NITS, 0.0, 1.0);
                return vec3(pq_inverse_eotf(l.r), pq_inverse_eotf(l.g), pq_inverse_eotf(l.b));
            }
            // Native HDR output: the PQ / HLG signal goes out as is.
            return rgb;
        }
        vec3 nits = signal_to_nits(rgb, u_color_space);
        vec3 lin = tone_map(nits, luma_weights(u_color_space));
        return srgb_oetf(map_gamut(to_target_primaries(lin, u_color_space)));
    }
#endif
    if (u_color_space == CS_BT2020) {
        vec3 lin = to_target_primaries(spow(rgb, vec3(2.4)), CS_BT2020);
        return spow(map_gamut(lin), vec3(1.0 / 2.4));
    }
    if (u_output_gamut == GAMUT_P3) {
        // SDR BT.709 / BT.601 on a P3 surface: re-express in P3 so it is
        // not stretched to the wider primaries (BT.709 fits inside P3).
        vec3 lin = bt709_to_display_p3(spow(rgb, vec3(2.4)));
        return spow(min(lin, 1.0), vec3(1.0 / 2.4));
    }
    return rgb;
}

// Interleaved gradient noise (Jimenez 2014): cheap, well spread, no texture.
float ign(vec2 p) {
    return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
}

// Triangular-PDF dither of +-1 LSB of the target (u_dither_lsb: 8 or 10
// bits; none on a float target), so 10-bit and tone-mapped gradients do
// not band: on average a level comes out as itself. One well spread sample
// in [0, 1) makes it (two of the same noise are not independent). Black and
// white (letterbox, clipped highlights) are left alone, also when rounding
// left them a hair inside, so solid fields stay exact.
const float DITHER_EDGE = 1.0 / 4096.0;
vec3 dither(vec3 c) {
    float u = 2.0 * ign(gl_FragCoord.xy) - 1.0;
    float d = sign(u) * (1.0 - ssqrt(1.0 - abs(u))) * u_dither_lsb;
    vec3 inside = vec3(greaterThan(c, vec3(DITHER_EDGE)))
        * vec3(lessThan(c, vec3(1.0 - DITHER_EDGE)));
    return clamp(c + d * inside, 0.0, 1.0);
}

// Brightness, contrast (around mid-grey), Rec.709 saturation and gamma on
// display-referred RGB; exactly the input when all four are neutral.
vec3 picture_adjust(vec3 rgb) {
    if (u_bcsg == vec4(0.0, 1.0, 1.0, 1.0)) {
        return rgb;
    }
    vec3 c = (rgb - 0.5) * u_bcsg.y + 0.5 + u_bcsg.x;
    c = mix(vec3(dot(c, LUMA_709)), c, u_bcsg.z);
    c = spow0(c, vec3(1.0 / max(u_bcsg.w, 1e-3)));
    return clamp(c, 0.0, 1.0);
}

#ifndef VEYLO_EXTERNAL
// A 16-bit sample uploaded as two unorm bytes (low, high), as R16 unorm
// would return it (v / 65535). Exact for unfiltered texels only: see
// VEYLO_BYTE_SPLIT below, which byte-split P010 always draws with.
float u16_of_bytes(vec2 lo_hi) {
    return dot(lo_hi, vec2(255.0, 65280.0)) / 65535.0;
}

#ifdef VEYLO_BYTE_SPLIT
// Byte-split P010 (FORMAT_P010_RG8: no 16-bit textures, e.g. PowerVR)
// never lets the hardware filter its byte planes. Joining (low, high)
// after filtering is linear only if both bytes are filtered with the same
// exact weights; GPUs that filter UNORM8 with low-precision weights or
// round the filtered result to 8 bits err on the high byte, and the join
// multiplies that error by 256: saturated red / green / white runs along
// every edge where the high byte changes. So the planes are GL_NEAREST
// and read with texelFetch only; each texel is joined to its exact 16-bit
// value first, and every filter (the bilinear taps here, which also feed
// chroma siting, deband / sharpen and the luminance analysis, and
// catmull_rom16) runs on joined values in highp. The taps return what an
// R16 / RG16 tap returns (v / 65535 in .r / .rg).

// The 16-bit value of a texel's (low, high) unorm bytes, each rounded back
// to its integer first, so no conversion error in the fetch is amplified.
float joined16(vec2 lo_hi) {
    vec2 b = floor(lo_hi * 255.0 + 0.5);
    return (b.x + 256.0 * b.y) / 65535.0;
}

float luma_texel(ivec2 p) {
    return joined16(texelFetch(y_tex, p, 0).rg);
}

vec2 chroma_texel(ivec2 p) {
    vec4 t = texelFetch(uv_tex, p, 0);
    return vec2(joined16(t.rg), joined16(t.ba));
}

// GL_LINEAR + GL_CLAMP_TO_EDGE done in the shader: 4 texelFetch, weighted
// in full precision. `last` is the plane's last texel; `pos` the tap in
// texel units minus 0.5, so floor(pos) is the top-left texel.
void bilinear_cell(vec2 p, ivec2 last, out ivec2 a, out ivec2 b, out vec2 f) {
    vec2 pos = p * vec2(last + 1) - 0.5;
    vec2 base = floor(pos);
    f = pos - base;
    a = clamp(ivec2(base), ivec2(0), last);
    b = clamp(ivec2(base) + 1, ivec2(0), last);
}

float luma_bilinear(vec2 p) {
    ivec2 a;
    ivec2 b;
    vec2 f;
    bilinear_cell(p, textureSize(y_tex, 0) - 1, a, b, f);
    return mix(
        mix(luma_texel(a), luma_texel(ivec2(b.x, a.y)), f.x),
        mix(luma_texel(ivec2(a.x, b.y)), luma_texel(b), f.x),
        f.y);
}

vec2 chroma_bilinear(vec2 p) {
    ivec2 a;
    ivec2 b;
    vec2 f;
    bilinear_cell(p, textureSize(uv_tex, 0) - 1, a, b, f);
    return mix(
        mix(chroma_texel(a), chroma_texel(ivec2(b.x, a.y)), f.x),
        mix(chroma_texel(ivec2(a.x, b.y)), chroma_texel(b), f.x),
        f.y);
}
#endif

// Luma of a luma-plane texel (or bilinear / bicubic tap), whatever the
// plane format.
float plane_luma(vec4 t) {
#ifdef VEYLO_BYTE_SPLIT
    return t.r;
#else
    return u_format == FORMAT_P010_RG8 ? u16_of_bytes(t.rg) : t.r;
#endif
}

// Cb / Cr of a chroma-plane texel, whatever the plane format.
vec2 plane_chroma(vec4 t) {
#ifdef VEYLO_BYTE_SPLIT
    return t.rg;
#else
    return u_format == FORMAT_P010_RG8 ? vec2(u16_of_bytes(t.rg), u16_of_bytes(t.ba)) : t.rg;
#endif
}
#endif

#ifndef VEYLO_NO_ENHANCE
// Luma (or RGBA / driver-converted RGB brought to Rec.709 luma) at texture
// coordinate `p`, clamped to the visible picture.
float luma_at(vec2 p) {
#ifdef VEYLO_EXTERNAL
    return dot(texture(ext_tex, clamp(p, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb, LUMA_709);
#else
    vec4 t = LUMA_TAP(clamp(p, u_luma_bounds.xy, u_luma_bounds.zw));
    return u_format == FORMAT_RGBA ? dot(t.rgb, LUMA_709) : plane_luma(t);
#endif
}

// Change to the luma `y` sampled at `p` from debanding, then Contrast
// Adaptive Sharpening. Both read the source picture's luma, so they cost a
// few taps and run before Y'CbCr -> R'G'B' and tone mapping.
float luma_delta(float y, vec2 p) {
    vec2 texel = u_texel;
    float delta = 0.0;
    if (u_deband > 0.001) {
        // Four taps on a cross rotated per pixel by interleaved gradient
        // noise, so the averaging pattern never shows as a structure.
        float angle = ign(gl_FragCoord.xy) * 6.2831853;
        vec2 dir = vec2(cos(angle), sin(angle)) * mix(2.0, 14.0, u_deband);
        vec2 perp = vec2(-dir.y, dir.x);
        vec4 n = vec4(
            luma_at(p + dir * texel),
            luma_at(p - dir * texel),
            luma_at(p + perp * texel),
            luma_at(p - perp * texel));
        vec4 diff = abs(n - vec4(y));
        float m = max(max(diff.x, diff.y), max(diff.z, diff.w));
        // Only nearly flat areas: real edges and texture are left alone.
        float w = u_deband * (1.0 - smoothstep(0.5 * DEBAND_THRESHOLD, DEBAND_THRESHOLD, m));
        delta += (dot(n, vec4(0.25)) - y) * w;
    }
    if (u_sharpness > 0.001) {
        float n = luma_at(p - vec2(0.0, texel.y));
        float s = luma_at(p + vec2(0.0, texel.y));
        float e = luma_at(p + vec2(texel.x, 0.0));
        float w = luma_at(p - vec2(texel.x, 0.0));
        float mn = min(y, min(min(n, s), min(e, w)));
        float mx = max(y, max(max(n, s), max(e, w)));
        // AMD FidelityFX CAS: the amount follows the headroom left before
        // black / white relative to the local maximum, so hard edges and
        // near-clipped areas get little sharpening (no halos).
        float amp = ssqrt(clamp(min(mn, 1.0 - mx) / max(mx, 1e-4), 0.0, 1.0));
        float weight = -amp / mix(8.0, 5.0, u_sharpness);
        float sharp = (y + weight * (n + s + e + w)) / (1.0 + 4.0 * weight);
        delta += sharp - y;
    }
    return delta;
}
#endif

#if !defined(VEYLO_EXTERNAL) && !defined(VEYLO_NO_HQ)
#ifdef VEYLO_BYTE_SPLIT
// One row of catmull_rom16: four joined luma texels on row `y` (column
// indices `xs`) weighted by `wx`.
float catmull_row(ivec4 xs, int y, vec4 wx) {
    return dot(
        vec4(
            luma_texel(ivec2(xs.x, y)),
            luma_texel(ivec2(xs.y, y)),
            luma_texel(ivec2(xs.z, y)),
            luma_texel(ivec2(xs.w, y))),
        wx);
}

// Catmull-Rom bicubic of byte-split luma: the plain 16-tap kernel on
// joined texels (texelFetch; catmull_rom9's shared middle taps would need
// hardware filtering, and in the shader each costs 4 fetches anyway). The
// taps are clamped to the visible texels (u_luma_bounds holds their
// centres), as catmull_rom9's are. Same weights, same result.
vec4 catmull_rom16(vec2 uv, vec2 size) {
    vec2 sample_pos = uv * size;
    vec2 base = floor(sample_pos - 0.5);
    vec2 f = sample_pos - (base + 0.5);
    vec2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    vec2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    vec2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    vec2 w3 = f * f * (-0.5 + 0.5 * f);
    ivec2 lo = ivec2(floor(u_luma_bounds.xy * size));
    ivec2 hi = ivec2(floor(u_luma_bounds.zw * size));
    ivec2 i1 = ivec2(base);
    ivec4 xs = clamp(ivec4(i1.x - 1, i1.x, i1.x + 1, i1.x + 2), ivec4(lo.x), ivec4(hi.x));
    ivec4 ys = clamp(ivec4(i1.y - 1, i1.y, i1.y + 1, i1.y + 2), ivec4(lo.y), ivec4(hi.y));
    vec4 wx = vec4(w0.x, w1.x, w2.x, w3.x);
    float sum = catmull_row(xs, ys.x, wx) * w0.y
        + catmull_row(xs, ys.y, wx) * w1.y
        + catmull_row(xs, ys.z, wx) * w2.y
        + catmull_row(xs, ys.w, wx) * w3.y;
    return vec4(sum, 0.0, 0.0, 1.0);
}
#else
// Catmull-Rom bicubic of the luma plane (or the RGBA picture) from 9 bilinear
// taps: on each axis the two middle taps of the 4-tap kernel share one
// bilinear fetch placed at w2 / (w1 + w2), so the 16-texel footprint costs
// 9 fetches with exactly the 16-tap result. Every tap is clamped to the
// visible texel centres (u_luma_bounds), so coded padding rows (1920x1088)
// and the texture edge never ring or bleed into the picture: a clamped
// bilinear tap reads the edge texel, as a clamp-to-edge 16-tap filter would.
// Unclamped: the caller clamps the result (after plane_luma).
vec4 catmull_rom9(vec2 uv, vec2 size) {
    vec2 sample_pos = uv * size;
    vec2 tex_pos1 = floor(sample_pos - 0.5) + 0.5;
    vec2 f = sample_pos - tex_pos1;
    vec2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    vec2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    vec2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    vec2 w3 = f * f * (-0.5 + 0.5 * f);
    // w0 and w3 are never positive on [0, 1], so w12 >= 1.
    vec2 w12 = w1 + w2;
    vec2 inv = 1.0 / size;
    vec2 lo = u_luma_bounds.xy;
    vec2 hi = u_luma_bounds.zw;
    vec2 t0 = clamp((tex_pos1 - 1.0) * inv, lo, hi);
    vec2 t3 = clamp((tex_pos1 + 2.0) * inv, lo, hi);
    vec2 t12 = clamp((tex_pos1 + w2 / w12) * inv, lo, hi);
    vec4 sum =
        (LUMA_TAP(vec2(t0.x, t0.y)) * w0.x
            + LUMA_TAP(vec2(t12.x, t0.y)) * w12.x
            + LUMA_TAP(vec2(t3.x, t0.y)) * w3.x) * w0.y
        + (LUMA_TAP(vec2(t0.x, t12.y)) * w0.x
            + LUMA_TAP(vec2(t12.x, t12.y)) * w12.x
            + LUMA_TAP(vec2(t3.x, t12.y)) * w3.x) * w12.y
        + (LUMA_TAP(vec2(t0.x, t3.y)) * w0.x
            + LUMA_TAP(vec2(t12.x, t3.y)) * w12.x
            + LUMA_TAP(vec2(t3.x, t3.y)) * w3.x) * w3.y;
    return sum;
}
#endif
#endif

#ifndef VEYLO_NO_FIELD
// Field "bob" for interlaced pictures: the two rows of the kept field
// (u_field.x) around texture V coordinate `v` in a plane of `rows` rows,
// as V coordinates of their texel centres, plus the blend weight; rows
// stay inside `vb` (the plane's first / last visible texel centres).
// Taps at row centres filter horizontally only, so the other field never
// leaks in, at any scale.
vec3 field_rows(float v, float rows, vec2 vb) {
    float parity = u_field.x - 1.0;
    float first = floor(vb.x * rows);
    float last = floor(vb.y * rows);
    // Step inward to the nearest rows of the field's parity (row parity
    // is x - 2 floor(x / 2), 0 or 1 like `parity`).
    first += abs(parity - (first - 2.0 * floor(first * 0.5)));
    last = max(last - abs(parity - (last - 2.0 * floor(last * 0.5))), first);
    float fy = (v * rows - 0.5 - parity) * 0.5;
    float r0 = floor(fy);
    float a = clamp(2.0 * r0 + parity, first, last);
    float b = clamp(2.0 * r0 + parity + 2.0, first, last);
    return vec3((a + 0.5) / rows, (b + 0.5) / rows, fy - r0);
}
#define FIELD_ON (u_field.x > 0.5)
#else
#define FIELD_ON false
#endif

// Display UV -> coded picture UV for a clockwise rotation of `rot` quarter
// turns (mirrors `render::rotate_display_uv`).
vec2 rotate_uv(vec2 uv, int rot) {
    if (rot == 1) {
        return vec2(uv.y, 1.0 - uv.x);
    }
    if (rot == 2) {
        return vec2(1.0 - uv.x, 1.0 - uv.y);
    }
    if (rot == 3) {
        return vec2(1.0 - uv.y, uv.x);
    }
    return uv;
}

#ifdef VEYLO_ANALYSIS
// Plain bilinear R'G'B' of the picture at texture coordinate `tex_uv`.
vec3 analysis_rgb(vec2 tex_uv) {
#ifdef VEYLO_EXTERNAL
    return texture(ext_tex, clamp(tex_uv, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb;
#else
    float y = plane_luma(LUMA_TAP(clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw)));
    vec2 c = plane_chroma(CHROMA_TAP(clamp(tex_uv, u_chroma_bounds.xy, u_chroma_bounds.zw)));
    if (u_format == FORMAT_P010 || u_format == FORMAT_P010_RG8) {
        return p010_to_rgb(vec3(y, c) * P010_SCALE, u_color_space);
    }
    return ycbcr8_to_rgb(vec3(y, c), u_color_space);
#endif
}

// Luminance analysis: one texel per tile of the coded picture (row 0 =
// top), 4x4 samples each. Writes the tile's mean PQ luminance split over
// R (high byte) and B (low byte) and its maximum, rounded up, in G.
void main() {
    vec2 cell = 1.0 / u_analysis_size;
    vec3 weights = luma_weights(u_color_space);
    float sum = 0.0;
    float mx = 0.0;
    for (int j = 0; j < 4; j++) {
        for (int i = 0; i < 4; i++) {
            vec2 p = v_uv + (vec2(float(i), float(j)) - 1.5) * 0.25 * cell;
            vec3 rgb = analysis_rgb(p * u_crop + u_crop_offset);
            vec3 nits = signal_to_nits(rgb, u_color_space);
            float pq = pq_inverse_eotf(max(dot(weights, nits), 0.0) / PQ_MAX_NITS);
            sum += pq;
            mx = max(mx, pq);
        }
    }
    float avg = sum / 16.0;
    float hi = floor(avg * 255.0) / 255.0;
    frag_color = vec4(finite01(vec3(hi, ceil(mx * 255.0 - 0.01) / 255.0, (avg - hi) * 255.0)), 1.0);
}
#else
void main() {
    // Rotation keeps the unit square, so the letterbox test below holds
    // on the rotated UV.
    vec2 uv = rotate_uv(v_uv, u_rotation);
    g_pic_uv = uv;
    // Crop the coded surface to the visible picture; clamping to the last
    // visible texel centres keeps padding rows out of the bilinear filter.
    vec2 tex_uv = uv * u_crop + u_crop_offset;
    // Source texels per output pixel, taken before any branch so the
    // derivatives are well defined.
    vec2 along_x = dFdx(tex_uv);
    vec2 along_y = dFdy(tex_uv);
    vec2 footprint = (abs(along_x) + abs(along_y)) / u_texel;
    // Drawn at less than half its size, one bilinear tap reads a part of
    // the picture only (one texel in nine at a third): four of them, a
    // quarter of a pixel around, read it all down to a quarter of its size.
    bool minified = any(greaterThan(footprint, vec2(2.05)));
    vec2 tap_a = 0.25 * (along_x + along_y);
    vec2 tap_b = 0.25 * (along_x - along_y);
#if !defined(VEYLO_EXTERNAL) && !defined(VEYLO_NO_HQ)
    // Bicubic only when high-quality scaling is on, the picture is enlarged
    // on at least one axis and the texture is big enough for a 4x4
    // footprint. 1:1 stays bilinear (exact at texel centres), and so does
    // downscaling: Catmull-Rom is an interpolator, sharper than bilinear
    // only between source texels, and its 9 fetches over a 4K surface cost
    // bandwidth for no gain there.
    vec2 luma_size = LUMA_SIZE;
    bool upscaling = any(lessThan(footprint, vec2(0.99)));
    bool bicubic = u_hq == 1 && upscaling && all(greaterThanEqual(luma_size, vec2(4.0)))
        && !FIELD_ON;
#endif
#ifndef VEYLO_NO_ENHANCE
    bool enhance = u_sharpness > 0.001 || u_deband > 0.001;
#endif
#ifdef VEYLO_EXTERNAL
    vec2 ext_uv = clamp(tex_uv, u_chroma_bounds.xy, u_chroma_bounds.zw);
    vec3 rgb = texture(ext_tex, ext_uv).rgb;
    if (minified) {
        rgb = 0.25 * (texture(ext_tex, clamp(tex_uv + tap_a, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb
            + texture(ext_tex, clamp(tex_uv - tap_a, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb
            + texture(ext_tex, clamp(tex_uv + tap_b, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb
            + texture(ext_tex, clamp(tex_uv - tap_b, u_chroma_bounds.xy, u_chroma_bounds.zw)).rgb);
    }
#ifndef VEYLO_NO_FIELD
    if (FIELD_ON) {
        vec3 f = field_rows(ext_uv.y, u_field.y, u_chroma_bounds.yw);
        rgb = mix(texture(ext_tex, vec2(ext_uv.x, f.x)).rgb,
                  texture(ext_tex, vec2(ext_uv.x, f.y)).rgb, f.z);
    }
#endif
#ifndef VEYLO_NO_ENHANCE
    if (enhance) {
        rgb = clamp(rgb + luma_delta(dot(rgb, LUMA_709), tex_uv), 0.0, 1.0);
    }
#endif
#else
    // Luma, or the RGBA picture: bicubic or bilinear (or one field).
    vec2 luma_uv = clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw);
#ifdef VEYLO_NO_HQ
    vec4 base = LUMA_TAP(luma_uv);
#else
    vec4 base = bicubic
#ifdef VEYLO_BYTE_SPLIT
        ? catmull_rom16(tex_uv, luma_size)
#else
        ? catmull_rom9(tex_uv, luma_size)
#endif
        : LUMA_TAP(luma_uv);
#endif
    if (minified) {
        base = 0.25 * (LUMA_TAP(clamp(tex_uv + tap_a, u_luma_bounds.xy, u_luma_bounds.zw))
            + LUMA_TAP(clamp(tex_uv - tap_a, u_luma_bounds.xy, u_luma_bounds.zw))
            + LUMA_TAP(clamp(tex_uv + tap_b, u_luma_bounds.xy, u_luma_bounds.zw))
            + LUMA_TAP(clamp(tex_uv - tap_b, u_luma_bounds.xy, u_luma_bounds.zw)));
    }
#ifndef VEYLO_NO_FIELD
    if (FIELD_ON) {
        vec3 f = field_rows(luma_uv.y, u_field.y, u_luma_bounds.yw);
        base = mix(LUMA_TAP(vec2(luma_uv.x, f.x)), LUMA_TAP(vec2(luma_uv.x, f.y)), f.z);
    }
#endif
    vec3 rgb;
    if (u_format == FORMAT_RGBA) {
        // CPU RGBA8 pictures (one plane in y_tex) are shown as is. The
        // bicubic kernel overshoots at hard edges: keep it in range.
        rgb = clamp(base.rgb, 0.0, 1.0);
#ifndef VEYLO_NO_ENHANCE
        if (enhance) {
            rgb = clamp(rgb + luma_delta(dot(rgb, LUMA_709), tex_uv), 0.0, 1.0);
        }
#endif
    } else {
        float y = clamp(plane_luma(base), 0.0, 1.0);
#ifndef VEYLO_NO_ENHANCE
        if (enhance) {
            y = clamp(y + luma_delta(y, tex_uv), 0.0, 1.0);
        }
#endif
        // 4:2:0 chroma sits where the stream says: type 0 (MPEG-2, H.264,
        // HEVC default) is co-sited with the left luma column and centred
        // vertically, a quarter chroma texel right of the centred position;
        // u_chroma_shift carries the offset for every type.
        vec2 chroma_uv = clamp(tex_uv + u_chroma_shift / CHROMA_SIZE,
                               u_chroma_bounds.xy, u_chroma_bounds.zw);
#ifdef VEYLO_NO_FIELD
        vec2 c = plane_chroma(CHROMA_TAP(chroma_uv));
#else
        vec2 c;
        if (FIELD_ON) {
            vec3 f = field_rows(chroma_uv.y, u_field.z, u_chroma_bounds.yw);
            c = plane_chroma(mix(CHROMA_TAP(vec2(chroma_uv.x, f.x)),
                                 CHROMA_TAP(vec2(chroma_uv.x, f.y)), f.z));
        } else {
            c = plane_chroma(CHROMA_TAP(chroma_uv));
        }
#endif
        if (u_format == FORMAT_P010 || u_format == FORMAT_P010_RG8) {
            rgb = p010_to_rgb(vec3(y, c) * P010_SCALE, u_color_space);
        } else {
            rgb = ycbcr8_to_rgb(vec3(y, c), u_color_space);
        }
    }
#endif
    if (any(lessThan(uv, vec2(0.0))) || any(greaterThan(uv, vec2(1.0)))) {
        frag_color = vec4(0.0, 0.0, 0.0, 1.0);
        return;
    }
#ifndef VEYLO_EXTERNAL
    if (u_format == FORMAT_RGBA) {
        if (u_output_gamut == GAMUT_P3) {
            // sRGB pictures on a P3 surface.
            rgb = srgb_oetf(clamp(bt709_to_display_p3(srgb_eotf(rgb)), 0.0, 1.0));
        }
        if (u_bcsg != vec4(0.0, 1.0, 1.0, 1.0)) {
            rgb = dither(finite01(picture_adjust(rgb)));
        }
        frag_color = vec4(finite01(rgb), 1.0);
        return;
    }
#endif
    // NaN scrubbed before the dither (its clamp would pass a NaN on).
    frag_color = vec4(dither(finite01(picture_adjust(to_display(rgb)))), 1.0);
}
#endif
"#;

/// How a program samples the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Sampler {
    /// Luma and chroma planes as `sampler2D`s (two-plane DMA-BUFs, CPU
    /// frames); the shader converts Y'CbCr -> R'G'B'.
    Planes,
    /// One `samplerExternalOES` image the driver converts to R'G'B'
    /// (`VEYLO_EXTERNAL`).
    External,
    /// One external image sampled as raw Y'CbCr through
    /// `__samplerExternal2DY2YEXT` (`GL_EXT_YUV_target`,
    /// `VEYLO_YUV_TARGET`); the shader converts, as for planes.
    Yuv,
}

impl From<bool> for Sampler {
    /// `true`: the driver-converted external image.
    fn from(external: bool) -> Self {
        if external {
            Self::External
        } else {
            Self::Planes
        }
    }
}

impl Sampler {
    /// An external image (`GL_TEXTURE_EXTERNAL_OES`, GLES only).
    fn external_image(self) -> bool {
        self != Self::Planes
    }
}

/// GLSL preamble for the context flavour (GLES 3.00 or desktop 3.30 core).
/// `yuv_extension`: enable `GL_EXT_YUV_target` (the fragment shader of a
/// [`Sampler::Yuv`] program; never its vertex shader, which needs nothing
/// from it).
fn shader_header(gles: bool, sampler: Sampler, yuv_extension: bool) -> String {
    let mut header = String::new();
    if gles {
        header.push_str("#version 300 es\n");
        if sampler.external_image() {
            header.push_str("#extension GL_OES_EGL_image_external_essl3 : require\n");
        }
        if sampler == Sampler::Yuv && yuv_extension {
            header.push_str("#extension GL_EXT_YUV_target : require\n");
        }
        header.push_str("precision highp float;\nprecision highp int;\n");
    } else {
        header.push_str("#version 330 core\n");
    }
    match sampler {
        Sampler::Planes => {}
        Sampler::External => header.push_str("#define VEYLO_EXTERNAL 1\n"),
        Sampler::Yuv => header.push_str("#define VEYLO_YUV_TARGET 1\n"),
    }
    header
}

/// A linked program and its uniform locations.
#[derive(Debug, Default, Clone, Copy)]
struct Program {
    id: GLuint,
    transform: GLint,
    flip_y: GLint,
    format: GLint,
    color_space: GLint,
    transfer: GLint,
    ref_white: GLint,
    peak: GLint,
    tone_pq: GLint,
    crop: GLint,
    crop_offset: GLint,
    luma_bounds: GLint,
    texel: GLint,
    chroma_bounds: GLint,
    chroma_shift: GLint,
    field: GLint,
    hdr_mode: GLint,
    bcsg: GLint,
    sharpness: GLint,
    deband: GLint,
    range: GLint,
    rotation: GLint,
    hq: GLint,
    output_gamut: GLint,
    perceptual_gamut: GLint,
    contrast_recovery: GLint,
    analysis_size: GLint,
    dither_lsb: GLint,
    /// `u_yuv_size` ([`Sampler::Yuv`] programs; -1 elsewhere).
    yuv_size: GLint,
    /// `u_dovi`: reshape Dolby Vision with the `DoviReshaping` block on
    /// [`DOVI_BINDING`] (-1 in programs without HDR or without the block).
    dovi: GLint,
}

/// Texture unit of the luminance grid (`u_luma_low`).
const LUMA_UNIT: GLint = 2;
/// Uniform buffer binding point of the Dolby Vision reshaping block
/// (`DoviReshaping`). Away from 0, which a toolkit sharing the context is
/// likelier to use.
const DOVI_BINDING: GLuint = 3;

type PfnGetiv = unsafe extern "C" fn(GLuint, GLenum, *mut GLint);
type PfnInfoLog = unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut GLchar);

unsafe fn info_log(object: GLuint, getiv: PfnGetiv, get_log: PfnInfoLog) -> String {
    let mut len = 0;
    getiv(object, GL_INFO_LOG_LENGTH, &mut len);
    let mut buf = vec![0u8; len.max(1) as usize];
    let mut written = 0;
    get_log(
        object,
        buf.len() as GLsizei,
        &mut written,
        buf.as_mut_ptr().cast(),
    );
    buf.truncate(written.max(0) as usize);
    String::from_utf8_lossy(&buf).trim().to_string()
}

/// Optional stages of [`FRAGMENT_BODY`], as a bit set: a program built
/// without a stage has it compiled out (`VEYLO_NO_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct ShaderFeatures(u8);

impl ShaderFeatures {
    /// PQ / HLG / Dolby Vision decoding and tone mapping (`VEYLO_NO_HDR`).
    const HDR: Self = Self(1);
    /// Catmull-Rom bicubic luma / RGBA (`VEYLO_NO_HQ`).
    const HQ: Self = Self(2);
    /// Debanding and CAS sharpening (`VEYLO_NO_ENHANCE`).
    const ENHANCE: Self = Self(4);
    /// Oklab perceptual gamut mapping (`VEYLO_NO_OKLAB`).
    const OKLAB: Self = Self(8);
    /// Contrast recovery from the luminance grid (`VEYLO_NO_CONTRAST`).
    const CONTRAST: Self = Self(16);
    /// Field deinterlacing of interlaced zero-copy frames (`VEYLO_NO_FIELD`).
    const FIELD: Self = Self(32);
    /// Plain SDR: bilinear Y'CbCr -> R'G'B', picture controls and dither.
    const NONE: Self = Self(0);
    /// The full uber-shader.
    const ALL: Self = Self(63);

    const DEFINES: [(Self, &'static str); 6] = [
        (Self::HDR, "VEYLO_NO_HDR"),
        (Self::HQ, "VEYLO_NO_HQ"),
        (Self::ENHANCE, "VEYLO_NO_ENHANCE"),
        (Self::OKLAB, "VEYLO_NO_OKLAB"),
        (Self::CONTRAST, "VEYLO_NO_CONTRAST"),
        (Self::FIELD, "VEYLO_NO_FIELD"),
    ];

    fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn with(self, other: Self, on: bool) -> Self {
        if on {
            Self(self.0 | other.0)
        } else {
            self
        }
    }

    /// The stages a draw of `spec` with `settings` and the given contrast
    /// recovery strength reaches in the full shader; every other stage is
    /// skipped there by its uniforms and can be compiled out.
    fn for_draw(
        spec: &DrawSpec,
        settings: &VideoRenderSettings,
        sampler: impl Into<Sampler>,
        contrast_recovery: f32,
    ) -> Self {
        let sampler = sampler.into();
        let external = sampler == Sampler::External;
        let enhance = settings.sharpness > 0.001 || settings.deband > 0.001;
        // The driver-converted external path never scales bicubically
        // (raw Y'CbCr samples, like planes, do: on luma).
        let hq = settings.high_quality_scaling && !external;
        if !external && spec.format == FORMAT_RGBA {
            // RGBA returns before the colour pipeline.
            return Self::NONE.with(Self::HQ, hq).with(Self::ENHANCE, enhance);
        }
        let hdr =
            transfer_mode(spec.transfer) != 0 || spec.color_space == ColorSpace::DolbyVisionIpt;
        // map_gamut runs for HDR and for SDR BT.2020 only.
        let oklab = settings.perceptual_gamut && (hdr || spec.color_space == ColorSpace::Bt2020);
        Self::NONE
            .with(Self::HDR, hdr)
            .with(Self::HQ, hq)
            .with(Self::ENHANCE, enhance)
            .with(Self::OKLAB, oklab)
            .with(Self::CONTRAST, hdr && contrast_recovery > 0.0)
            .with(Self::FIELD, spec.field[0] > 0.0)
    }

    /// `#define`s that compile the missing stages out.
    fn defines(self) -> String {
        Self::DEFINES
            .iter()
            .filter(|(f, _)| !self.has(*f))
            .map(|(_, name)| format!("#define {name} 1\n"))
            .collect()
    }
}

/// The per-stream modes a specialised display program compiles in as
/// constants (`VEYLO_SPEC`): plane format, colour space, transfer, HDR
/// mapping, output gamut and range. Each holds the exact value the
/// uniform of the same name gets in [`EglDmaBufRenderer::draw_with`], so a
/// specialised program draws what the uniform one does, with every branch
/// on them folded away by the compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SpecConsts {
    format: GLint,
    color_space: GLint,
    transfer: GLint,
    hdr_mode: GLint,
    output_gamut: GLint,
    range: GLint,
}

impl SpecConsts {
    fn of(spec: &DrawSpec, settings: &VideoRenderSettings) -> Self {
        Self {
            format: spec.format,
            color_space: color_space_mode(spec.color_space) as GLint,
            transfer: transfer_mode(spec.transfer) as GLint,
            hdr_mode: settings.hdr_tone_map.shader_mode(),
            output_gamut: settings.output_gamut.shader_mode(),
            range: color_range_mode(spec.color_range) as GLint,
        }
    }

    /// The `VEYLO_<MODE>` defines. A specialised program must draw bit for
    /// bit what the uniform one does, so for HDR (PQ / HLG, Dolby Vision)
    /// the colour space and transfer stay uniforms: as constants they turn
    /// the matrix and PQ coefficients into immediates the compiler
    /// contracts differently (measured on Mesa AGX: a few pixels one 8-bit
    /// code apart). The other modes only pick code paths, and SDR (where
    /// the HDR stage is compiled out) folds everything.
    fn defines(self) -> String {
        let sdr = self.transfer == 0 && self.color_space != 3;
        [
            ("VEYLO_FORMAT", Some(self.format)),
            ("VEYLO_COLOR_SPACE", sdr.then_some(self.color_space)),
            ("VEYLO_TRANSFER", sdr.then_some(self.transfer)),
            ("VEYLO_HDR_MODE", Some(self.hdr_mode)),
            ("VEYLO_OUTPUT_GAMUT", Some(self.output_gamut)),
            ("VEYLO_RANGE", Some(self.range)),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("#define {name} {}\n", value?)))
        .collect()
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: GLSL put between a fragment shader's header and
    /// [`FRAGMENT_BODY`] for programs built on this thread (e.g. macros that
    /// swap builtins for the naive forms some GPUs use).
    static TEST_FRAGMENT_PRELUDE: std::cell::RefCell<String> =
        const { std::cell::RefCell::new(String::new()) };
}

/// A shader variant: display or luminance-analysis program, its
/// [`Sampler`] (two-plane / CPU, external OES or raw Y'CbCr), its stages
/// and (display programs) optionally the stream's modes as constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ShaderKey {
    sampler: Sampler,
    analysis: bool,
    features: ShaderFeatures,
    spec: Option<SpecConsts>,
    /// Byte-split P010 planes ([`FORMAT_P010_RG8`], [`Sampler::Planes`]
    /// only): `VEYLO_BYTE_SPLIT`, which reads them with `texelFetch` and
    /// filters the joined 16-bit texels in the shader.
    byte_split: bool,
}

impl ShaderKey {
    fn display(sampler: impl Into<Sampler>, features: ShaderFeatures) -> Self {
        Self {
            sampler: sampler.into(),
            analysis: false,
            features,
            spec: None,
            byte_split: false,
        }
    }

    /// The analysis pass decodes HDR and nothing else.
    fn analysis(sampler: impl Into<Sampler>) -> Self {
        Self {
            sampler: sampler.into(),
            analysis: true,
            features: ShaderFeatures::HDR,
            spec: None,
            byte_split: false,
        }
    }

    /// This variant for drawing planes of shader `u_format` `format`: the
    /// byte-split program for byte-split P010 planes, unchanged otherwise.
    fn for_format(self, format: GLint) -> Self {
        Self {
            byte_split: self.sampler == Sampler::Planes && format == FORMAT_P010_RG8,
            ..self
        }
    }

    /// The plain program of its sampler, built at init (which
    /// [`EglDmaBufRenderer::variant`] hands out as it is).
    fn is_base(self) -> bool {
        !self.analysis
            && self.features == ShaderFeatures::NONE
            && self.spec.is_none()
            && !self.byte_split
    }

    /// This display variant with the stream's modes compiled in.
    fn specialised(self, spec: SpecConsts) -> Self {
        Self {
            spec: Some(spec),
            ..self
        }
    }

    /// Full GLSL source of the fragment shader for a context flavour.
    fn fragment_source(self, gles: bool) -> String {
        #[cfg(test)]
        let prelude = TEST_FRAGMENT_PRELUDE.with(|p| p.borrow().clone());
        #[cfg(not(test))]
        let prelude = "";
        format!("{}{prelude}{FRAGMENT_BODY}", self.header(gles))
    }

    fn header(self, gles: bool) -> String {
        self.header_with(gles, true)
    }

    /// The vertex shader's preamble: the fragment one without
    /// `GL_EXT_YUV_target` (identical for every other sampler).
    fn vertex_header(self, gles: bool) -> String {
        self.header_with(gles, false)
    }

    fn header_with(self, gles: bool, yuv_extension: bool) -> String {
        let mut header = shader_header(gles, self.sampler, yuv_extension);
        if self.analysis {
            header.push_str("#define VEYLO_ANALYSIS 1\n");
        }
        if self.byte_split {
            header.push_str("#define VEYLO_BYTE_SPLIT 1\n");
        }
        header.push_str(&self.features.defines());
        if let Some(spec) = self.spec {
            header.push_str(&spec.defines());
        }
        header
    }
}

/// A program whose shaders were handed to the compiler and linked, not
/// checked yet. With `GL_KHR_parallel_shader_compile` the driver compiles
/// and links it on its own threads meanwhile; [`finish_program`] waits for
/// the result (at once when [`program_ready`] said so).
#[derive(Debug)]
struct PendingProgram {
    id: GLuint,
    vs: GLuint,
    fs: GLuint,
    sampler: Sampler,
}

impl PendingProgram {
    /// Deletes the program and its shaders unchecked (a build nobody
    /// waits for any more).
    fn discard(self, gl: &GlApi) {
        unsafe {
            (gl.delete_shader)(self.vs);
            (gl.delete_shader)(self.fs);
            (gl.delete_program)(self.id);
        }
    }
}

/// Creates one shader of `kind` from `source` and starts its compile
/// (status not read).
fn start_shader(gl: &GlApi, kind: GLenum, source: &str) -> Result<GLuint> {
    unsafe {
        let shader = (gl.create_shader)(kind);
        if shader == 0 {
            return Err(render_err("glCreateShader failed"));
        }
        let ptr = source.as_ptr().cast::<GLchar>();
        let len = source.len() as GLint;
        (gl.shader_source)(shader, 1, &ptr, &len);
        (gl.compile_shader)(shader);
        Ok(shader)
    }
}

/// Starts compiling and linking the program of shader variant `key`
/// without reading any status back, so several builds (or the frames
/// drawn meanwhile) overlap the driver's compile threads.
fn start_program(gl: &GlApi, gles: bool, key: ShaderKey) -> Result<PendingProgram> {
    let header = key.vertex_header(gles);
    let vs = start_shader(gl, GL_VERTEX_SHADER, &format!("{header}{VERTEX_BODY}"))?;
    let fs = match start_shader(gl, GL_FRAGMENT_SHADER, &key.fragment_source(gles)) {
        Ok(fs) => fs,
        Err(e) => {
            unsafe { (gl.delete_shader)(vs) };
            return Err(e);
        }
    };
    unsafe {
        let id = (gl.create_program)();
        if id == 0 {
            (gl.delete_shader)(vs);
            (gl.delete_shader)(fs);
            return Err(render_err("glCreateProgram failed"));
        }
        (gl.attach_shader)(id, vs);
        (gl.attach_shader)(id, fs);
        (gl.link_program)(id);
        Ok(PendingProgram {
            id,
            vs,
            fs,
            sampler: key.sampler,
        })
    }
}

/// Whether the driver finished compiling and linking `pending` (needs
/// `GL_KHR_parallel_shader_compile`; reading it never waits).
fn program_ready(gl: &GlApi, pending: &PendingProgram) -> bool {
    let mut done = GL_FALSE;
    unsafe { (gl.get_programiv)(pending.id, GL_COMPLETION_STATUS_KHR, &mut done) };
    done != GL_FALSE
}

/// Checks a started build (waiting for it if the driver is still busy)
/// and looks up its uniforms.
fn finish_program(gl: &GlApi, pending: PendingProgram) -> Result<Program> {
    let PendingProgram {
        id,
        vs,
        fs,
        sampler,
    } = pending;
    unsafe {
        let mut linked = GL_FALSE;
        (gl.get_programiv)(id, GL_LINK_STATUS, &mut linked);
        if linked == GL_FALSE {
            // Report the stage that failed, as a compile error, else the link.
            let mut error = None;
            for (shader, stage) in [(vs, "vertex"), (fs, "fragment")] {
                let mut ok = GL_FALSE;
                (gl.get_shaderiv)(shader, GL_COMPILE_STATUS, &mut ok);
                if ok == GL_FALSE && error.is_none() {
                    let log = info_log(shader, gl.get_shaderiv, gl.get_shader_info_log);
                    error = Some(format!("{stage} shader: {log}"));
                }
            }
            let error = error.unwrap_or_else(|| {
                format!(
                    "shader link: {}",
                    info_log(id, gl.get_programiv, gl.get_program_info_log)
                )
            });
            (gl.delete_shader)(vs);
            (gl.delete_shader)(fs);
            (gl.delete_program)(id);
            return Err(render_err(error));
        }
        // The program keeps the compiled code; the shader objects can go.
        (gl.delete_shader)(vs);
        (gl.delete_shader)(fs);
        let loc = |name: &str| {
            let cname = format!("{name}\0");
            (gl.get_uniform_location)(id, cname.as_ptr().cast())
        };
        let mut program = Program {
            id,
            transform: loc("u_transform"),
            flip_y: loc("u_flip_y"),
            format: loc("u_format"),
            color_space: loc("u_color_space"),
            transfer: loc("u_transfer"),
            ref_white: loc("u_ref_white"),
            peak: loc("u_peak"),
            tone_pq: loc("u_tone_pq"),
            crop: loc("u_crop"),
            crop_offset: loc("u_crop_offset"),
            luma_bounds: loc("u_luma_bounds"),
            texel: loc("u_texel"),
            chroma_bounds: loc("u_chroma_bounds"),
            chroma_shift: loc("u_chroma_shift"),
            field: loc("u_field"),
            hdr_mode: loc("u_hdr_mode"),
            bcsg: loc("u_bcsg"),
            sharpness: loc("u_sharpness"),
            deband: loc("u_deband"),
            range: loc("u_range"),
            rotation: loc("u_rotation"),
            hq: loc("u_hq"),
            output_gamut: loc("u_output_gamut"),
            perceptual_gamut: loc("u_perceptual_gamut"),
            contrast_recovery: loc("u_contrast_recovery"),
            analysis_size: loc("u_analysis_size"),
            dither_lsb: loc("u_dither_lsb"),
            yuv_size: if sampler == Sampler::Yuv {
                loc("u_yuv_size")
            } else {
                -1
            },
            dovi: loc("u_dovi"),
        };
        (gl.use_program)(id);
        match sampler {
            Sampler::External => (gl.uniform1i)(loc("ext_tex"), 0),
            Sampler::Yuv => (gl.uniform1i)(loc("yuv_tex"), 0),
            Sampler::Planes => {
                (gl.uniform1i)(loc("y_tex"), 0);
                (gl.uniform1i)(loc("uv_tex"), 1);
            }
        }
        (gl.uniform1i)(loc("u_luma_low"), LUMA_UNIT);
        // The reshaping block, when the program uses it (programs without
        // HDR, and external-OES ones, which never see IPT, have none).
        let block = (gl.get_uniform_block_index)(id, c"DoviReshaping".as_ptr());
        if block == GL_INVALID_INDEX {
            program.dovi = -1;
        } else {
            (gl.uniform_block_binding)(id, block, DOVI_BINDING);
        }
        gl.check("shader program setup").inspect_err(|_| {
            (gl.delete_program)(id);
        })?;
        Ok(program)
    }
}

/// Links the program of shader variant `key`.
fn build_program(gl: &GlApi, gles: bool, key: ShaderKey) -> Result<Program> {
    finish_program(gl, start_program(gl, gles, key)?)
}

// ---------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------

type PfnGenQueries = unsafe extern "C" fn(GLsizei, *mut GLuint);
type PfnDeleteQueries = unsafe extern "C" fn(GLsizei, *const GLuint);
type PfnBeginQuery = unsafe extern "C" fn(GLenum, GLuint);
type PfnEndQuery = unsafe extern "C" fn(GLenum);
type PfnGetQueryObjectuiv = unsafe extern "C" fn(GLuint, GLenum, *mut GLuint);
type PfnGetQueryObjectui64v = unsafe extern "C" fn(GLuint, GLenum, *mut GLuint64);

/// Specialised display programs kept (see [`SpecConsts`]): enough for the
/// streams and settings of a session, bounded when they keep changing.
const MAX_SPECIALISED: usize = 12;

/// Background program builds in flight at once.
const MAX_PENDING: usize = 4;

/// How long GPU timing keeps running after the last
/// [`EglDmaBufRenderer::draw_info`] call.
const TIMING_LINGER: std::time::Duration = std::time::Duration::from_secs(2);

/// Timer queries in flight: a result is read two draws later, and only
/// once `GL_QUERY_RESULT_AVAILABLE` says so, so timing never stalls.
const GPU_TIMER_SLOTS: usize = 3;

/// A ring of `GL_TIME_ELAPSED` queries around each draw.
struct GpuTimer {
    delete: PfnDeleteQueries,
    begin: PfnBeginQuery,
    end: PfnEndQuery,
    get_uiv: PfnGetQueryObjectuiv,
    get_ui64v: PfnGetQueryObjectui64v,
    queries: [GLuint; GPU_TIMER_SLOTS],
    /// The slot's query was issued and its result not read yet.
    pending: [bool; GPU_TIMER_SLOTS],
    next: usize,
    /// Slot of the query open between `begin` and `end`.
    open: Option<usize>,
    /// GLES: results are discarded when `GL_GPU_DISJOINT_EXT` is set.
    check_disjoint: bool,
    last_ms: Option<f32>,
}

impl GpuTimer {
    /// The timer when the context supports it (checked once at init).
    fn load(gl: &GlApi, flavor: GlFlavor) -> Option<Self> {
        if !flavor.timer_query {
            return None;
        }
        // SAFETY: entry points of a context that advertises the extension;
        // the EXT names first (GLES), then the core ones (desktop GL).
        unsafe fn pick<F: Copy>(gl: &GlApi, names: [&str; 2]) -> Option<F> {
            names.iter().find_map(|n| unsafe { gl.lookup_fn(n) })
        }
        let gen: PfnGenQueries = unsafe { pick(gl, ["glGenQueriesEXT", "glGenQueries"]) }?;
        let mut timer = unsafe {
            Self {
                delete: pick(gl, ["glDeleteQueriesEXT", "glDeleteQueries"])?,
                begin: pick(gl, ["glBeginQueryEXT", "glBeginQuery"])?,
                end: pick(gl, ["glEndQueryEXT", "glEndQuery"])?,
                get_uiv: pick(gl, ["glGetQueryObjectuivEXT", "glGetQueryObjectuiv"])?,
                get_ui64v: pick(gl, ["glGetQueryObjectui64vEXT", "glGetQueryObjectui64v"])?,
                queries: [0; GPU_TIMER_SLOTS],
                pending: [false; GPU_TIMER_SLOTS],
                next: 0,
                open: None,
                check_disjoint: flavor.gles,
                last_ms: None,
            }
        };
        gl.drain_errors();
        unsafe { gen(GPU_TIMER_SLOTS as GLsizei, timer.queries.as_mut_ptr()) };
        let ok =
            unsafe { (gl.get_error)() } == GL_NO_ERROR && timer.queries.iter().all(|&q| q != 0);
        if !ok {
            timer.delete_queries();
            gl.drain_errors();
            return None;
        }
        Some(timer)
    }

    /// Reads `slot`'s result if the GPU has it (never waits).
    fn poll(&mut self, gl: &GlApi, slot: usize) {
        if !self.pending[slot] {
            return;
        }
        let q = self.queries[slot];
        let mut available: GLuint = 0;
        unsafe { (self.get_uiv)(q, GL_QUERY_RESULT_AVAILABLE_EXT, &mut available) };
        if available == 0 {
            return;
        }
        let mut ns: GLuint64 = 0;
        unsafe { (self.get_ui64v)(q, GL_QUERY_RESULT_EXT, &mut ns) };
        self.pending[slot] = false;
        // Reading the flag also clears it.
        let disjoint = self.check_disjoint && gl.integer(GL_GPU_DISJOINT_EXT) != 0;
        if !disjoint {
            self.last_ms = Some((ns as f64 / 1e6) as f32);
        }
    }

    /// Opens a query for the coming draw. `false` (draw untimed) while the
    /// slot's previous query is still in flight or the driver refused.
    fn begin(&mut self, gl: &GlApi) -> bool {
        let slot = self.next;
        self.poll(gl, slot);
        if self.pending[slot] || self.open.is_some() {
            return false;
        }
        unsafe { (self.begin)(GL_TIME_ELAPSED_EXT, self.queries[slot]) };
        // Callers reach here with no GL error pending (uploads and imports
        // check theirs), so an error now is the query's own.
        if unsafe { (gl.get_error)() } != GL_NO_ERROR {
            return false;
        }
        self.open = Some(slot);
        true
    }

    /// Closes the open query and collects the older ones that finished.
    fn end(&mut self, gl: &GlApi) {
        let Some(slot) = self.open.take() else {
            return;
        };
        unsafe { (self.end)(GL_TIME_ELAPSED_EXT) };
        self.pending[slot] = true;
        self.next = (slot + 1) % GPU_TIMER_SLOTS;
        // Oldest first: N-2, then N-1.
        for i in 1..GPU_TIMER_SLOTS {
            self.poll(gl, (slot + i) % GPU_TIMER_SLOTS);
        }
    }

    fn delete_queries(&mut self) {
        let live: Vec<GLuint> = self.queries.iter().copied().filter(|&q| q != 0).collect();
        if !live.is_empty() {
            unsafe { (self.delete)(live.len() as GLsizei, live.as_ptr()) };
        }
        self.queries = [0; GPU_TIMER_SLOTS];
        self.pending = [false; GPU_TIMER_SLOTS];
    }
}

/// Import paths to try for a frame, in order: the cached one first, then
/// two-plane, then `ExternalOes`. Dolby Vision IPT-PQ-c2 only ever takes
/// [`DmaBufImportPath::TwoPlaneTexture2D`]: the driver's `ExternalOes`
/// Y'CbCr -> R'G'B' conversion does not know its matrix (purple / green).
fn import_order(
    cached: Option<DmaBufImportPath>,
    two_plane_ok: bool,
    has_external: bool,
    color_space: ColorSpace,
) -> Vec<DmaBufImportPath> {
    let mut order = Vec::with_capacity(3);
    if color_space == ColorSpace::DolbyVisionIpt {
        if two_plane_ok {
            order.push(DmaBufImportPath::TwoPlaneTexture2D);
        }
        return order;
    }
    order.extend(cached);
    if two_plane_ok {
        order.push(DmaBufImportPath::TwoPlaneTexture2D);
    }
    if has_external {
        order.push(DmaBufImportPath::ExternalOes);
    }
    order
}

/// The program an import path's images are drawn with.
fn path_sampler(path: DmaBufImportPath) -> Sampler {
    match path {
        DmaBufImportPath::TwoPlaneTexture2D => Sampler::Planes,
        DmaBufImportPath::ExternalOes | DmaBufImportPath::HardwareBufferExternal => {
            Sampler::External
        }
        DmaBufImportPath::HardwareBufferYuv => Sampler::Yuv,
    }
}

/// What an `AHardwareBuffer`'s format holds, as far as sampling goes.
#[cfg(any(target_os = "android", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BufferContent {
    /// Y'CbCr: the public `Y8Cb8Cr8_420` / `YCbCr_P010` / `YCbCr_P210`,
    /// the HAL's YUV formats, and vendor (decoder-private) formats. A
    /// decoder's output is Y'CbCr, so an unknown format (0 when
    /// `AHardwareBuffer_describe` was unavailable) counts as such.
    Yuv,
    /// R'G'B'(A): only the driver's `samplerExternalOES` reads it right.
    Rgb,
    /// Not a picture (blob, depth / stencil, single-channel, raw sensor).
    Unsupported,
}

/// [`BufferContent`] of `AHardwareBuffer_Desc::format` (`AHARDWAREBUFFER_FORMAT_*`,
/// `HAL_PIXEL_FORMAT_*`).
#[cfg(any(target_os = "android", test))]
fn ahb_format_content(format: u32) -> BufferContent {
    match format {
        // R8G8B8A8, R8G8B8X8, R8G8B8, R5G6B5, (HAL) BGRA_8888,
        // R16G16B16A16_FLOAT, (HAL) FLEX_RGB_888 / FLEX_RGBA_8888,
        // R10G10B10A2, R10G10B10A10.
        0x01..=0x05 | 0x16 | 0x29 | 0x2a | 0x2b | 0x3b => BufferContent::Rgb,
        // (HAL) RAW16, BLOB, (HAL) RAW_OPAQUE / RAW10 / RAW12, D16, D24,
        // D24S8, D32F, D32FS8, S8, R8, R16_UINT, R16G16_UINT.
        0x20 | 0x21 | 0x24..=0x26 | 0x30..=0x35 | 0x38..=0x3a => BufferContent::Unsupported,
        _ => BufferContent::Yuv,
    }
}

/// Why an `AHardwareBuffer` picture cannot be drawn zero-copy.
#[cfg(any(target_os = "android", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathRefusal {
    /// No program samples external images (a renderer-wide condition).
    NoProgram,
    /// Dolby Vision IPT-PQ-c2 needs the raw Y'CbCr program: the driver's
    /// conversion would paint it purple and green. A per-stream condition
    /// (see [`EglDmaBufRenderer::supports_yuv_target`]): it never counts
    /// towards turning zero-copy off.
    DolbyVision,
    /// The buffer's format is not a picture.
    Format,
}

#[cfg(any(target_os = "android", test))]
impl PathRefusal {
    fn message(self, format: u32) -> String {
        match self {
            Self::NoProgram => "no program samples external images".into(),
            Self::DolbyVision => "Dolby Vision IPT-PQ-c2 needs GL_EXT_YUV_target (the driver's conversion would paint it purple and green)".into(),
            Self::Format => format!("AHardwareBuffer format {format:#x} is not a picture"),
        }
    }
}

/// How an Android `AHardwareBuffer` picture is sampled: a Y'CbCr buffer as
/// raw Y'CbCr (`GL_EXT_YUV_target`) whenever that program exists, so the
/// shader does the exact conversion, HDR and scaling as for CPU frames;
/// else the driver's `samplerExternalOES` conversion, never for Dolby
/// Vision IPT-PQ-c2 (its matrix is unknown to the driver: purple / green).
/// An R'G'B' buffer always takes `samplerExternalOES` (the raw Y'CbCr
/// program would read its R, G, B as Y', Cb, Cr).
#[cfg(any(target_os = "android", test))]
fn hardware_buffer_path(
    has_yuv: bool,
    has_external: bool,
    color_space: ColorSpace,
    content: BufferContent,
) -> std::result::Result<DmaBufImportPath, PathRefusal> {
    let dolby_vision = color_space == ColorSpace::DolbyVisionIpt;
    match content {
        BufferContent::Unsupported => Err(PathRefusal::Format),
        BufferContent::Yuv if has_yuv => Ok(DmaBufImportPath::HardwareBufferYuv),
        _ if !has_external => Err(PathRefusal::NoProgram),
        _ if dolby_vision => Err(PathRefusal::DolbyVision),
        _ => Ok(DmaBufImportPath::HardwareBufferExternal),
    }
}

/// Consecutive failed hardware-buffer draws: zero-copy output is turned off
/// for the process ([`crate::hwdec::android_image::note_gpu_import_failed`])
/// only after [`Self::DISABLE_AFTER`] in a row, so a one-off failure
/// (`eglCreateImageKHR` out of memory, a buffer the driver refused once)
/// costs a frame, not the rest of the session. The warning is
/// rate-limited.
#[cfg(any(target_os = "android", test))]
#[derive(Debug, Default)]
struct DrawFailures {
    consecutive: u32,
    last_log: Option<Instant>,
    /// Failures not logged since `last_log`.
    suppressed: u32,
}

/// What a failed draw should do ([`DrawFailures::failure`]).
#[cfg(any(target_os = "android", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FailureVerdict {
    /// Log it, mentioning this many failures left unlogged since the last
    /// report; `None`: stay quiet.
    log: Option<u32>,
    /// Turn zero-copy output off now.
    disable: bool,
}

#[cfg(any(target_os = "android", test))]
impl DrawFailures {
    const DISABLE_AFTER: u32 = 3;
    const LOG_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

    fn success(&mut self) {
        self.consecutive = 0;
    }

    /// A failed draw at `now`; `counts`: it may be the renderer's fault
    /// (not a per-stream refusal), so it counts towards turning zero-copy
    /// off.
    fn failure(&mut self, now: Instant, counts: bool) -> FailureVerdict {
        if counts {
            self.consecutive = self.consecutive.saturating_add(1);
        }
        let disable = counts && self.consecutive == Self::DISABLE_AFTER;
        let quiet = self
            .last_log
            .is_some_and(|at| now.saturating_duration_since(at) < Self::LOG_EVERY);
        let log = if quiet && !disable {
            self.suppressed = self.suppressed.saturating_add(1);
            None
        } else {
            self.last_log = Some(now);
            Some(std::mem::take(&mut self.suppressed))
        };
        FailureVerdict { log, disable }
    }
}

/// The renderer's EGLImages of `AHardwareBuffer`s, keyed by buffer pointer
/// and least recently used first out. A decoder renders into a small pool
/// of buffers that it cycles through, so after the first lap every picture
/// (and every redraw of a still one) finds its image here instead of
/// creating and destroying one per draw.
///
/// The key is only safe because each entry keeps its buffer acquired
/// (`AHardwareBuffer_acquire`, see `AcquiredBuffer`): a pointer could
/// otherwise be reused for a different buffer once the old one is freed.
/// `AHardwareBuffer_getId` (API 31) would also tell buffers apart, but
/// holding the reference works from API 26 and cannot be fooled.
///
/// Holding a pool buffer costs no memory while its stream plays; once the
/// pool goes away (stream end, new size) the references are dropped: on a
/// change of buffer size / format, after [`Self::MAX_IDLE`] unused, when the
/// renderer clears to black (stop) and when it is dropped (context loss).
/// The image is re-bound to the texture on every draw
/// (`glEGLImageTargetTexture2DOES`, as Android's own `GLConsumer` does), so
/// the decoder's newest content is what gets sampled.
#[cfg(any(target_os = "android", target_os = "linux", test))]
#[derive(Debug)]
struct ImageCache<T> {
    entries: Vec<CacheEntry<T>>,
    /// Buffer width, height and format the entries belong to.
    shape: Option<(u32, u32, u32)>,
    tick: u64,
    /// Entries kept at most ([`Self::CAPACITY`] by default).
    capacity: usize,
}

#[cfg(any(target_os = "android", target_os = "linux", test))]
#[derive(Debug)]
struct CacheEntry<T> {
    key: usize,
    value: T,
    /// `tick` of the last use (LRU order).
    used: u64,
    at: Instant,
}

#[cfg(any(target_os = "android", target_os = "linux", test))]
impl<T> Default for ImageCache<T> {
    fn default() -> Self {
        Self::with_capacity(Self::CAPACITY)
    }
}

#[cfg(any(target_os = "android", target_os = "linux", test))]
impl<T> ImageCache<T> {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::new(),
            shape: None,
            tick: 0,
            capacity: capacity.max(1),
        }
    }

    /// Every cached value.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|e| &e.value)
    }

    /// Entries kept: the reader's 10 images plus the few the codec holds
    /// dequeued. A pool cycled in order through more buffers than an LRU
    /// holds would miss every time, so this errs on the large side (the
    /// images themselves are small; the buffers are the pool's own).
    const CAPACITY: usize = 16;
    /// An entry unused this long is dropped at the next lookup.
    const MAX_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    /// Readies the cache for a buffer of `shape` at `now`: returns the
    /// entries to destroy (all of them when the shape changed, else the
    /// idle ones).
    fn prepare(&mut self, shape: (u32, u32, u32), now: Instant) -> Vec<T> {
        if self.shape != Some(shape) {
            self.shape = Some(shape);
            return self.clear();
        }
        let mut stale = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if now.saturating_duration_since(self.entries[i].at) >= Self::MAX_IDLE {
                stale.push(self.entries.swap_remove(i).value);
            } else {
                i += 1;
            }
        }
        stale
    }

    /// The entry of `key`, marked used at `now`.
    fn get(&mut self, key: usize, now: Instant) -> Option<&T> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entries.iter_mut().find(|e| e.key == key)?;
        entry.used = tick;
        entry.at = now;
        Some(&entry.value)
    }

    /// Adds `value` for `key` (not cached yet); returns the least recently
    /// used entry it pushed out, if the cache was full.
    fn insert(&mut self, key: usize, value: T, now: Instant) -> Option<T> {
        debug_assert!(self.entries.iter().all(|e| e.key != key));
        let evicted = if self.entries.len() >= self.capacity {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i);
            oldest.map(|i| self.entries.swap_remove(i).value)
        } else {
            None
        };
        self.tick += 1;
        self.entries.push(CacheEntry {
            key,
            value,
            used: self.tick,
            at: now,
        });
        evicted
    }

    /// Takes the entry of `key` out.
    fn remove(&mut self, key: usize) -> Option<T> {
        let i = self.entries.iter().position(|e| e.key == key)?;
        Some(self.entries.swap_remove(i).value)
    }

    /// Takes every entry out.
    fn clear(&mut self) -> Vec<T> {
        self.entries.drain(..).map(|e| e.value).collect()
    }
}

/// `AHardwareBuffer_acquire` / `AHardwareBuffer_release` (NDK
/// `libnativewindow.so`, API 26), opened at run time.
#[cfg(target_os = "android")]
struct BufferRefApi {
    acquire: unsafe extern "C" fn(*mut c_void),
    release: unsafe extern "C" fn(*mut c_void),
    _lib: Library,
}

#[cfg(target_os = "android")]
fn buffer_ref_api() -> Option<&'static BufferRefApi> {
    static API: OnceLock<Option<BufferRefApi>> = OnceLock::new();
    API.get_or_init(|| {
        let loaded = ["libnativewindow.so", "libandroid.so"]
            .into_iter()
            .find_map(|name| {
                // SAFETY: system libraries; each symbol is cast to its exact
                // `<android/hardware_buffer.h>` signature.
                unsafe {
                    let lib = Library::new(name).ok()?;
                    let acquire = *lib
                        .get::<unsafe extern "C" fn(*mut c_void)>(b"AHardwareBuffer_acquire\0")
                        .ok()?;
                    let release = *lib
                        .get::<unsafe extern "C" fn(*mut c_void)>(b"AHardwareBuffer_release\0")
                        .ok()?;
                    Some(BufferRefApi {
                        acquire,
                        release,
                        _lib: lib,
                    })
                }
            });
        if loaded.is_none() {
            log::info!(
                "dmabuf_egl: no AHardwareBuffer_acquire; hardware-buffer images are not cached"
            );
        }
        loaded
    })
    .as_ref()
}

/// A reference to an `AHardwareBuffer` held by the renderer (released on
/// drop), so its pointer cannot name another buffer while cached.
#[cfg(target_os = "android")]
struct AcquiredBuffer {
    api: &'static BufferRefApi,
    ptr: *mut c_void,
}

#[cfg(target_os = "android")]
impl AcquiredBuffer {
    /// SAFETY: `ptr` is a live `AHardwareBuffer`.
    unsafe fn acquire(ptr: *mut c_void) -> Option<Self> {
        let api = buffer_ref_api()?;
        if ptr.is_null() {
            return None;
        }
        // SAFETY: a live buffer (caller); released once, on drop.
        unsafe { (api.acquire)(ptr) };
        Some(Self { api, ptr })
    }
}

#[cfg(target_os = "android")]
impl Drop for AcquiredBuffer {
    fn drop(&mut self) {
        // SAFETY: acquired in `acquire`, released once.
        unsafe { (self.api.release)(self.ptr) };
    }
}

/// A cached `EGL_NATIVE_BUFFER_ANDROID` image and the buffer reference
/// that keeps its key valid (destroy the image, then drop the reference).
#[cfg(target_os = "android")]
struct NativeImage {
    image: EglImage,
    _buffer: AcquiredBuffer,
}

/// Linux: the EGLImages of one decoder surface's DMA-BUF, kept across
/// draws (see [`ImageCache`]): the decoder hands out the same few buffers
/// over and over, so creating and destroying images per frame (and per
/// paused redraw) is wasted driver work.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct DmaBufImages {
    images: Vec<EglImage>,
    path: DmaBufImportPath,
    /// What an external image was created with (its colour hints).
    hints: (ColorSpace, ColorRange, ChromaLocation),
}

/// The identity of a DMA-BUF: its inode on the dma-buf filesystem, which
/// stays unique while any reference (an fd, or a cached EGLImage built
/// from it) keeps the buffer alive, whatever fd number names it.
#[cfg(target_os = "linux")]
fn dmabuf_key(frame: &ZeroCopyFrame) -> Option<usize> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: a valid fd and a stat buffer to fill.
    let ok = unsafe { libc::fstat(frame.dmabuf.fd.as_raw_fd(), st.as_mut_ptr()) } == 0;
    // SAFETY: fstat succeeded, so `st` is initialised.
    ok.then(|| unsafe { st.assume_init() }.st_ino as usize)
}

/// The visible rectangle `(left, top, width, height)` of a zero-copy
/// picture in its coded surface ([`DmaBufExport`]'s `width` x `height`).
/// DMA-BUF pictures start at `crop_origin` (a VA-API conformance window's
/// left / top offsets) and are `display_width` x `display_height`; an
/// Android `AHardwareBuffer` carries its crop
/// rectangle (`HardwareBufferImage::crop`, the same size), whose top-left
/// corner may lie inside the buffer. [`dmabuf_geometry_rect`] clamps it to
/// the surface.
fn visible_rect(frame: &ZeroCopyFrame) -> (u32, u32, u32, u32) {
    #[cfg(target_os = "android")]
    if let Some(buffer) = frame.dmabuf.hardware_buffer.as_ref() {
        // Never empty; its size is the frame's display size.
        let (left, top, right, bottom) = buffer.crop();
        if right > left && bottom > top {
            return (left, top, right - left, bottom - top);
        }
    }
    let (left, top) = frame.crop_origin;
    (left, top, frame.display_width, frame.display_height)
}

/// The DMA-BUF layout facts the import needs.
#[derive(Debug, Clone, Copy)]
struct FrameLayout {
    format: PixelFormat,
    width: u32,
    height: u32,
    planes: [DmaBufPlane; 2],
}

impl FrameLayout {
    fn of(frame: &ZeroCopyFrame) -> Result<Self> {
        let buf = &frame.dmabuf;
        let format = match buf.fourcc {
            DRM_FORMAT_NV12 => PixelFormat::Nv12,
            DRM_FORMAT_P010 => PixelFormat::P010,
            other => {
                return Err(render_err(format!(
                    "DMA-BUF format {:?} is not NV12 or P010",
                    String::from_utf8_lossy(&other.to_le_bytes())
                )))
            }
        };
        if buf.width == 0 || buf.height == 0 {
            return Err(render_err("empty DMA-BUF"));
        }
        // An AHardwareBuffer is one image of `width` x `height`; its plane
        // layout is the driver's business.
        #[cfg(target_os = "android")]
        if buf.hardware_buffer.is_some() {
            let none = DmaBufPlane {
                offset: 0,
                pitch: 0,
                object: 0,
            };
            return Ok(Self {
                format,
                width: buf.width,
                height: buf.height,
                planes: [none, none],
            });
        }
        let [y, uv] = match buf.planes.as_slice() {
            [y, uv, ..] => [*y, *uv],
            planes => {
                return Err(render_err(format!(
                    "DMA-BUF has {} planes, NV12/P010 need 2",
                    planes.len()
                )))
            }
        };
        Ok(Self {
            format,
            width: buf.width,
            height: buf.height,
            planes: [y, uv],
        })
    }
}

/// The offscreen RGBA8 colour target of [`EglDmaBufRenderer::render_dmabuf_to_fbo`].
#[derive(Debug, Default)]
struct Target {
    fbo: GLuint,
    texture: GLuint,
    width: u32,
    height: u32,
}

/// GL state the draw touches, put back afterwards so the renderer can share
/// a context with a toolkit (GTK `GLArea`).
struct SavedState {
    program: GLint,
    vao: GLint,
    active_texture: GLint,
    tex_2d: [GLint; 3],
    tex_external: Option<GLint>,
    /// `GL_UNIFORM_BUFFER` (the Dolby Vision reshaping upload binds it).
    uniform_buffer: GLint,
    viewport: [GLint; 4],
    caps: [bool; DRAW_CAPS.len()],
    /// The draw scissors letterboxed pictures to their own rectangle.
    scissor_box: [GLint; 4],
    clear_color: [GLfloat; 4],
    color_mask: [GLboolean; 4],
}

impl SavedState {
    fn capture(gl: &GlApi, with_external: bool) -> Self {
        unsafe {
            let active_texture = gl.integer(GL_ACTIVE_TEXTURE);
            let mut tex_2d = [0; 3];
            let mut tex_external = None;
            for (i, unit) in [GL_TEXTURE0, GL_TEXTURE1, GL_TEXTURE2]
                .into_iter()
                .enumerate()
            {
                (gl.active_texture)(unit);
                tex_2d[i] = gl.integer(GL_TEXTURE_BINDING_2D);
                if i == 0 && with_external {
                    tex_external = Some(gl.integer(GL_TEXTURE_BINDING_EXTERNAL_OES));
                }
            }
            (gl.active_texture)(active_texture as GLenum);
            let mut viewport = [0; 4];
            (gl.get_integerv)(GL_VIEWPORT, viewport.as_mut_ptr());
            let mut scissor_box = [0; 4];
            (gl.get_integerv)(GL_SCISSOR_BOX, scissor_box.as_mut_ptr());
            let mut clear_color = [0.0; 4];
            (gl.get_floatv)(GL_COLOR_CLEAR_VALUE, clear_color.as_mut_ptr());
            let mut color_mask = [GL_TRUE; 4];
            (gl.get_booleanv)(GL_COLOR_WRITEMASK, color_mask.as_mut_ptr());
            Self {
                program: gl.integer(GL_CURRENT_PROGRAM),
                vao: gl.integer(GL_VERTEX_ARRAY_BINDING),
                active_texture,
                tex_2d,
                tex_external,
                uniform_buffer: gl.integer(GL_UNIFORM_BUFFER_BINDING),
                viewport,
                caps: DRAW_CAPS.map(|cap| (gl.is_enabled)(cap) != 0),
                scissor_box,
                clear_color,
                color_mask,
            }
        }
    }

    fn restore(&self, gl: &GlApi) {
        unsafe {
            for (i, unit) in [GL_TEXTURE0, GL_TEXTURE1, GL_TEXTURE2]
                .into_iter()
                .enumerate()
            {
                (gl.active_texture)(unit);
                (gl.bind_texture)(GL_TEXTURE_2D, self.tex_2d[i] as GLuint);
                if let (0, Some(ext)) = (i, self.tex_external) {
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, ext as GLuint);
                }
            }
            (gl.active_texture)(self.active_texture as GLenum);
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, self.uniform_buffer as GLuint);
            (gl.use_program)(self.program as GLuint);
            (gl.bind_vertex_array)(self.vao as GLuint);
            let [x, y, w, h] = self.viewport;
            (gl.viewport)(x, y, w, h);
            let [x, y, w, h] = self.scissor_box;
            (gl.scissor)(x, y, w, h);
            for (cap, on) in DRAW_CAPS.into_iter().zip(self.caps) {
                if on {
                    (gl.enable)(cap);
                }
            }
            let [r, g, b, a] = self.clear_color;
            (gl.clear_color)(r, g, b, a);
            let [r, g, b, a] = self.color_mask;
            (gl.color_mask)(r, g, b, a);
        }
    }
}

/// Pixel-unpack state a CPU upload changes, put back afterwards.
struct UnpackState {
    alignment: GLint,
    row_length: GLint,
    skip_rows: GLint,
    skip_pixels: GLint,
    buffer: GLint,
}

impl UnpackState {
    /// Saves the caller's unpack state and sets the one uploads assume:
    /// client memory (no pixel-unpack buffer), byte-aligned rows, no skips.
    fn capture_and_reset(gl: &GlApi) -> Self {
        let saved = Self {
            alignment: gl.integer(GL_UNPACK_ALIGNMENT),
            row_length: gl.integer(GL_UNPACK_ROW_LENGTH),
            skip_rows: gl.integer(GL_UNPACK_SKIP_ROWS),
            skip_pixels: gl.integer(GL_UNPACK_SKIP_PIXELS),
            buffer: gl.integer(GL_PIXEL_UNPACK_BUFFER_BINDING),
        };
        Self::reset(gl);
        saved
    }

    /// Sets the upload state without reading the caller's first (an
    /// exclusive context: nothing to put back, and no `glGet*` round
    /// trips through Mesa's `glthread`).
    fn reset(gl: &GlApi) {
        unsafe {
            (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0);
            (gl.pixel_storei)(GL_UNPACK_ALIGNMENT, 1);
            (gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, 0);
            (gl.pixel_storei)(GL_UNPACK_SKIP_ROWS, 0);
            (gl.pixel_storei)(GL_UNPACK_SKIP_PIXELS, 0);
        }
    }

    fn restore(&self, gl: &GlApi) {
        unsafe {
            (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, self.buffer as GLuint);
            (gl.pixel_storei)(GL_UNPACK_ALIGNMENT, self.alignment);
            (gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, self.row_length);
            (gl.pixel_storei)(GL_UNPACK_SKIP_ROWS, self.skip_rows);
            (gl.pixel_storei)(GL_UNPACK_SKIP_PIXELS, self.skip_pixels);
        }
    }
}

/// Everything of the caller's GL state one render call puts back (shared
/// contexts only; see [`EglDmaBufRenderer::set_exclusive_context`]).
struct CallerState {
    draw: SavedState,
    /// Draw / read framebuffer bindings and `GL_PACK_ALIGNMENT`, for
    /// offscreen renders.
    offscreen: Option<[GLint; 3]>,
}

/// Puts back what [`EglDmaBufRenderer::save_state`] captured (nothing on
/// an exclusive context).
fn restore_state(gl: &GlApi, saved: Option<CallerState>) {
    let Some(saved) = saved else {
        return;
    };
    if let Some([draw_fb, read_fb, pack_alignment]) = saved.offscreen {
        unsafe {
            (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, draw_fb as GLuint);
            (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, read_fb as GLuint);
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, pack_alignment);
        }
    }
    saved.draw.restore(gl);
}

// ---------------------------------------------------------------------------
// CPU frame uploads
// ---------------------------------------------------------------------------

/// A texture that holds one plane of a CPU frame; storage is reallocated
/// only when the plane's size or format changes.
#[derive(Debug, Default)]
struct CpuTexture {
    id: GLuint,
    internal: GLint,
    width: u32,
    height: u32,
    /// Allocated with `glTexStorage2D` (immutable): a new size or format
    /// takes a new texture.
    immutable: bool,
    /// The texture's min / mag filter (0: not set yet).
    filter: GLint,
}

/// One plane ready for `glTexImage2D`.
#[derive(Debug)]
struct PlaneUpload<'a> {
    data: Cow<'a, [u8]>,
    /// `GL_UNPACK_ROW_LENGTH` in texels (0: rows are tightly packed).
    row_length: GLint,
    width: u32,
    height: u32,
    internal: GLint,
    format: GLenum,
    ty: GLenum,
    /// `GL_TEXTURE_MIN_FILTER` / `MAG_FILTER`: `GL_NEAREST` for byte-split
    /// P010, which the shader filters itself (`VEYLO_BYTE_SPLIT`).
    filter: GLint,
}

impl PlaneUpload<'_> {
    /// This plane with hardware filtering off (`GL_NEAREST`).
    fn unfiltered(self) -> Self {
        Self {
            filter: GL_NEAREST,
            ..self
        }
    }
}

/// GL texture formats of one plane: (internal, format, type, bytes/texel).
type PlaneFormat = (GLint, GLenum, GLenum, u32);

const NV12_LUMA: PlaneFormat = (GL_R8, GL_RED, GL_UNSIGNED_BYTE, 1);
const NV12_CHROMA: PlaneFormat = (GL_RG8, GL_RG, GL_UNSIGNED_BYTE, 2);
const P010_LUMA: PlaneFormat = (GL_R16, GL_RED, GL_UNSIGNED_SHORT, 2);
const P010_CHROMA: PlaneFormat = (GL_RG16, GL_RG, GL_UNSIGNED_SHORT, 4);
const RGBA_PLANE: PlaneFormat = (GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, 4);
/// P010 without 16-bit textures (no `GL_EXT_texture_norm16`): the raw
/// little-endian samples upload untouched, each 16-bit sample as two bytes
/// (luma `RG8` = low, high; chroma `RGBA8` = Cb low, Cb high, Cr low, Cr
/// high) and the shader joins them again (`u_format` 3), so the full
/// 10 bits survive without any CPU pass over the samples. The planes are
/// `GL_NEAREST` and only ever read with `texelFetch`: each texel is joined
/// first and filtered in the shader (`VEYLO_BYTE_SPLIT`). Joining after
/// hardware filtering is linear only in exact arithmetic; GPUs that filter
/// UNORM8 with low precision (PowerVR) put the high byte's error, times
/// 256, on every edge.
const P010_RG8_LUMA: PlaneFormat = (GL_RG8, GL_RG, GL_UNSIGNED_BYTE, 2);
const P010_RG8_CHROMA: PlaneFormat = (GL_RGBA8, GL_RGBA, GL_UNSIGNED_BYTE, 4);

/// Shader `u_format` of each plane layout.
const FORMAT_YUV8: GLint = 0;
const FORMAT_RGBA: GLint = 1;
const FORMAT_P010: GLint = 2;
const FORMAT_P010_RG8: GLint = 3;

/// Bytes `rows` rows of `row_bytes` visible bytes, `stride` apart, span in
/// a plane (the last row needs no padding), after checking `data` holds
/// them.
fn plane_span(data: &[u8], stride: u32, row_bytes: u32, rows: u32, what: &str) -> Result<usize> {
    if row_bytes == 0 || rows == 0 {
        return Err(render_err(format!("{what}: empty plane")));
    }
    if stride < row_bytes {
        return Err(render_err(format!(
            "{what}: stride {stride} is smaller than its row size {row_bytes}"
        )));
    }
    let needed = stride as usize * (rows as usize - 1) + row_bytes as usize;
    if data.len() < needed {
        return Err(render_err(format!(
            "{what}: plane holds {} bytes, {rows} rows of stride {stride} need {needed}",
            data.len()
        )));
    }
    Ok(needed)
}

/// A `width` x `height` plane of `format` texels, rows `stride` bytes apart.
/// Strides that are whole texels upload in place through
/// `GL_UNPACK_ROW_LENGTH`; any other stride is repacked tightly.
fn plane_upload<'a>(
    data: &'a [u8],
    stride: u32,
    (width, height): (u32, u32),
    (internal, format, ty, bpp): PlaneFormat,
    what: &str,
) -> Result<PlaneUpload<'a>> {
    let row_bytes = width * bpp;
    let needed = plane_span(data, stride, row_bytes, height, what)?;
    let (data, row_length) = if stride.is_multiple_of(bpp) {
        let row_length = if stride == row_bytes {
            0
        } else {
            (stride / bpp) as GLint
        };
        (Cow::Borrowed(&data[..needed]), row_length)
    } else {
        let mut packed = Vec::with_capacity(row_bytes as usize * height as usize);
        for row in data.chunks(stride as usize).take(height as usize) {
            packed.extend_from_slice(&row[..row_bytes as usize]);
        }
        (Cow::Owned(packed), 0)
    };
    Ok(PlaneUpload {
        data,
        row_length,
        width,
        height,
        internal,
        format,
        ty,
        filter: GL_LINEAR,
    })
}

/// The planes of a CPU `frame` in the given texture formats (chroma
/// `None`: one RGBA plane). Byte-split P010 planes ([`P010_RG8_LUMA`])
/// are never filtered by the hardware (`GL_NEAREST`).
fn frame_planes(
    frame: &VideoFrame,
    main: PlaneFormat,
    chroma: Option<PlaneFormat>,
) -> Result<(PlaneUpload<'_>, Option<PlaneUpload<'_>>)> {
    let (luma_name, chroma_name) = match frame.format {
        PixelFormat::Nv12 => ("NV12 luma", "NV12 chroma"),
        PixelFormat::P010 => ("P010 luma", "P010 chroma"),
        PixelFormat::Rgba8 => ("RGBA", "RGBA"),
    };
    let size = (frame.width, frame.height);
    let y = plane_upload(&frame.y_plane, frame.y_stride, size, main, luma_name)?;
    let uv = match chroma {
        Some(chroma) => Some(plane_upload(
            &frame.uv_plane,
            frame.uv_stride,
            (frame.width.div_ceil(2), frame.height.div_ceil(2)),
            chroma,
            chroma_name,
        )?),
        None => None,
    };
    if frame.format == PixelFormat::P010 && main == P010_RG8_LUMA {
        return Ok((y.unfiltered(), uv.map(PlaneUpload::unfiltered)));
    }
    Ok((y, uv))
}

/// Slots of the pixel-unpack buffer ring CPU planes are staged through.
const UPLOAD_SLOTS: usize = 3;

/// Alignment of each plane inside a staging buffer (a multiple of every
/// texel's component size, as `glTexSubImage2D` offsets must be).
const UPLOAD_ALIGN: usize = 64;

/// One staging buffer of the [`UploadRing`] and the fence after the
/// texture updates that last read it.
#[derive(Debug)]
struct UploadSlot {
    buffer: GLuint,
    /// Bytes of storage allocated (0: none yet, or must be orphaned).
    capacity: usize,
    /// Signalled once the GPU has copied this buffer into the textures;
    /// null when nothing reads it.
    fence: GLsync,
}

impl Default for UploadSlot {
    fn default() -> Self {
        Self {
            buffer: 0,
            capacity: 0,
            fence: std::ptr::null_mut(),
        }
    }
}

/// A ring of `GL_PIXEL_UNPACK_BUFFER`s for CPU plane uploads: the frame is
/// copied into a buffer the GPU no longer reads (mapped write-only and
/// unsynchronised, so the CPU never waits for the GPU) and the texture
/// update reads it asynchronously, instead of the driver copying client
/// memory synchronously inside `glTexSubImage2D`.
///
/// Each slot is fenced after the texture updates that read it. A slot
/// whose fence has signalled (polled, never waited on) is rewritten in
/// place; only when all of them are still in flight is one orphaned
/// (`glBufferData(NULL)`: the driver hands out fresh storage while the GPU
/// keeps reading the old), so steady playback reuses the same few buffers
/// instead of reallocating one every frame.
#[derive(Debug, Default)]
struct UploadRing {
    slots: [UploadSlot; UPLOAD_SLOTS],
    next: usize,
    /// The driver refused a buffer or a mapping: uploads read client
    /// memory from then on.
    disabled: bool,
    /// Stagings that rewrote a signalled buffer in place / that had to
    /// orphan one (all slots in flight, a bigger frame, or a first use).
    reused: u64,
    orphaned: u64,
}

impl UploadRing {
    /// Copies `planes` into a free buffer, left bound to
    /// `GL_PIXEL_UNPACK_BUFFER`; returns its slot and each plane's byte
    /// offset in it. `None` (nothing bound) means "upload from client
    /// memory". Call [`Self::fence`] with the slot once the texture
    /// updates that read it are issued.
    fn stage(&mut self, gl: &GlApi, planes: &[&PlaneUpload]) -> Option<(usize, Vec<usize>)> {
        if self.disabled {
            return None;
        }
        if self.slots[0].buffer == 0 {
            let mut ids = [0 as GLuint; UPLOAD_SLOTS];
            unsafe { (gl.gen_buffers)(UPLOAD_SLOTS as GLsizei, ids.as_mut_ptr()) };
            for (slot, id) in self.slots.iter_mut().zip(ids) {
                *slot = UploadSlot {
                    buffer: id,
                    ..UploadSlot::default()
                };
            }
            if gl.check("upload buffers").is_err() || ids.contains(&0) {
                self.disable(gl, "no pixel-unpack buffers");
                return None;
            }
        }
        let mut offsets = Vec::with_capacity(planes.len());
        let mut total = 0usize;
        for plane in planes {
            total = total.next_multiple_of(UPLOAD_ALIGN);
            offsets.push(total);
            total += plane.data.len();
        }
        let (index, idle) = self.free_slot(gl);
        self.next = (index + 1) % UPLOAD_SLOTS;
        let slot = &mut self.slots[index];
        let grown = slot.capacity < total;
        let orphan = !idle || grown;
        unsafe {
            (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, slot.buffer);
            if orphan {
                // Fresh storage; the GPU keeps reading the old meanwhile.
                (gl.buffer_data)(
                    GL_PIXEL_UNPACK_BUFFER,
                    total as GLsizeiptr,
                    std::ptr::null(),
                    GL_STREAM_DRAW,
                );
                slot.capacity = total;
                self.orphaned += 1;
            } else {
                self.reused += 1;
            }
            // Unsynchronised: either fresh storage or one the GPU has
            // finished with (its fence signalled).
            let ptr = (gl.map_buffer_range)(
                GL_PIXEL_UNPACK_BUFFER,
                0,
                total as GLsizeiptr,
                GL_MAP_WRITE_BIT | GL_MAP_INVALIDATE_RANGE_BIT | GL_MAP_UNSYNCHRONIZED_BIT,
            );
            if ptr.is_null() {
                (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0);
                self.disable(gl, "glMapBufferRange failed");
                return None;
            }
            for (plane, &offset) in planes.iter().zip(&offsets) {
                std::ptr::copy_nonoverlapping(
                    plane.data.as_ptr(),
                    ptr.cast::<u8>().add(offset),
                    plane.data.len(),
                );
            }
            // GL_FALSE: the storage was lost (rare, e.g. a mode switch);
            // this frame uploads from client memory instead.
            if (gl.unmap_buffer)(GL_PIXEL_UNPACK_BUFFER) == 0 {
                (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0);
                slot.capacity = 0;
                gl.drain_errors();
                return None;
            }
        }
        // A buffer's first (or a bigger) storage is checked; restaging a
        // buffer of that size is routine (a failed map shows as null).
        let staged = if grown {
            gl.check("upload buffer staging")
        } else {
            gl.check_routine("upload buffer staging")
        };
        if staged.is_err() {
            unsafe { (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0) };
            self.disable(gl, "staging failed");
            return None;
        }
        Some((index, offsets))
    }

    /// The first slot from `next` on that the GPU no longer reads (its
    /// fence signalled, or never fenced) and `true`; else (all in flight)
    /// `next` and `false`, to be orphaned. Fences are polled with a zero
    /// timeout: this never waits.
    fn free_slot(&mut self, gl: &GlApi) -> (usize, bool) {
        for k in 0..UPLOAD_SLOTS {
            let index = (self.next + k) % UPLOAD_SLOTS;
            let slot = &mut self.slots[index];
            if slot.fence.is_null() {
                return (index, true);
            }
            let status = unsafe { (gl.client_wait_sync)(slot.fence, 0, 0) };
            if status == GL_ALREADY_SIGNALED || status == GL_CONDITION_SATISFIED {
                unsafe { (gl.delete_sync)(slot.fence) };
                slot.fence = std::ptr::null_mut();
                return (index, true);
            }
        }
        let index = self.next;
        let slot = &mut self.slots[index];
        // Orphaned below: the old storage's fence no longer matters.
        unsafe { (gl.delete_sync)(slot.fence) };
        slot.fence = std::ptr::null_mut();
        (index, false)
    }

    /// Fences `slot` after the texture updates that read it. Without a
    /// fence (the driver refused one) the slot is orphaned on its next use.
    fn fence(&mut self, gl: &GlApi, slot: usize) {
        let slot = &mut self.slots[slot];
        unsafe {
            if !slot.fence.is_null() {
                (gl.delete_sync)(slot.fence);
            }
            slot.fence = (gl.fence_sync)(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
        }
        if slot.fence.is_null() {
            slot.capacity = 0;
            gl.drain_errors();
        }
    }

    fn disable(&mut self, gl: &GlApi, why: &str) {
        log::debug!("dmabuf_egl: CPU uploads from client memory: {why}");
        gl.drain_errors();
        self.delete(gl);
        self.disabled = true;
    }

    /// Deletes the buffers and their fences (context current).
    fn delete(&mut self, gl: &GlApi) {
        for slot in &mut self.slots {
            unsafe {
                if !slot.fence.is_null() {
                    (gl.delete_sync)(slot.fence);
                }
                if slot.buffer != 0 {
                    (gl.delete_buffers)(1, &slot.buffer);
                }
            }
            *slot = UploadSlot::default();
        }
        self.next = 0;
    }
}

/// Uploads `plane` into `tex` on texture `unit` (creating the texture on
/// first use). Expects [`UnpackState::reset`] state; `staged` is the
/// plane's offset in the bound pixel-unpack buffer ([`UploadRing::stage`]),
/// `None` to read client memory (no buffer bound). With `tex_storage` new
/// storage is immutable (`glTexStorage2D`: the driver never re-checks the
/// texture's completeness or reallocates it behind a draw); a size or
/// format change then replaces the texture.
fn upload_plane(
    gl: &GlApi,
    tex: &mut CpuTexture,
    unit: GLenum,
    plane: &PlaneUpload,
    staged: Option<usize>,
    tex_storage: bool,
) -> Result<()> {
    let storage_fits = tex.id != 0
        && tex.internal == plane.internal
        && tex.width == plane.width
        && tex.height == plane.height;
    let mut immutable = tex.immutable;
    unsafe {
        (gl.active_texture)(unit);
        if !storage_fits && tex.id != 0 && tex.immutable {
            // Immutable storage cannot be respecified: a new texture.
            (gl.delete_textures)(1, &tex.id);
            tex.id = 0;
            immutable = false;
        }
        if tex.id == 0 {
            (gl.gen_textures)(1, &mut tex.id);
            (gl.bind_texture)(GL_TEXTURE_2D, tex.id);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            tex.filter = 0;
        } else {
            (gl.bind_texture)(GL_TEXTURE_2D, tex.id);
        }
        if tex.filter != plane.filter {
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, plane.filter);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, plane.filter);
            tex.filter = plane.filter;
        }
        (gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, plane.row_length);
        let (w, h) = (plane.width as GLsizei, plane.height as GLsizei);
        let pixels = match staged {
            Some(offset) => offset as *const c_void,
            None => plane.data.as_ptr().cast::<c_void>(),
        };
        match (
            storage_fits,
            tex_storage.then_some(gl.tex_storage_2d).flatten(),
        ) {
            (true, _) => {
                (gl.tex_sub_image_2d)(GL_TEXTURE_2D, 0, 0, 0, w, h, plane.format, plane.ty, pixels);
            }
            (false, Some(tex_storage_2d)) => {
                tex_storage_2d(GL_TEXTURE_2D, 1, plane.internal as GLenum, w, h);
                // Whether or not it worked, never respecify this texture.
                immutable = true;
                (gl.tex_sub_image_2d)(GL_TEXTURE_2D, 0, 0, 0, w, h, plane.format, plane.ty, pixels);
            }
            (false, None) => {
                (gl.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    plane.internal,
                    w,
                    h,
                    0,
                    plane.format,
                    plane.ty,
                    pixels,
                );
            }
        }
    }
    // New storage is always checked (a refused format falls back: 16-bit
    // P010 to byte-split, staged to client memory); refilling storage that
    // took a picture already is routine.
    let result = if storage_fits {
        gl.check_routine("CPU plane upload")
    } else {
        gl.check("CPU plane upload")
    };
    *tex = match result {
        Ok(()) => CpuTexture {
            id: tex.id,
            internal: plane.internal,
            width: plane.width,
            height: plane.height,
            immutable,
            filter: tex.filter,
        },
        // Unknown storage after a failed upload: reallocate next time.
        Err(_) => CpuTexture {
            id: tex.id,
            immutable,
            filter: tex.filter,
            ..CpuTexture::default()
        },
    };
    result
}

/// Allocates `width` x `height` RGBA8 storage for the texture bound to
/// `GL_TEXTURE_2D`: immutable through `tex_storage` when given.
///
/// # Safety
/// A context is current and a texture is bound to `GL_TEXTURE_2D`.
unsafe fn alloc_rgba8(gl: &GlApi, tex_storage: Option<PfnTexStorage2d>, width: u32, height: u32) {
    let (w, h) = (width as GLsizei, height as GLsizei);
    match tex_storage {
        Some(tex_storage_2d) => tex_storage_2d(GL_TEXTURE_2D, 1, GL_RGBA8 as GLenum, w, h),
        None => (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA8,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            std::ptr::null(),
        ),
    }
}

/// `u_field` of a progressive draw.
const NO_FIELD: [GLfloat; 3] = [0.0, 1.0, 1.0];

/// Field-rate deinterlacing of zero-copy frames: each interlaced frame
/// shows its first field, then (when the host redraws it half a frame
/// period later, see [`EglDmaBufRenderer::next_field_redraw`]) its second
/// one. The period is the PTS step between frames.
#[derive(Debug, Default, Clone, Copy)]
struct FieldClock {
    pts: Option<f64>,
    shown_at: Option<Instant>,
    /// Frame period in seconds, 0 until two frames were seen.
    period: f64,
}

impl FieldClock {
    /// Whether the second field of the frame at `pts` is due at `now`
    /// (a new frame starts on its first field).
    fn second_field(&mut self, pts: f64, now: Instant) -> bool {
        if self.pts != Some(pts) {
            if let Some(prev) = self.pts {
                let step = pts - prev;
                // 10..120 frames a second; a seek or a drop keeps the old one.
                if (1.0 / 120.0..=0.1).contains(&step) {
                    self.period = step;
                }
            }
            self.pts = Some(pts);
            self.shown_at = Some(now);
            return false;
        }
        self.due_at().is_some_and(|due| now >= due)
    }

    /// When the current frame's second field is due.
    fn due_at(&self) -> Option<Instant> {
        let shown = self.shown_at?;
        (self.period > 0.0).then(|| shown + std::time::Duration::from_secs_f64(self.period / 2.0))
    }
}

/// Uniform values of one draw besides the program.
struct DrawSpec {
    geo: DmaBufGeometry,
    /// Shader `u_format`: 0 = 8-bit Y'CbCr, 1 = RGBA8, 2 = P010.
    format: GLint,
    color_space: ColorSpace,
    transfer: TransferFunction,
    color_range: ColorRange,
    hdr_metadata: HdrMetadata,
    /// This frame's luminance analysis, when it ran.
    analysis: Option<HdrAnalysis>,
    /// `u_yuv_size`: the coded size of a [`Sampler::Yuv`] image.
    yuv_size: Option<[GLfloat; 2]>,
    /// Where the chroma samples sit (`u_chroma_shift`).
    chroma_location: ChromaLocation,
    /// `u_field`: the kept field's mode (0 = none, 1 = even rows, 2 = odd
    /// rows) and the coded luma / chroma rows.
    field: [GLfloat; 3],
    /// The frame's Dolby Vision reshaping (IPT-PQ-c2 pictures only).
    dovi: Option<std::sync::Arc<crate::DoviReshape>>,
}

/// The Dolby Vision reshaping block on [`DOVI_BINDING`]: a uniform buffer
/// of [`crate::bitstream::dovi_rpu::DOVI_GPU_VEC4S`] `vec4`s (std140 packs
/// a `vec4` array tightly) holding the last drawn frame's
/// [`crate::DoviReshape::gpu_data`].
#[derive(Debug, Default)]
struct DoviTable {
    buffer: GLuint,
    /// What the buffer holds; empty before the first upload.
    data: Vec<[f32; 4]>,
    /// The driver refused the buffer: Dolby Vision draws without
    /// reshaping.
    failed: bool,
}

/// What the luminance analysis of an HDR frame hands to the draw.
#[derive(Debug, Clone, Copy)]
struct HdrAnalysis {
    /// Source peak for the tone curve, when dynamic peak detection is on.
    peak_nits: Option<f32>,
    /// `u_contrast_recovery` (the grid on [`LUMA_UNIT`] holds this frame).
    contrast_recovery: f32,
}

/// The persistent luminance grid: an RGBA8 texture of [`LUMA_GRID`]
/// texels (plain GLES 3.0 colour-renderable format, no extension needed)
/// and its framebuffer.
#[derive(Debug, Default)]
struct LumaGrid {
    fbo: GLuint,
    texture: GLuint,
}

/// Slots in the asynchronous luminance readback ring: a slot is read back
/// (mapped) at the earliest two frames after it was written, when its
/// fence has signalled, so live playback never waits on the GPU.
const READBACK_SLOTS: usize = 3;

/// One pixel-pack buffer of the readback ring and the fence that says the
/// GPU has written it.
#[derive(Debug)]
struct ReadbackSlot {
    pbo: GLuint,
    fence: GLsync,
    /// [`LumaReadback::epoch`] the grid in `pbo` belongs to.
    epoch: u64,
}

/// Asynchronous readback of the [`LUMA_GRID`] through pixel-pack buffers:
/// `glReadPixels` into a buffer returns at once, and the grid is mapped a
/// frame or two later, once its fence has signalled, so the CPU never
/// waits for the decoder fence or the GPU (a full pipeline drain on tile
/// renderers), not even on the first HDR frame of a stream. Without
/// buffers (zero ids) every readback is synchronous.
#[derive(Debug, Default)]
struct LumaReadback {
    slots: Vec<ReadbackSlot>,
    /// Next slot to write.
    next: usize,
    /// Bumped by every reset: grids of older epochs are dropped unread.
    epoch: u64,
}

/// How [`EglDmaBufRenderer::run_analysis`] reads the luminance grid back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readback {
    /// GPU only (contrast recovery samples the grid texture).
    None,
    /// `glReadPixels` into memory now: exact, but waits for the GPU.
    Sync,
    /// Into the [`LumaReadback`] ring; earlier frames' grids come back.
    Async,
}

impl LumaReadback {
    /// Forgets queued grids (they are dropped, fences and all, on the next
    /// readback, when a context is current).
    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Slot indices from the oldest write to the newest.
    fn age_order(&self) -> impl Iterator<Item = usize> + '_ {
        let n = self.slots.len();
        (0..n).map(move |i| (self.next + i) % n)
    }
}

/// Zero-copy NV12 / P010 DMA-BUF presenter on EGL + OpenGL ES 3.
///
/// Not `Send`: GL contexts belong to one thread.
pub struct EglDmaBufRenderer {
    /// `None` on a CGL context (macOS).
    egl: Option<&'static EglApi>,
    gl: &'static GlApi,
    display: EglDisplay,
    info: EglDmaBufProbe,
    flavor: GlFlavor,
    program: Program,
    external_program: Option<Program>,
    /// The plain [`Sampler::Yuv`] program (Android with
    /// `GL_EXT_YUV_target`; `None` elsewhere or when the driver refused it).
    yuv_program: Option<Program>,
    vao: GLuint,
    y_tex: GLuint,
    uv_tex: GLuint,
    ext_tex: GLuint,
    target: Target,
    nv12_path: Option<DmaBufImportPath>,
    p010_path: Option<DmaBufImportPath>,
    /// CPU frames: luma (or RGBA) and chroma textures.
    cpu_y: CpuTexture,
    cpu_uv: CpuTexture,
    /// CPU P010 uploads as `R16`/`RG16`; false without
    /// `GL_EXT_texture_norm16` or after the driver refused them, and then
    /// P010 uploads byte-split as `RG8`/`RGBA8` ([`P010_RG8_LUMA`]), still
    /// 10 bits.
    cpu_p010_norm16: bool,
    /// Staging buffers of CPU uploads.
    upload_ring: UploadRing,
    /// The CPU frame whose planes `cpu_y` / `cpu_uv` hold now, with the
    /// `cpu_p010_norm16` it was uploaded under and its shader `u_format`:
    /// redrawing the same picture skips the upload.
    last_upload: Option<(UploadIdentity, bool, GLint)>,
    /// CPU frames actually uploaded (redraws that skipped it not counted).
    cpu_uploads: u64,
    /// Nobody else draws with this GL context (the renderer's own headless
    /// context by default): the caller's GL state is neither read back nor
    /// restored around each draw, which saves ~25 `glGet*` round trips (each
    /// a `glthread` sync on Mesa) per frame.
    exclusive_context: bool,
    peak_nits: Option<f32>,
    /// Picture controls, sharpening, debanding and HDR mapping (clamped).
    settings: VideoRenderSettings,
    /// Shader variants built on first use (`None`: the driver refused
    /// it), besides the plain `program` / `external_program` built at
    /// init: display programs with optional stages and the luminance
    /// analysis programs.
    variants: Vec<(ShaderKey, Option<Program>)>,
    /// Luminance grid; zero ids when the driver refused it or before the
    /// first luminance analysis.
    luma: LumaGrid,
    /// Dolby Vision reshaping table, made on the first frame with an RPU.
    dovi_table: RefCell<DoviTable>,
    /// The luminance grid was set up (or refused): it comes with the first
    /// analysis program.
    luma_tried: bool,
    /// Draw with the full uber-shader whatever the frame needs (the tests
    /// compare every variant with it).
    full_shader_only: bool,
    /// Settings / transfer pairs [`Self::warm_up`] built the programs of.
    warmed: Vec<(VideoRenderSettings, TransferFunction)>,
    /// Programs being compiled on the driver's threads
    /// (`GL_KHR_parallel_shader_compile`), oldest first: specialised
    /// display programs, and variants started ahead of the draw that
    /// needs them.
    pending: Vec<(ShaderKey, PendingProgram)>,
    /// Draw with programs specialised on the stream's modes
    /// ([`SpecConsts`]) once the driver has built them in the background.
    /// Needs parallel shader compiles (never a stall); off on software GL.
    specialize: bool,
    /// Build specialised programs synchronously on first use (tests: a
    /// deterministic program choice).
    specialize_sync: bool,
    /// Bit depth of the framebuffers `render_*_to_current_fb*` draw into,
    /// as set by [`set_output_depth`](Self::set_output_depth).
    output_depth: Option<u8>,
    /// Bit depth read from the first current framebuffer drawn into, when
    /// none was set (10-bit fixed-point targets; anything else stays 8).
    detected_depth: Option<u8>,
    /// `u_dither_lsb` of the draw in progress.
    draw_dither_lsb: f32,
    /// The framebuffer the draw in progress renders into, when the
    /// renderer bound it itself (offscreen): the luminance analysis binds
    /// it back without asking GL.
    draw_fb: Option<GLuint>,
    /// Asynchronous readback ring of the luminance grid.
    readback: LumaReadback,
    /// Read the luminance grid back synchronously (offscreen captures,
    /// where the result must not depend on earlier frames' timing).
    sync_analysis: bool,
    /// Temporal state of dynamic peak detection.
    peak_tracker: PeakTracker,
    /// Smoothed scene peak of the last HDR frame (dynamic peak on).
    dynamic_peak: Option<f32>,
    /// The last HDR frame was tone-mapped to the static peak because no
    /// grid of its stream had come back yet (live playback reads the first
    /// frames' grids back asynchronously).
    peak_pending: bool,
    /// Size and transfer of the last analysed stream: a change resets the
    /// tracker.
    analysis_stream: Option<(u32, u32, TransferFunction)>,
    /// The picture measured last, and how.
    analysed: Option<((u64, u64), Readback)>,
    /// Which field of an interlaced zero-copy frame to show now.
    field_clock: FieldClock,
    live_images: usize,
    /// Diagnostics of the last draw (set from `&self` in `draw_with`).
    draw_info: Cell<DrawInfo>,
    /// GPU timing of draws; `None` without timer queries.
    gpu_timer: Option<GpuTimer>,
    /// DMA-BUFs can be imported (`EGL_EXT_image_dma_buf_import`,
    /// `eglCreateImageKHR`, `glEGLImageTargetTexture2DOES`, Linux), or on
    /// Android `AHardwareBuffer`s (see [`Self::dmabuf_import_gap`]). CPU
    /// frames draw either way.
    dmabuf_import: bool,
    /// A software / paravirtual GL (SwiftShader, Apple Software Renderer,
    /// ...; see [`is_software_gl`]): the heavy passes stay off
    /// ([`VideoRenderSettings::without_heavy_passes`]).
    reduced_quality: bool,
    /// Android: EGLImages of the decoder's `AHardwareBuffer`s, reused
    /// across draws (see [`ImageCache`]).
    #[cfg(target_os = "android")]
    native_images: ImageCache<NativeImage>,
    /// Android: consecutive failed hardware-buffer draws.
    #[cfg(target_os = "android")]
    hardware_buffer_failures: DrawFailures,
    /// Linux: EGLImages of the decoder surfaces' DMA-BUFs, reused across
    /// draws (see [`DmaBufImages`]). Sized for a VA-API pool (DPB, current,
    /// spare and the frames held downstream).
    #[cfg(target_os = "linux")]
    dmabuf_images: ImageCache<DmaBufImages>,
    /// The EGL context current when the renderer attached to a caller's
    /// (`new_in_current_gl_context`); null for an owned or CGL context.
    /// Another context current later is refused rather than drawn into.
    attached_context: EglContext,
    /// A render call failed: the next one drains the GL error flags first
    /// (see [`Self::drain_stale_errors`]).
    stale_errors: Cell<bool>,
    /// GPU timer queries forced on ([`Self::set_gpu_timing`]).
    gpu_timing: bool,
    /// When [`Self::draw_info`] was last asked for: timing runs while
    /// someone reads it (a stats overlay, a profile).
    timing_wanted_at: Cell<Option<Instant>>,
    /// Dropped last: GL objects are deleted in `Drop::drop` first.
    owned: Option<OwnedContext>,
}

impl std::fmt::Debug for EglDmaBufRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EglDmaBufRenderer")
            .field("info", &self.info)
            .field("owns_context", &self.owned.is_some())
            .field("nv12_path", &self.nv12_path)
            .field("p010_path", &self.p010_path)
            .field("cpu_p010_norm16", &self.cpu_p010_norm16)
            .field("exclusive_context", &self.exclusive_context)
            .field("dmabuf_import", &self.dmabuf_import)
            .field("reduced_quality", &self.reduced_quality)
            .finish_non_exhaustive()
    }
}

impl EglDmaBufRenderer {
    /// Creates a renderer with its own surfaceless EGL display and GLES 3
    /// context, for offscreen rendering ([`render_dmabuf_to_fbo`]), tests
    /// and benchmarks. The context is made current around each call and the
    /// caller's previous binding restored.
    ///
    /// [`render_dmabuf_to_fbo`]: Self::render_dmabuf_to_fbo
    pub fn new_headless() -> Result<Self> {
        let egl = egl_api()?;
        let gl = gl_api()?;
        let owned = OwnedContext::new_headless(egl)?;
        let display = owned.display.raw;
        let platform = owned.display.platform;
        let _current = CurrentGuard::bind(egl, display, owned.context)?;
        let (info, flavor) = collect_probe(Some(egl), gl, display, platform);
        Self::build(Some(egl), gl, display, info, flavor, Some(owned))
    }

    /// Attaches to the GL / GLES context current on this thread (a GTK
    /// `GLArea`, a winit + EGL window, ...). `egl_display` is that context's
    /// `EGLDisplay`; null means `eglGetCurrentDisplay()`.
    ///
    /// # Safety
    /// An EGL context on `egl_display` must be current on this thread, now
    /// and for every later call on the renderer including its drop, and
    /// `egl_display` must stay initialised for the renderer's lifetime.
    pub unsafe fn new_in_current_gl_context(egl_display: *mut libc::c_void) -> Result<Self> {
        let egl = egl_api()?;
        let gl = gl_api()?;
        if (egl.get_current_context)().is_null() {
            return Err(render_err("no EGL context is current on this thread"));
        }
        let display = if egl_display.is_null() {
            (egl.get_current_display)()
        } else {
            egl_display
        };
        if display.is_null() {
            return Err(render_err("no EGL display"));
        }
        let (info, flavor) = collect_probe(Some(egl), gl, display, "current");
        #[cfg(target_os = "linux")]
        crate::hwdec::set_drawing_card(egl.card_of(display));
        let mut renderer = Self::build(Some(egl), gl, display, info, flavor, None)?;
        renderer.attached_context = (egl.get_current_context)();
        Ok(renderer)
    }

    /// Attaches to the desktop OpenGL context current on this thread
    /// through CGL (an `NSOpenGLContext`, a `CAOpenGLLayer`, ...). Only CPU
    /// frames draw (macOS has no DMA-BUFs); GL entry points come from
    /// `OpenGL.framework`.
    ///
    /// # Safety
    /// A CGL context (3.2 core profile or later) must be current on this
    /// thread, now and for every later call on the renderer including its
    /// drop.
    #[cfg(target_os = "macos")]
    pub unsafe fn new_in_current_cgl_context() -> Result<Self> {
        let cgl = cgl_api()?;
        if !cgl.has_current_context() {
            return Err(render_err("no CGL context is current on this thread"));
        }
        let gl = cgl_gl_api()?;
        let (info, flavor) = collect_probe(None, gl, std::ptr::null_mut(), "cgl");
        Self::build(None, gl, std::ptr::null_mut(), info, flavor, None)
    }

    fn build(
        egl: Option<&'static EglApi>,
        gl: &'static GlApi,
        display: EglDisplay,
        info: EglDmaBufProbe,
        flavor: GlFlavor,
        owned: Option<OwnedContext>,
    ) -> Result<Self> {
        // GL reads 16-bit texels in host order; P010 is little-endian.
        let cpu_p010_norm16 = info.has_r16_norm && cfg!(target_endian = "little");
        let reduced_quality = is_software_gl(&info.gl_renderer);
        if reduced_quality {
            log::info!(
                "dmabuf_egl: software / paravirtual GL ({}): heavy passes off",
                info.gl_renderer
            );
        }
        let settings = if reduced_quality {
            VideoRenderSettings::default().without_heavy_passes()
        } else {
            VideoRenderSettings::default()
        };
        let mut renderer = Self {
            egl,
            gl,
            display,
            info,
            flavor,
            program: Program::default(),
            external_program: None,
            yuv_program: None,
            vao: 0,
            y_tex: 0,
            uv_tex: 0,
            ext_tex: 0,
            target: Target::default(),
            nv12_path: None,
            p010_path: None,
            cpu_y: CpuTexture::default(),
            cpu_uv: CpuTexture::default(),
            cpu_p010_norm16,
            upload_ring: UploadRing::default(),
            last_upload: None,
            cpu_uploads: 0,
            exclusive_context: owned.is_some(),
            peak_nits: None,
            settings,
            variants: Vec::new(),
            luma: LumaGrid::default(),
            dovi_table: RefCell::default(),
            luma_tried: false,
            full_shader_only: false,
            warmed: Vec::new(),
            pending: Vec::new(),
            specialize: flavor.parallel_compile && !reduced_quality,
            specialize_sync: false,
            output_depth: None,
            detected_depth: None,
            draw_dither_lsb: dither_lsb(8),
            draw_fb: None,
            readback: LumaReadback::default(),
            sync_analysis: false,
            peak_tracker: PeakTracker::default(),
            dynamic_peak: None,
            peak_pending: false,
            analysis_stream: None,
            analysed: None,
            field_clock: FieldClock::default(),
            live_images: 0,
            draw_info: Cell::new(DrawInfo::default()),
            gpu_timer: None,
            dmabuf_import: false,
            reduced_quality,
            #[cfg(target_os = "android")]
            native_images: ImageCache::default(),
            #[cfg(target_os = "linux")]
            dmabuf_images: ImageCache::with_capacity(32),
            attached_context: std::ptr::null_mut(),
            stale_errors: Cell::new(false),
            gpu_timing: false,
            timing_wanted_at: Cell::new(None),
            #[cfg(target_os = "android")]
            hardware_buffer_failures: DrawFailures::default(),
            owned,
        };
        // On error `renderer` drops and deletes what was created so far.
        renderer.init_gl()?;
        Ok(renderer)
    }

    /// Why zero-copy pictures cannot be imported here, if they cannot. On
    /// Android they are `AHardwareBuffer`s instead of DMA-BUFs: they need
    /// `EGL_ANDROID_get_native_client_buffer`,
    /// `EGL_ANDROID_image_native_buffer`, `eglCreateImageKHR`,
    /// `glEGLImageTargetTexture2DOES` and `samplerExternalOES` in ESSL 3
    /// (and, checked at init, a program that samples them).
    #[cfg(target_os = "android")]
    fn dmabuf_import_gap(&self) -> Option<&'static str> {
        if !self.flavor.native_buffer {
            return Some(
                "EGL lacks EGL_ANDROID_get_native_client_buffer / EGL_ANDROID_image_native_buffer",
            );
        }
        let Some(egl) = self.egl else {
            return Some("no EGL");
        };
        if egl.get_native_client_buffer.is_none() {
            return Some("EGL lacks eglGetNativeClientBufferANDROID");
        }
        if egl.create_image_khr.is_none() || egl.destroy_image_khr.is_none() {
            return Some("EGL lacks eglCreateImageKHR / eglDestroyImageKHR");
        }
        if self.gl.egl_image_target_texture_2d_oes.is_none() {
            return Some("GL lacks glEGLImageTargetTexture2DOES");
        }
        if !self.flavor.external_essl3 {
            return Some("GL lacks GL_OES_EGL_image_external_essl3");
        }
        None
    }

    /// Why DMA-BUFs cannot be imported here, if they cannot.
    #[cfg(not(target_os = "android"))]
    fn dmabuf_import_gap(&self) -> Option<&'static str> {
        if !cfg!(target_os = "linux") {
            return Some("DMA-BUF import is Linux-only");
        }
        if !self.info.has_dmabuf_import {
            return Some("EGL lacks EGL_EXT_image_dma_buf_import");
        }
        if self
            .egl
            .is_none_or(|egl| egl.create_image_khr.is_none() || egl.destroy_image_khr.is_none())
        {
            return Some("EGL lacks eglCreateImageKHR / eglDestroyImageKHR");
        }
        if self.gl.egl_image_target_texture_2d_oes.is_none() {
            return Some("GL lacks glEGLImageTargetTexture2DOES");
        }
        None
    }

    fn init_gl(&mut self) -> Result<()> {
        match self.dmabuf_import_gap() {
            None => self.dmabuf_import = true,
            Some(why) => log::info!("dmabuf_egl: {why}; drawing CPU frames only"),
        }
        let gl = self.gl;
        gl.drain_errors();
        let saved = SavedState::capture(gl, false);
        let result = (|| {
            // Only the plain programs (bilinear SDR) are built up front; the
            // stages a frame needs (HDR, bicubic, sharpening / debanding,
            // Oklab, contrast recovery) and the luminance analysis come in
            // variants built on first use (see `variant`).
            if self.flavor.parallel_compile {
                if let Some(threads) = gl.max_shader_compiler_threads {
                    // 0xFFFFFFFF: as many compiler threads as the driver likes.
                    unsafe { threads(u32::MAX) };
                    gl.drain_errors();
                }
            }
            // Both programs are handed to the compiler before either is
            // checked, so with parallel compiles they build side by side.
            let plain = start_program(
                gl,
                self.flavor.gles,
                ShaderKey::display(false, ShaderFeatures::NONE),
            );
            let external = self
                .flavor
                .external_essl3
                .then(|| start_program(gl, true, ShaderKey::display(true, ShaderFeatures::NONE)));
            // Raw Y'CbCr sampling serves the Android hardware buffers only.
            let yuv = (cfg!(target_os = "android") && self.dmabuf_import && self.flavor.yuv_target)
                .then(|| {
                    start_program(
                        gl,
                        true,
                        ShaderKey::display(Sampler::Yuv, ShaderFeatures::NONE),
                    )
                });
            let plain = plain.and_then(|p| finish_program(gl, p));
            match external.map(|e| e.and_then(|e| finish_program(gl, e))) {
                Some(Ok(p)) => self.external_program = Some(p),
                Some(Err(e)) => log::debug!("dmabuf_egl: external OES program unavailable: {e}"),
                None => {}
            }
            match yuv.map(|e| e.and_then(|e| finish_program(gl, e))) {
                Some(Ok(p)) => self.yuv_program = Some(p),
                Some(Err(e)) => {
                    log::warn!("dmabuf_egl: GL_EXT_YUV_target program unavailable: {e}");
                    gl.drain_errors();
                }
                None => {}
            }
            self.program = plain?;
            self.gpu_timer = GpuTimer::load(gl, self.flavor);
            unsafe {
                (gl.gen_vertex_arrays)(1, &mut self.vao);
                let mut textures = [0; 3];
                (gl.gen_textures)(3, textures.as_mut_ptr());
                [self.y_tex, self.uv_tex, self.ext_tex] = textures;
                for (tex, target) in [
                    (self.y_tex, GL_TEXTURE_2D),
                    (self.uv_tex, GL_TEXTURE_2D),
                    (self.ext_tex, GL_TEXTURE_EXTERNAL_OES),
                ] {
                    if target == GL_TEXTURE_EXTERNAL_OES && !self.has_external_program() {
                        continue;
                    }
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(target, tex);
                    (gl.tex_parameteri)(target, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                    (gl.tex_parameteri)(target, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                    (gl.tex_parameteri)(target, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                    (gl.tex_parameteri)(target, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                }
            }
            gl.check("texture setup")
        })();
        saved.restore(gl);
        // Android: the hardware buffers need a program that samples them.
        #[cfg(target_os = "android")]
        if self.dmabuf_import && !self.has_external_program() {
            log::info!("dmabuf_egl: no external image program; drawing CPU frames only");
            self.dmabuf_import = false;
        }
        if result.is_ok() {
            log::debug!(
                "dmabuf_egl: {} on {} ({}), external OES program: {}",
                self.info.gl_version,
                self.info.gl_renderer,
                self.info.egl_platform,
                self.external_program.is_some()
            );
            #[cfg(target_os = "android")]
            log::info!(
                "dmabuf_egl: AHardwareBuffer import {}, GL_EXT_YUV_target program {}, native fences {}",
                self.dmabuf_import,
                self.yuv_program.is_some(),
                self.flavor.native_fence
            );
            // Dolby Vision Profile 5 draws zero-copy only through the raw
            // Y'CbCr program: without it the decoder routes those streams
            // (and only those) through system memory.
            #[cfg(target_os = "android")]
            crate::hwdec::android_image::set_yuv_target_supported(self.supports_yuv_target());
        }
        result
    }

    /// A program samples `GL_TEXTURE_EXTERNAL_OES` images (driver-converted
    /// or raw Y'CbCr).
    fn has_external_program(&self) -> bool {
        self.external_program.is_some() || self.yuv_program.is_some()
    }

    /// The plain program of `sampler`, if it was built.
    fn base_program(&self, sampler: Sampler) -> Option<Program> {
        match sampler {
            Sampler::Planes => Some(self.program),
            Sampler::External => self.external_program,
            Sampler::Yuv => self.yuv_program,
        }
    }

    /// Whether hardware-buffer pictures can be sampled as raw Y'CbCr
    /// (Android with `GL_EXT_YUV_target` and its program built; always
    /// false elsewhere). Without it the driver converts Y'CbCr to R'G'B',
    /// which cannot draw Dolby Vision IPT-PQ-c2 (profile 5): a decoder
    /// should send such streams through system memory instead.
    pub fn supports_yuv_target(&self) -> bool {
        self.dmabuf_import && self.yuv_program.is_some()
    }

    /// What EGL and GL offer in this renderer's context.
    pub fn info(&self) -> &EglDmaBufProbe {
        &self.info
    }

    /// Whether the renderer created (and will destroy) its own context.
    pub fn owns_context(&self) -> bool {
        self.owned.is_some()
    }

    /// Declares whether anything besides this renderer draws with its GL
    /// context. Exclusive (the default for the renderer's own headless
    /// context, never for an attached one): the draw sets the state it
    /// needs without first reading the caller's back (bindings, viewport,
    /// caps, scissor, clear colour, unpack and pack state, ~25 `glGet*`
    /// calls per frame, each a pipeline sync under Mesa's `glthread`), and
    /// leaves it set afterwards. Shared: that state is captured and
    /// restored around every call, so a toolkit (GTK `GLArea`, Flutter)
    /// can keep drawing with its own.
    pub fn set_exclusive_context(&mut self, exclusive: bool) {
        self.exclusive_context = exclusive;
    }

    /// See [`set_exclusive_context`](Self::set_exclusive_context).
    pub fn exclusive_context(&self) -> bool {
        self.exclusive_context
    }

    /// Declares the bit depth per channel of the framebuffers the
    /// `render_*_to_current_fb*` calls draw into, so the dither that keeps
    /// gradients from banding is one LSB of *that* target:
    ///
    /// * `8` (and anything below 9): RGBA8, ±1/255 (the default);
    /// * `10` (9 to 15): an `RGB10_A2` / HDR10 surface, ±1/1023, so a 10-bit
    ///   picture keeps its precision instead of carrying 8-bit dither noise
    ///   (±4 codes at 10 bits);
    /// * `16` and up: a floating-point target (macOS EDR `RGBA16F`), no
    ///   dither at all.
    ///
    /// Until this is called the depth is read once from the framebuffer
    /// bound at the first current-framebuffer draw: a 10-bit fixed-point
    /// target is detected as 10, anything else (float included) as 8.
    /// Offscreen renders (`render_*_to_fbo`, an RGBA8 target) always
    /// dither for 8 bits.
    pub fn set_output_depth(&mut self, bits: u8) {
        self.output_depth = Some(bits);
    }

    /// The bit depth the current-framebuffer draws dither for: the one set
    /// with [`set_output_depth`](Self::set_output_depth), else the detected
    /// one, else 8.
    pub fn output_depth(&self) -> u8 {
        self.output_depth.or(self.detected_depth).unwrap_or(8)
    }

    /// Prepares a draw into the framebuffer bound now: its dither depth
    /// (detected on the first such draw unless set) and no known target.
    fn begin_current_fb_draw(&mut self) {
        if self.output_depth.is_none() && self.detected_depth.is_none() {
            self.detected_depth = Some(self.detect_target_depth().unwrap_or(8));
            log::debug!(
                "dmabuf_egl: current framebuffer dithered for {} bits",
                self.output_depth()
            );
        }
        self.draw_dither_lsb = dither_lsb(self.output_depth());
        self.draw_fb = None;
    }

    /// Prepares a draw into the renderer's own RGBA8 target (bound now).
    fn begin_offscreen_draw(&mut self) {
        self.draw_dither_lsb = dither_lsb(8);
        self.draw_fb = Some(self.target.fbo);
    }

    /// Bits per channel of the bound draw framebuffer's colour buffer:
    /// `Some(10)` for a 10-bit fixed-point one, `Some(8)` for anything
    /// else (a float target included: only an explicit
    /// [`set_output_depth`](Self::set_output_depth) turns the dither off),
    /// `None` when GL cannot say. Runs once per renderer.
    fn detect_target_depth(&self) -> Option<u8> {
        let gl = self.gl;
        let query = gl.get_framebuffer_attachment_parameteriv?;
        let fb = gl.integer(GL_DRAW_FRAMEBUFFER_BINDING);
        let attachment = match (fb, self.flavor.gles) {
            (0, true) => GL_BACK,
            (0, false) => GL_BACK_LEFT,
            _ => GL_COLOR_ATTACHMENT0,
        };
        let (mut red, mut kind) = (0, 0);
        unsafe {
            query(
                GL_DRAW_FRAMEBUFFER,
                attachment,
                GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,
                &mut red,
            );
            query(
                GL_DRAW_FRAMEBUFFER,
                attachment,
                GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE,
                &mut kind,
            );
        }
        if gl.check("framebuffer depth query").is_err() || red <= 0 {
            return None;
        }
        Some(if kind as GLenum != GL_FLOAT && red == 10 {
            10
        } else {
            8
        })
    }

    /// The caller's GL state a draw touches, unless the context is
    /// exclusive; put back with [`restore_state`]. `offscreen` adds the
    /// framebuffer bindings and pack state an offscreen draw and readback
    /// change.
    fn save_state(&self, with_external: bool, offscreen: bool) -> Option<CallerState> {
        if self.exclusive_context {
            return None;
        }
        let gl = self.gl;
        Some(CallerState {
            draw: SavedState::capture(gl, with_external),
            offscreen: offscreen.then(|| {
                [
                    gl.integer(GL_DRAW_FRAMEBUFFER_BINDING),
                    gl.integer(GL_READ_FRAMEBUFFER_BINDING),
                    gl.integer(GL_PACK_ALIGNMENT),
                ]
            }),
        })
    }

    /// Whether DMA-BUF frames ([`ZeroCopyFrame`]) can be drawn here; CPU
    /// frames always can.
    pub fn supports_dmabuf_import(&self) -> bool {
        self.dmabuf_import
    }

    /// Whether this is a software / paravirtual GL on which the heavy
    /// passes (high-quality scaling, debanding, sharpening, dynamic peak,
    /// contrast recovery) stay off.
    pub fn reduced_quality(&self) -> bool {
        self.reduced_quality
    }

    /// The import path that worked for `format`, once a frame was drawn.
    pub fn import_path(&self, format: PixelFormat) -> Option<DmaBufImportPath> {
        match format {
            PixelFormat::Nv12 => self.nv12_path,
            PixelFormat::P010 => self.p010_path,
            PixelFormat::Rgba8 => None,
        }
    }

    /// EGL images alive outside the per-buffer cache (0 between calls:
    /// an uncached frame's images are destroyed right after its draw). On
    /// Android the cached hardware-buffer images count too.
    pub fn live_egl_images(&self) -> usize {
        self.live_images.saturating_sub(self.cached_egl_images())
    }

    /// Linux: EGL images kept for the decoder surfaces drawn recently (at
    /// most two per surface, dropped on a size change, after a few idle
    /// seconds, on [`clear_current_fb`](Self::clear_current_fb) and with
    /// the renderer).
    pub fn cached_egl_images(&self) -> usize {
        #[cfg(target_os = "linux")]
        return self.dmabuf_images.values().map(|e| e.images.len()).sum();
        #[cfg(not(target_os = "linux"))]
        0
    }

    /// When an interlaced zero-copy frame drawn last wants a redraw to show
    /// its second field (field-rate deinterlacing); `None` when nothing is
    /// due. A host that redraws only on new frames shows one field per
    /// frame (still deinterlaced, at frame rate).
    pub fn next_field_redraw(&self) -> Option<Instant> {
        let due = self.field_clock.due_at()?;
        (Instant::now() < due).then_some(due)
    }

    /// `u_field` for `frame` in a surface of `coded_rows` luma rows: the
    /// field to show now when the engine marked the frame for
    /// deinterlacing.
    fn field_uniform(&mut self, frame: &ZeroCopyFrame, coded_rows: u32) -> [GLfloat; 3] {
        let Some(order) = frame.deinterlace else {
            self.field_clock = FieldClock::default();
            return NO_FIELD;
        };
        let second = self
            .field_clock
            .second_field(frame.pts_secs, Instant::now());
        let first_parity = u32::from(order == FieldOrder::BottomFieldFirst);
        let parity = first_parity ^ u32::from(second);
        [
            (parity + 1) as GLfloat,
            coded_rows.max(1) as GLfloat,
            coded_rows.div_ceil(2).max(1) as GLfloat,
        ]
    }

    /// Forces the HDR source peak; `None` restores the automatic choice
    /// (HDR10 MaxCLL / mastering peak for PQ, else the per-transfer
    /// default; see [`super::source_peak_nits`]).
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.peak_nits = nits;
    }

    /// Sets the picture controls, CAS sharpening, debanding and HDR
    /// tone-mapping used from the next draw on. Out-of-range or NaN values
    /// are clamped ([`VideoRenderSettings::clamped`]); the default renders
    /// exactly as without settings.
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.settings = settings.clamped();
        if self.reduced_quality {
            self.settings = self.settings.without_heavy_passes();
        }
        if !self.settings.dynamic_peak {
            self.reset_dynamic_peak();
        }
    }

    /// The smoothed scene peak, in nits, that dynamic peak detection
    /// measured on the last HDR frame (at most the metadata / forced /
    /// per-transfer peak). `None` for SDR, passthrough, with
    /// [`VideoRenderSettings::dynamic_peak`] off, before an HDR frame, or
    /// while the first grid of a live stream is still on its way
    /// ([`Self::dynamic_peak_pending`]).
    pub fn dynamic_peak_nits(&self) -> Option<f32> {
        self.dynamic_peak
    }

    /// Forgets the dynamic peak history, so the next HDR frame snaps to its
    /// own peak (after a seek or a stream switch). Stops and SDR frames do
    /// this already.
    pub fn reset_dynamic_peak(&mut self) {
        self.peak_tracker.reset();
        self.readback.reset();
        self.dynamic_peak = None;
        self.peak_pending = false;
        self.analysis_stream = None;
    }

    /// The last HDR frame was drawn live with dynamic peak on before any
    /// grid of its stream came back (the first frame or two of a stream:
    /// live playback never waits for its own grid), so it was tone-mapped
    /// to the static peak (metadata / forced / per-transfer, as with
    /// dynamic peak off). A host that will not draw again soon (paused on
    /// a stream's first picture) can redraw it once the GPU caught up: the
    /// redraw picks the measured peak up.
    pub fn dynamic_peak_pending(&self) -> bool {
        self.peak_pending
    }

    /// The settings in use (already clamped).
    pub fn settings(&self) -> VideoRenderSettings {
        self.settings
    }

    /// How the last picture was drawn: upload or import path and their
    /// CPU cost, the GPU time of a recent draw (when timer queries work)
    /// and the HDR mapping that was active.
    pub fn draw_info(&self) -> DrawInfo {
        // Someone reads the timings: keep the GPU timer running a while.
        self.timing_wanted_at.set(Some(Instant::now()));
        let mut info = self.draw_info.get();
        info.gpu_ms = self.gpu_timer.as_ref().and_then(|t| t.last_ms);
        info
    }

    /// Opens a GPU timer query around the coming draw, if timing works.
    fn gpu_begin(&mut self) -> bool {
        if !self.gpu_timing_wanted() {
            return false;
        }
        let gl = self.gl;
        self.gpu_timer.as_mut().is_some_and(|t| t.begin(gl))
    }

    fn gpu_end(&mut self, began: bool) {
        if began {
            let gl = self.gl;
            if let Some(t) = self.gpu_timer.as_mut() {
                t.end(gl);
            }
        }
    }

    /// Times every draw on the GPU (timer queries) even while nobody reads
    /// [`draw_info`](Self::draw_info). Off by default: timing then runs
    /// only while `draw_info` is being asked for (a stats overlay or a
    /// profile, within the last [`TIMING_LINGER`]), since each query costs
    /// driver round trips on every frame.
    pub fn set_gpu_timing(&mut self, on: bool) {
        self.gpu_timing = on;
    }

    /// Whether draws are being timed now (see [`Self::set_gpu_timing`]).
    fn gpu_timing_wanted(&self) -> bool {
        self.gpu_timing
            || self
                .timing_wanted_at
                .get()
                .is_some_and(|at| at.elapsed() < TIMING_LINGER)
    }

    /// Clears GL error flags left over from before a render call, so its
    /// checks report its own. Each drain is a `glGetError` round trip (a
    /// pipeline sync on threaded drivers), so it runs only where stale
    /// errors can exist: in debug builds, on a context shared with other
    /// GL code, or after one of this renderer's own calls failed.
    fn drain_stale_errors(&self) {
        if cfg!(debug_assertions) || !self.exclusive_context || self.stale_errors.replace(false) {
            self.gl.drain_errors();
        }
    }

    /// A failed render call may leave GL errors behind for the next one.
    fn note_render_result<T>(&self, result: &Result<T>) {
        if result.is_err() {
            self.stale_errors.set(true);
        }
    }

    /// Records the path and CPU costs of the draw being made.
    fn note_draw_path(&self, path: DrawPath, upload_ms: f32, import_ms: f32) {
        let mut info = self.draw_info.get();
        info.path = path;
        info.upload_ms = upload_ms;
        info.import_ms = import_ms;
        self.draw_info.set(info);
    }

    /// Imports `frame` zero-copy, draws it into an offscreen RGBA8
    /// framebuffer of `out_width` x `out_height` and returns the pixels as
    /// tightly packed top-to-bottom RGBA8 rows, gamma-encoded like a window
    /// shows them. The frame's EGL images are destroyed before returning.
    pub fn render_dmabuf_to_fbo(
        &mut self,
        frame: &ZeroCopyFrame,
        out_width: u32,
        out_height: u32,
        fit: FitMode,
    ) -> Result<Vec<u8>> {
        if out_width == 0 || out_height == 0 {
            return Err(render_err("empty render target"));
        }
        let _current = self.bind_owned()?;
        let gl = self.gl;
        self.drain_stale_errors();
        let saved = self.save_state(self.has_external_program(), true);
        let result = self
            .ensure_target(out_width, out_height)
            .and_then(|()| {
                unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.target.fbo) };
                self.begin_offscreen_draw();
                self.sync_analysis = true;
                let drawn = self.draw_frame(frame, out_width, out_height, fit, -1.0);
                self.sync_analysis = false;
                drawn
            })
            .and_then(|()| self.read_target(out_width, out_height));
        restore_state(gl, saved);
        self.note_render_result(&result);
        result
    }

    /// Imports `frame` zero-copy and draws it into the framebuffer bound
    /// now (a GTK `GLArea`'s, a window's back buffer) over a viewport of
    /// `vp_width` x `vp_height` at the origin, with the usual GL orientation
    /// (picture top at the top of the window). No readback; letterbox bars
    /// are painted black. GL state the draw touches is restored.
    pub fn render_dmabuf_to_current_fb(
        &mut self,
        frame: &ZeroCopyFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
    ) -> Result<()> {
        self.render_dmabuf_to_current_fb_oriented(frame, vp_width, vp_height, fit, 1.0)
    }

    /// [`render_dmabuf_to_current_fb`](Self::render_dmabuf_to_current_fb)
    /// with an explicit vertical orientation: `flip_y = 1.0` draws for a
    /// window (bottom-left origin), `-1.0` puts the picture's top row at
    /// framebuffer row 0 (a texture a host samples top-down).
    fn render_dmabuf_to_current_fb_oriented(
        &mut self,
        frame: &ZeroCopyFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        if vp_width == 0 || vp_height == 0 {
            return Err(render_err("empty viewport"));
        }
        let _current = self.bind_owned()?;
        let gl = self.gl;
        self.drain_stale_errors();
        let saved = self.save_state(self.has_external_program(), false);
        self.begin_current_fb_draw();
        let result = self.draw_frame(frame, vp_width, vp_height, fit, flip_y);
        restore_state(gl, saved);
        self.note_render_result(&result);
        result
    }

    /// Uploads a CPU `frame` (NV12, P010 or RGBA8, any row stride) and draws
    /// it into the framebuffer bound now, exactly like
    /// [`render_dmabuf_to_current_fb`](Self::render_dmabuf_to_current_fb):
    /// same viewport, orientation, letterboxing, Y'CbCr conversion and
    /// PQ / HLG tone mapping. NV12 uploads as `R8` + `RG8`, P010 as `R16` +
    /// `RG16` when `GL_EXT_texture_norm16` (or desktop GL) allows it and
    /// otherwise as its raw bytes in `RG8` + `RGBA8` (joined back to 10 bits
    /// in the shader), RGBA8 as `RGBA8`, staged through pixel-unpack
    /// buffers. Textures are reused while the frame size stays the same,
    /// and a redraw of the same frame skips the upload. On a shared context
    /// ([`set_exclusive_context`](Self::set_exclusive_context)) the GL state
    /// the upload and draw touch (bindings, unpack state, viewport, caps,
    /// scissor, clear colour) is restored.
    pub fn render_cpu_to_current_fb(
        &mut self,
        frame: &VideoFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
    ) -> Result<()> {
        self.render_cpu_to_current_fb_oriented(frame, vp_width, vp_height, fit, 1.0)
    }

    /// [`render_cpu_to_current_fb`](Self::render_cpu_to_current_fb) with an
    /// explicit vertical orientation (see
    /// [`render_dmabuf_to_current_fb_oriented`](Self::render_dmabuf_to_current_fb_oriented)).
    fn render_cpu_to_current_fb_oriented(
        &mut self,
        frame: &VideoFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        if vp_width == 0 || vp_height == 0 {
            return Err(render_err("empty viewport"));
        }
        let _current = self.bind_owned()?;
        let gl = self.gl;
        self.drain_stale_errors();
        let saved = self.save_state(false, false);
        self.begin_current_fb_draw();
        let result = self.draw_cpu_frame(frame, vp_width, vp_height, fit, flip_y);
        restore_state(gl, saved);
        self.note_render_result(&result);
        result
    }

    /// Draws a CPU `frame` into an offscreen RGBA8 framebuffer and returns
    /// the pixels like [`render_dmabuf_to_fbo`](Self::render_dmabuf_to_fbo):
    /// tightly packed top-to-bottom rows (tests, screenshots).
    pub fn render_cpu_to_fbo(
        &mut self,
        frame: &VideoFrame,
        out_width: u32,
        out_height: u32,
        fit: FitMode,
    ) -> Result<Vec<u8>> {
        if out_width == 0 || out_height == 0 {
            return Err(render_err("empty render target"));
        }
        let _current = self.bind_owned()?;
        let gl = self.gl;
        self.drain_stale_errors();
        let saved = self.save_state(false, true);
        let result = self
            .ensure_target(out_width, out_height)
            .and_then(|()| {
                unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.target.fbo) };
                self.begin_offscreen_draw();
                self.sync_analysis = true;
                let drawn = self.draw_cpu_frame(frame, out_width, out_height, fit, -1.0);
                self.sync_analysis = false;
                drawn
            })
            .and_then(|()| self.read_target(out_width, out_height));
        restore_state(gl, saved);
        self.note_render_result(&result);
        result
    }

    /// Builds, ahead of a stream's first picture, the programs that picture
    /// will draw with under the current settings, so the first frame does
    /// not wait for the shader compiler (seconds on a slow GPU / CPU). The
    /// plane programs (CPU frames, two-plane DMA-BUFs) are warmed by
    /// drawing a tiny `transfer` picture (8-bit BT.709 for SDR, 10-bit
    /// BT.2020 for PQ / HLG) into a 1x1 offscreen target and reading it
    /// back, so drivers that finish compiling at the first draw do so now;
    /// on Android the program of the hardware-buffer path is linked as well
    /// (there is no buffer to draw from yet). Each settings / transfer pair
    /// warms once. Nothing on screen changes, and the draw diagnostics and
    /// the dynamic-peak state are left as they were; the programs built
    /// are the ones a picture builds, so what it draws is unchanged.
    pub fn warm_up(&mut self, transfer: TransferFunction) -> Result<()> {
        let key = (self.settings, transfer);
        if self.warmed.contains(&key) {
            return Ok(());
        }
        let started = Instant::now();
        let hdr = transfer != TransferFunction::Sdr;
        let frame = warm_up_frame(transfer);
        let info = self.draw_info.get();
        let uploads = self.cpu_uploads;
        // Drawn as on a shared context, so the GL state of the window draws
        // (framebuffer binding, viewport, ...) is put back afterwards even
        // where the renderer owns the context.
        let exclusive = std::mem::replace(&mut self.exclusive_context, false);
        let drawn = self.render_cpu_to_fbo(&frame, 1, 1, FitMode::Fit).map(drop);
        #[cfg(target_os = "android")]
        let drawn = drawn.and_then(|()| self.warm_up_hardware_buffer(&frame));
        self.exclusive_context = exclusive;
        // The warm-up picture is nobody's: no trace of it stays behind.
        self.draw_info.set(info);
        self.cpu_uploads = uploads;
        self.last_upload = None;
        self.reset_dynamic_peak();
        // A failed warm-up is recorded too: it is not retried on every
        // redraw before the first picture (that picture builds what it
        // needs anyway).
        if self.warmed.len() >= MAX_WARMED {
            self.warmed.remove(0);
        }
        self.warmed.push(key);
        drawn?;
        log::debug!(
            "dmabuf_egl: warmed the {} programs up in {:.1} ms",
            if hdr { "HDR" } else { "SDR" },
            started.elapsed().as_secs_f32() * 1000.0
        );
        Ok(())
    }

    /// Links the display (and luminance analysis) program a hardware-buffer
    /// picture like `frame` would draw with.
    #[cfg(target_os = "android")]
    fn warm_up_hardware_buffer(&mut self, frame: &VideoFrame) -> Result<()> {
        if !self.dmabuf_import {
            return Ok(());
        }
        let Ok(path) = hardware_buffer_path(
            self.yuv_program.is_some(),
            self.external_program.is_some(),
            frame.color_space,
            BufferContent::Yuv,
        ) else {
            return Ok(());
        };
        let sampler = path_sampler(path);
        let spec = DrawSpec {
            geo: dmabuf_geometry((frame.width, frame.height), (0, 0), (1, 1), FitMode::Fit),
            format: if frame.format == PixelFormat::P010 {
                FORMAT_P010
            } else {
                FORMAT_YUV8
            },
            color_space: frame.color_space,
            transfer: effective_transfer(frame.color_space, frame.transfer),
            color_range: frame.color_range,
            hdr_metadata: tone_mapping_metadata(
                frame.color_space,
                &frame.hdr_metadata,
                frame.dovi.as_deref(),
            ),
            analysis: None,
            yuv_size: None,
            chroma_location: frame.chroma_location,
            field: NO_FIELD,
            dovi: frame.dovi.clone(),
        };
        let _current = self.bind_owned()?;
        let gl = self.gl;
        gl.drain_errors();
        let program = gl.integer(GL_CURRENT_PROGRAM);
        let contrast = analysis_contrast(&spec, &self.settings);
        let features =
            ShaderFeatures::for_draw(&spec, &self.settings, sampler, contrast.unwrap_or(0.0));
        let built = self
            .variant(ShaderKey::display(sampler, features))
            .and_then(|_| {
                if contrast.is_some() {
                    self.variant(ShaderKey::analysis(sampler))?;
                }
                Ok(())
            });
        // Program setup binds each new program.
        unsafe { (gl.use_program)(program as GLuint) };
        built
    }

    /// Draws an engine frame, zero-copy or CPU, into the framebuffer bound
    /// now; see [`render_dmabuf_to_current_fb`](Self::render_dmabuf_to_current_fb)
    /// and [`render_cpu_to_current_fb`](Self::render_cpu_to_current_fb).
    pub fn render_engine_frame_to_current_fb(
        &mut self,
        frame: &EngineFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
    ) -> Result<()> {
        match frame {
            EngineFrame::ZeroCopy(f) => {
                self.render_dmabuf_to_current_fb(f, vp_width, vp_height, fit)
            }
            EngineFrame::Cpu(f) => self.render_cpu_to_current_fb(f, vp_width, vp_height, fit),
        }
    }

    /// [`render_engine_frame_to_current_fb`](Self::render_engine_frame_to_current_fb)
    /// drawn upside down for GL: the picture's top row lands at framebuffer
    /// row 0, the layout of a texture a host compositor samples top-down
    /// (Flutter's X11 texture). Drawing flipped straight into the shared
    /// texture spares the host a full-frame Y-flip blit and its extra
    /// framebuffer. Letterbox bars and the picture scissor follow the flip.
    pub fn render_engine_frame_to_current_fb_flipped(
        &mut self,
        frame: &EngineFrame,
        vp_width: u32,
        vp_height: u32,
        fit: FitMode,
    ) -> Result<()> {
        match frame {
            EngineFrame::ZeroCopy(f) => {
                self.render_dmabuf_to_current_fb_oriented(f, vp_width, vp_height, fit, -1.0)
            }
            EngineFrame::Cpu(f) => {
                self.render_cpu_to_current_fb_oriented(f, vp_width, vp_height, fit, -1.0)
            }
        }
    }

    /// Screenshot of an engine frame, zero-copy DMA-BUF or CPU: draws it
    /// offscreen exactly as a window shows it (Y'CbCr conversion, HDR tone
    /// mapping, SAR, rotation and the current [`VideoRenderSettings`],
    /// letterboxed with [`FitMode::Fit`]) and reads the result back as
    /// tightly packed top-to-bottom RGBA8 rows (`width * 4` bytes each).
    /// A zero `width` or `height` means the frame's display size (SAR and
    /// rotation applied; see [`super::display_size`]), so the default
    /// screenshot is the picture at its natural size with no bars.
    pub fn render_engine_frame_to_rgba(
        &mut self,
        frame: &EngineFrame,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>> {
        let (width, height) = if width == 0 || height == 0 {
            let (sar, rotation) = match frame {
                EngineFrame::Cpu(f) => (f.sar, f.rotation_deg),
                EngineFrame::ZeroCopy(f) => (f.sar, f.rotation_deg),
            };
            super::display_size(frame.width(), frame.height(), sar, rotation)
        } else {
            (width, height)
        };
        if width == 0 || height == 0 {
            return Err(render_err("empty frame"));
        }
        match frame {
            EngineFrame::ZeroCopy(f) => self.render_dmabuf_to_fbo(f, width, height, FitMode::Fit),
            EngineFrame::Cpu(f) => self.render_cpu_to_fbo(f, width, height, FitMode::Fit),
        }
    }

    /// The film is over: the decoder's pictures are let go. (EGL's images belong to the display:
    /// any thread may ask, whatever context is current.)
    pub fn release_pictures(&mut self) {
        #[cfg(target_os = "android")]
        self.release_native_images();
        #[cfg(target_os = "linux")]
        self.release_dmabuf_images();
        self.last_upload = None;
    }

    /// And what textures and staging buffers still hold of it: a 4K film's are a hundred
    /// megabytes. With the renderer's context current.
    pub fn release_textures(&mut self) {
        self.release_pictures();
        let Ok(_current) = self.bind_owned() else {
            return;
        };
        let gl = self.gl;
        gl.drain_errors();
        let planes = [&mut self.cpu_y, &mut self.cpu_uv].map(std::mem::take);
        let bound = gl.integer(GL_TEXTURE_BINDING_2D);
        let unpack = gl.integer(GL_PIXEL_UNPACK_BUFFER_BINDING);
        unsafe {
            (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0);
            for plane in planes.iter().filter(|p| p.id != 0) {
                (gl.delete_textures)(1, &plane.id);
            }
            // The last decoder picture is held by the textures it was shown through.
            for tex in [self.y_tex, self.uv_tex].into_iter().filter(|t| *t != 0) {
                (gl.bind_texture)(GL_TEXTURE_2D, tex);
                (gl.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    1,
                    1,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    std::ptr::null(),
                );
            }
            (gl.bind_texture)(GL_TEXTURE_2D, bound as GLuint);
            (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, unpack as GLuint);
        }
        self.upload_ring.delete(gl);
        gl.drain_errors();
    }

    /// Paints the `vp_width` x `vp_height` area at the origin of the
    /// framebuffer bound now opaque black (before the first frame, after a
    /// stop). Scissor, clear colour and colour mask are restored; a zero
    /// size, or no current context, does nothing.
    pub fn clear_current_fb(&mut self, vp_width: u32, vp_height: u32) {
        // Nothing playing: the next stream starts its peak history afresh.
        self.reset_dynamic_peak();
        // ...and the decoder's buffers of the last one are let go.
        #[cfg(target_os = "android")]
        self.release_native_images();
        #[cfg(target_os = "linux")]
        self.release_dmabuf_images();
        if vp_width == 0 || vp_height == 0 {
            return;
        }
        let _current = match self.bind_owned() {
            Ok(current) => current,
            Err(e) => {
                log::debug!("dmabuf_egl: clear skipped: {e}");
                return;
            }
        };
        let gl = self.gl;
        gl.drain_errors();
        unsafe {
            let scissor_on = (gl.is_enabled)(GL_SCISSOR_TEST) != 0;
            let mut scissor_box = [0; 4];
            (gl.get_integerv)(GL_SCISSOR_BOX, scissor_box.as_mut_ptr());
            let mut clear_color = [0.0; 4];
            (gl.get_floatv)(GL_COLOR_CLEAR_VALUE, clear_color.as_mut_ptr());
            let mut mask = [GL_TRUE; 4];
            (gl.get_booleanv)(GL_COLOR_WRITEMASK, mask.as_mut_ptr());

            (gl.enable)(GL_SCISSOR_TEST);
            (gl.scissor)(0, 0, vp_width as GLsizei, vp_height as GLsizei);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.clear_color)(0.0, 0.0, 0.0, 1.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT);

            let [r, g, b, a] = mask;
            (gl.color_mask)(r, g, b, a);
            let [r, g, b, a] = clear_color;
            (gl.clear_color)(r, g, b, a);
            let [x, y, w, h] = scissor_box;
            (gl.scissor)(x, y, w, h);
            if !scissor_on {
                (gl.disable)(GL_SCISSOR_TEST);
            }
        }
        if let Err(e) = gl.check_routine("clear") {
            log::debug!("dmabuf_egl: {e}");
        }
    }

    /// Whether CPU P010 frames upload as 16-bit textures (`false`: as their
    /// raw bytes in `RG8` / `RGBA8` textures, joined back to 16 bits in the
    /// shader; 10 bits either way).
    pub fn cpu_p010_is_16bit(&self) -> bool {
        self.cpu_p010_norm16
    }

    /// Upload and draw: the shared body of the CPU render calls.
    fn draw_cpu_frame(
        &mut self,
        frame: &VideoFrame,
        width: u32,
        height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        if frame.width == 0 || frame.height == 0 {
            return Err(render_err("empty CPU frame"));
        }
        let upload_started = Instant::now();
        let format = self.upload_cpu_frame_once(frame);
        let upload_ms = upload_started.elapsed().as_secs_f32() * 1000.0;
        self.note_draw_path(DrawPath::CpuUpload, upload_ms, 0.0);
        let gl = self.gl;
        let mut spec = DrawSpec {
            geo: dmabuf_geometry_view(
                (frame.width, frame.height),
                (frame.width, frame.height),
                frame.sar,
                frame.rotation_deg,
                (width, height),
                fit,
                &self.settings,
            ),
            format: format?,
            color_space: frame.color_space,
            transfer: effective_transfer(frame.color_space, frame.transfer),
            color_range: frame.color_range,
            hdr_metadata: tone_mapping_metadata(
                frame.color_space,
                &frame.hdr_metadata,
                frame.dovi.as_deref(),
            ),
            analysis: None,
            yuv_size: None,
            chroma_location: frame.chroma_location,
            field: NO_FIELD,
            dovi: frame.dovi.clone(),
        };
        unsafe {
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, self.cpu_y.id);
            (gl.active_texture)(GL_TEXTURE1);
            (gl.bind_texture)(GL_TEXTURE_2D, self.cpu_uv.id);
        }
        self.prefetch_programs(Sampler::Planes, &spec)?;
        let timed = self.gpu_begin();
        let picture = self
            .last_upload
            .map(|(id, ..)| (id.pts_bits, id.sample_hash));
        spec.analysis = self.analyze(Sampler::Planes, &spec, (frame.width, frame.height), picture);
        let result = self
            .display_program(Sampler::Planes, &spec)
            .and_then(|program| {
                self.draw_with(&program, &spec, width, height, flip_y, "CPU frame draw")
            });
        self.gpu_end(timed);
        result
    }

    /// Uploads `frame`'s planes unless the textures hold them already (the
    /// same picture redrawn after a resize, a settings change while paused
    /// or a compositor redraw); returns the shader `u_format` to draw with.
    fn upload_cpu_frame_once(&mut self, frame: &VideoFrame) -> Result<GLint> {
        let identity = UploadIdentity::of(frame);
        let planes_live =
            self.cpu_y.id != 0 && (frame.format == PixelFormat::Rgba8 || self.cpu_uv.id != 0);
        if let Some((id, norm16, format)) = self.last_upload {
            if planes_live && id == identity && norm16 == self.cpu_p010_norm16 {
                return Ok(format);
            }
        }
        self.last_upload = None;
        let gl = self.gl;
        let unpack = if self.exclusive_context {
            UnpackState::reset(gl);
            None
        } else {
            Some(UnpackState::capture_and_reset(gl))
        };
        let format = self.upload_cpu_frame(frame);
        self.cpu_uploads += 1;
        if let Some(unpack) = unpack {
            unpack.restore(gl);
        }
        if let Ok(format) = format {
            self.last_upload = Some((identity, self.cpu_p010_norm16, format));
        }
        format
    }

    /// Uploads `frame`'s planes; returns the shader `u_format` to draw with.
    fn upload_cpu_frame(&mut self, frame: &VideoFrame) -> Result<GLint> {
        let (main, chroma, format) = match frame.format {
            PixelFormat::Rgba8 => (RGBA_PLANE, None, FORMAT_RGBA),
            PixelFormat::Nv12 => (NV12_LUMA, Some(NV12_CHROMA), FORMAT_YUV8),
            PixelFormat::P010 if self.cpu_p010_norm16 => {
                (P010_LUMA, Some(P010_CHROMA), FORMAT_P010)
            }
            PixelFormat::P010 => (P010_RG8_LUMA, Some(P010_RG8_CHROMA), FORMAT_P010_RG8),
        };
        let (y, uv) = frame_planes(frame, main, chroma)?;
        match self.upload_textures(&y, uv.as_ref()) {
            Ok(()) => Ok(format),
            Err(e) if format == FORMAT_P010 => {
                log::warn!("dmabuf_egl: 16-bit P010 upload failed ({e}); using byte-split 10 bits");
                self.cpu_p010_norm16 = false;
                let (y, uv) = frame_planes(frame, P010_RG8_LUMA, Some(P010_RG8_CHROMA))?;
                self.upload_textures(&y, uv.as_ref())
                    .map(|()| FORMAT_P010_RG8)
            }
            Err(e) => Err(e),
        }
    }

    /// Uploads the planes into `cpu_y` / `cpu_uv`, staged through the
    /// pixel-unpack buffer ring when it works. A staged upload the driver
    /// rejects is retried from client memory, and the ring is retired when
    /// that works.
    fn upload_textures(&mut self, y: &PlaneUpload, uv: Option<&PlaneUpload>) -> Result<()> {
        let gl = self.gl;
        let mut planes = vec![y];
        planes.extend(uv);
        let Some((slot, offsets)) = self.upload_ring.stage(gl, &planes) else {
            return self.upload_textures_from(y, uv, None);
        };
        let result = self.upload_textures_from(y, uv, Some(&offsets));
        unsafe { (gl.bind_buffer)(GL_PIXEL_UNPACK_BUFFER, 0) };
        // The GPU may read the buffer until the texture updates complete.
        self.upload_ring.fence(gl, slot);
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                let retry = self.upload_textures_from(y, uv, None);
                if retry.is_ok() {
                    self.upload_ring
                        .disable(gl, &format!("buffer upload failed ({e})"));
                }
                retry
            }
        }
    }

    fn upload_textures_from(
        &mut self,
        y: &PlaneUpload,
        uv: Option<&PlaneUpload>,
        offsets: Option<&[usize]>,
    ) -> Result<()> {
        let gl = self.gl;
        let offset = |i: usize| offsets.map(|o| o[i]);
        let storage = self.flavor.tex_storage;
        upload_plane(gl, &mut self.cpu_y, GL_TEXTURE0, y, offset(0), storage)?;
        if let Some(uv) = uv {
            upload_plane(gl, &mut self.cpu_uv, GL_TEXTURE1, uv, offset(1), storage)?;
        }
        Ok(())
    }

    /// Makes the owned context current (no-op when attached to a caller's).
    fn bind_owned(&self) -> Result<Option<CurrentGuard>> {
        match &self.owned {
            Some(owned) => {
                CurrentGuard::bind(owned.display.egl, owned.display.raw, owned.context).map(Some)
            }
            None => match self.egl {
                Some(egl) => {
                    let current = unsafe { (egl.get_current_context)() };
                    if current.is_null() {
                        Err(render_err("no EGL context is current on this thread"))
                    } else if !self.attached_context.is_null() && current != self.attached_context {
                        // Its programs, textures and VAO are not this
                        // context's names (unless shared): drawing would
                        // bind someone else's objects, and dropping would
                        // delete them.
                        Err(render_err(
                            "another EGL context is current than the one the renderer attached to",
                        ))
                    } else {
                        Ok(None)
                    }
                }
                None => self.check_current_cgl().map(|()| None),
            },
        }
    }

    /// A renderer without EGL runs on the current CGL context.
    fn check_current_cgl(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        if cgl_api()?.has_current_context() {
            return Ok(());
        }
        Err(render_err("no CGL context is current on this thread"))
    }

    /// (Re)creates the RGBA8 colour target at `width` x `height`.
    fn ensure_target(&mut self, width: u32, height: u32) -> Result<()> {
        if self.target.fbo != 0 && self.target.width == width && self.target.height == height {
            return Ok(());
        }
        let gl = self.gl;
        let storage = self
            .flavor
            .tex_storage
            .then_some(gl.tex_storage_2d)
            .flatten();
        unsafe {
            if self.target.texture != 0 && storage.is_some() {
                // Immutable storage cannot be resized: a new texture.
                (gl.delete_textures)(1, &self.target.texture);
                self.target.texture = 0;
            }
            if self.target.texture == 0 {
                (gl.gen_textures)(1, &mut self.target.texture);
            }
            if self.target.fbo == 0 {
                (gl.gen_framebuffers)(1, &mut self.target.fbo);
            }
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, self.target.texture);
            alloc_rgba8(gl, storage, width, height);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.target.fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                self.target.texture,
                0,
            );
            let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
            gl.check("offscreen target")?;
            if status != GL_FRAMEBUFFER_COMPLETE {
                return Err(render_err(format!(
                    "offscreen framebuffer incomplete ({status:#x})"
                )));
            }
        }
        self.target.width = width;
        self.target.height = height;
        Ok(())
    }

    /// Reads the bound framebuffer's `width` x `height` RGBA8 pixels.
    fn read_target(&self, width: u32, height: u32) -> Result<Vec<u8>> {
        let gl = self.gl;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        unsafe {
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, 4);
            (gl.read_pixels)(
                0,
                0,
                width as GLsizei,
                height as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                pixels.as_mut_ptr().cast(),
            );
        }
        gl.check("glReadPixels")?;
        Ok(pixels)
    }

    /// Import, draw, release: the shared body of both render calls. On
    /// Android a hardware-buffer picture that fails to import or draw
    /// switches the decoders back to system-memory output.
    fn draw_frame(
        &mut self,
        frame: &ZeroCopyFrame,
        width: u32,
        height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        let result = self.draw_frame_once(frame, width, height, fit, flip_y);
        #[cfg(target_os = "android")]
        if frame.dmabuf.hardware_buffer.is_some() {
            self.note_hardware_buffer_draw(frame, result.as_ref().err());
        }
        result
    }

    /// Counts a hardware-buffer draw: [`DrawFailures::DISABLE_AFTER`]
    /// failures in a row switch the decoders back to system-memory output;
    /// a per-stream refusal (Dolby Vision without `GL_EXT_YUV_target`) never
    /// does.
    #[cfg(target_os = "android")]
    fn note_hardware_buffer_draw(&mut self, frame: &ZeroCopyFrame, error: Option<&PlayerError>) {
        let Some(error) = error else {
            self.hardware_buffer_failures.success();
            return;
        };
        let per_stream = frame.dmabuf.hardware_buffer.as_ref().is_some_and(|buffer| {
            self.hardware_buffer_choice(frame, buffer) == Err(PathRefusal::DolbyVision)
        });
        let verdict = self
            .hardware_buffer_failures
            .failure(Instant::now(), !per_stream);
        if let Some(unlogged) = verdict.log {
            let more = if unlogged > 0 {
                format!(" ({unlogged} more since the last report)")
            } else {
                String::new()
            };
            if per_stream {
                log::warn!("dmabuf_egl: this stream cannot draw zero-copy: {error}{more}");
            } else {
                log::warn!(
                    "dmabuf_egl: AHardwareBuffer draw failed ({} in a row): {error}{more}",
                    self.hardware_buffer_failures.consecutive
                );
            }
        }
        if verdict.disable {
            crate::hwdec::android_image::note_gpu_import_failed();
        }
    }

    /// The sampling path of a hardware-buffer picture, or why it has none.
    #[cfg(target_os = "android")]
    fn hardware_buffer_choice(
        &self,
        frame: &ZeroCopyFrame,
        buffer: &crate::hwdec::android_image::HardwareBufferImage,
    ) -> std::result::Result<DmaBufImportPath, PathRefusal> {
        hardware_buffer_path(
            self.yuv_program.is_some(),
            self.external_program.is_some(),
            frame.color_space,
            ahb_format_content(buffer.format()),
        )
    }

    fn draw_frame_once(
        &mut self,
        frame: &ZeroCopyFrame,
        width: u32,
        height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        let layout = FrameLayout::of(frame)?;
        // CPU-frame upload skipping restarts after any zero-copy picture.
        self.last_upload = None;
        let import_started = Instant::now();
        let (images, path) = self.import(frame, &layout)?;
        let import_ms = import_started.elapsed().as_secs_f32() * 1000.0;
        self.note_draw_path(DrawPath::DmaBuf(path), 0.0, import_ms);
        let timed = self.gpu_begin();
        let result = self.draw_imported(frame, &layout, path, width, height, fit, flip_y);
        self.gpu_end(timed);
        // Android has no implicit sync: a hardware buffer gets a release
        // fence that signals once the GPU is done sampling it.
        #[cfg(target_os = "android")]
        let release_sync = self.release_sync_begin(frame);
        // Submit the draw now: the kernel attaches its read fence to the
        // DMA-BUF at submission, so the caller may drop the frame (and the
        // decoder reuse its surface) as soon as this returns; the decoder
        // waits on that fence before writing the surface again.
        unsafe { (self.gl.flush)() };
        #[cfg(target_os = "android")]
        self.release_sync_end(frame, release_sync);
        for image in images {
            self.destroy_image(image);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_imported(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
        path: DmaBufImportPath,
        width: u32,
        height: u32,
        fit: FitMode,
        flip_y: f32,
    ) -> Result<()> {
        let sampler = path_sampler(path);
        if self.base_program(sampler).is_none() {
            return Err(render_err(match sampler {
                Sampler::Yuv => "no GL_EXT_YUV_target program",
                _ => "no external OES program",
            }));
        }
        // The coded size is the whole surface (Android: the buffer's own
        // size, padding included), which `u_yuv_size` and the texel math
        // use too; the visible rectangle may start past its origin.
        let geo = dmabuf_geometry_rect(
            (layout.width, layout.height),
            visible_rect(frame),
            frame.sar,
            frame.rotation_deg,
            (width, height),
            fit,
            &self.settings,
        );
        let mut spec = DrawSpec {
            geo,
            format: if layout.format == PixelFormat::P010 {
                FORMAT_P010
            } else {
                FORMAT_YUV8
            },
            color_space: frame.color_space,
            transfer: effective_transfer(frame.color_space, frame.transfer),
            // The external-OES path converts with the range hint itself and
            // hands RGB to the shader, which never reads u_range there.
            color_range: frame.color_range,
            hdr_metadata: tone_mapping_metadata(
                frame.color_space,
                &frame.hdr_metadata,
                frame.dovi.as_deref(),
            ),
            analysis: None,
            yuv_size: (sampler == Sampler::Yuv)
                .then_some([layout.width as GLfloat, layout.height as GLfloat]),
            chroma_location: frame.chroma_location,
            field: self.field_uniform(frame, layout.height),
            dovi: frame.dovi.clone(),
        };
        self.prefetch_programs(sampler, &spec)?;
        let size = (frame.display_width, frame.display_height);
        let picture = Some((frame.pts_secs.to_bits(), std::ptr::from_ref(frame) as u64));
        spec.analysis = self.analyze(sampler, &spec, size, picture);
        let program = self.display_program(sampler, &spec)?;
        self.draw_with(&program, &spec, width, height, flip_y, "DMA-BUF draw")
    }

    /// The program of shader variant `key`, built on first use (or
    /// finished, when it was started ahead on the driver's threads):
    /// `None` when the driver refused it (remembered, not retried) or for
    /// the external OES path without an external program. An error means
    /// GL errors were pending before the build (the draw in progress
    /// failed).
    fn variant(&mut self, key: ShaderKey) -> Result<Option<Program>> {
        let Some(base) = self.base_program(key.sampler) else {
            return Ok(None);
        };
        if key.is_base() {
            return Ok(Some(base));
        }
        if let Some(&(_, program)) = self.variants.iter().find(|(k, _)| *k == key) {
            return Ok(program);
        }
        let gl = self.gl;
        // build_program's own check must only see its own errors.
        gl.check("draw before a shader build")?;
        let started = Instant::now();
        let built = match self.pending.iter().position(|(k, _)| *k == key) {
            Some(i) => finish_program(gl, self.pending.remove(i).1),
            // External OES programs exist on GLES only (as at init).
            None => build_program(gl, self.flavor.gles || key.sampler.external_image(), key),
        };
        let program = match built {
            Ok(program) => {
                log::debug!(
                    "dmabuf_egl: built shader variant {key:?} in {:.1} ms",
                    started.elapsed().as_secs_f32() * 1000.0
                );
                Some(program)
            }
            Err(e) => {
                log::warn!("dmabuf_egl: shader variant {key:?} unavailable: {e}");
                gl.drain_errors();
                None
            }
        };
        if key.spec.is_some() {
            self.evict_specialised();
        }
        self.variants.push((key, program));
        Ok(program)
    }

    /// Keeps at most [`MAX_SPECIALISED`] - 1 specialised programs before
    /// another is added, deleting the oldest (settings or streams that
    /// changed since).
    fn evict_specialised(&mut self) {
        let count = self
            .variants
            .iter()
            .filter(|(k, _)| k.spec.is_some())
            .count();
        if count < MAX_SPECIALISED {
            return;
        }
        if let Some(i) = self.variants.iter().position(|(k, _)| k.spec.is_some()) {
            if let (_, Some(program)) = self.variants.remove(i) {
                unsafe { (self.gl.delete_program)(program.id) };
            }
        }
    }

    /// Hands variant `key` to the driver's compiler threads now (parallel
    /// shader compiles only), unless it is built or building already; it
    /// is finished by [`Self::variant`] when a draw needs it. An error
    /// means GL errors were pending (the draw in progress failed).
    fn start_pending(&mut self, key: ShaderKey) -> Result<()> {
        if !self.flavor.parallel_compile
            || self.base_program(key.sampler).is_none()
            || key.is_base()
            || self.variants.iter().any(|(k, _)| *k == key)
            || self.pending.iter().any(|(k, _)| *k == key)
        {
            return Ok(());
        }
        let gl = self.gl;
        gl.check("draw before a shader build")?;
        if self.pending.len() >= MAX_PENDING {
            self.pending.remove(0).1.discard(gl);
        }
        match start_program(gl, self.flavor.gles || key.sampler.external_image(), key) {
            Ok(pending) => self.pending.push((key, pending)),
            Err(e) => {
                log::debug!("dmabuf_egl: background build of {key:?} not started: {e}");
                gl.drain_errors();
            }
        }
        Ok(())
    }

    /// Starts the programs the coming draw of `spec` will most likely ask
    /// for (its display variant, and the luminance analysis for HDR) on
    /// the driver's threads, so on the first frame of a stream they compile
    /// side by side instead of one after the other.
    fn prefetch_programs(&mut self, sampler: Sampler, spec: &DrawSpec) -> Result<()> {
        if !self.flavor.parallel_compile || self.full_shader_only {
            return Ok(());
        }
        let settings = self.settings;
        let analysed = analysis_contrast(spec, &settings);
        let features = ShaderFeatures::for_draw(spec, &settings, sampler, analysed.unwrap_or(0.0));
        self.start_pending(ShaderKey::display(sampler, features).for_format(spec.format))?;
        if analysed.is_some() {
            self.start_pending(ShaderKey::analysis(sampler).for_format(spec.format))?;
        }
        Ok(())
    }

    /// The display program for `spec`: the program specialised on the
    /// stream's modes once it is built, else the variant with just the
    /// stages the draw reaches, else (the driver refused it) the full
    /// shader. All of them draw the same picture.
    fn display_program(&mut self, sampler: Sampler, spec: &DrawSpec) -> Result<Program> {
        let contrast = spec.analysis.map_or(0.0, |a| a.contrast_recovery);
        let features = if self.full_shader_only {
            ShaderFeatures::ALL
        } else {
            ShaderFeatures::for_draw(spec, &self.settings, sampler, contrast)
        };
        let key = ShaderKey::display(sampler, features).for_format(spec.format);
        if self.specialize && !self.full_shader_only {
            let special = key.specialised(SpecConsts::of(spec, &self.settings));
            if let Some(program) = self.specialised_program(special)? {
                return Ok(program);
            }
        }
        if let Some(program) = self.variant(key)? {
            return Ok(program);
        }
        self.variant(ShaderKey::display(sampler, ShaderFeatures::ALL).for_format(spec.format))?
            .ok_or_else(|| {
                render_err(match sampler {
                    Sampler::External => "no external OES program",
                    Sampler::Yuv => "no GL_EXT_YUV_target program",
                    Sampler::Planes => "no display program",
                })
            })
    }

    /// The specialised program `key` if it is ready: built on the driver's
    /// threads in the background (started on the first draw that wants
    /// it, polled without waiting on later ones), or synchronously with
    /// [`Self::specialize_sync`]. `None` meanwhile, or when the driver
    /// refused it: the uniform-driven variant draws instead.
    fn specialised_program(&mut self, key: ShaderKey) -> Result<Option<Program>> {
        if let Some(&(_, program)) = self.variants.iter().find(|(k, _)| *k == key) {
            return Ok(program);
        }
        if self.specialize_sync {
            return self.variant(key);
        }
        match self.pending.iter().position(|(k, _)| *k == key) {
            Some(i) if program_ready(self.gl, &self.pending[i].1) => self.variant(key),
            Some(_) => Ok(None),
            None => self.start_pending(key).map(|()| None),
        }
    }

    /// Creates the luminance grid and its readback ring once, keeping the
    /// texture bound to unit 0 (the frame's plane, mid-draw) as it was.
    fn ensure_luma_grid(&mut self) {
        if self.luma_tried {
            return;
        }
        self.luma_tried = true;
        let gl = self.gl;
        let active = gl.integer(GL_ACTIVE_TEXTURE);
        unsafe { (gl.active_texture)(GL_TEXTURE0) };
        let unit0 = gl.integer(GL_TEXTURE_BINDING_2D);
        match self.create_luma_grid() {
            Ok(()) => self.create_readback_ring(),
            Err(e) => log::debug!("dmabuf_egl: luminance grid unavailable: {e}"),
        }
        unsafe {
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, unit0 as GLuint);
            (gl.active_texture)(active as GLenum);
        }
    }

    /// Luminance analysis of an HDR frame whose planes are bound: draws the
    /// [`LUMA_GRID`] (left on [`LUMA_UNIT`]'s texture for contrast
    /// recovery) and, with dynamic peak on, reads it back (2304 bytes) and
    /// updates the dynamic peak. Live playback reads back asynchronously
    /// from a stream's first frame on (see [`LumaReadback`]): the peak
    /// follows the grids of earlier frames a frame or two late, and the
    /// frames drawn before the first grid came back use the static peak
    /// ([`Self::dynamic_peak_pending`]). Offscreen captures
    /// ([`Self::sync_analysis`]) read their own grid synchronously.
    /// `None` (static peak, no contrast recovery) for SDR, RGBA,
    /// passthrough, both features off, or when the driver cannot run it.
    ///
    /// `picture`: what tells the frame from any other. Drawn once more (the
    /// controls fade over it, it is paused) it is not measured again: the peak
    /// follows the pictures, not the screen's refreshes.
    fn analyze(
        &mut self,
        sampler: Sampler,
        spec: &DrawSpec,
        stream_size: (u32, u32),
        picture: Option<(u64, u64)>,
    ) -> Option<HdrAnalysis> {
        self.peak_pending = false;
        let settings = self.settings;
        let hdr = matches!(spec.transfer, TransferFunction::Pq | TransferFunction::Hlg);
        if !hdr {
            self.reset_dynamic_peak();
            return None;
        }
        let wanted = settings.hdr_tone_map != HdrToneMapMode::Passthrough
            && spec.format != FORMAT_RGBA
            && (settings.dynamic_peak || settings.contrast_recovery > 0.0);
        if !wanted {
            self.dynamic_peak = None;
            return None;
        }
        // Dynamic peak and contrast recovery are optional: without the
        // analysis program or the grid, HDR is tone-mapped to the static
        // peak.
        let program = match self.variant(ShaderKey::analysis(sampler).for_format(spec.format)) {
            Ok(program) => program,
            Err(e) => {
                log::debug!("dmabuf_egl: luminance analysis skipped: {e}");
                None
            }
        };
        if program.is_some() {
            self.ensure_luma_grid();
        }
        let (Some(program), true) = (program, self.luma.fbo != 0) else {
            self.dynamic_peak = None;
            return None;
        };
        let stream = (stream_size.0, stream_size.1, spec.transfer);
        if self.analysis_stream != Some(stream) {
            self.peak_tracker.reset();
            self.readback.reset();
            self.analysis_stream = Some(stream);
            self.analysed = None;
        }
        let mode = if !settings.dynamic_peak {
            // Contrast recovery alone reads the grid on the GPU only.
            Readback::None
        } else if self.sync_analysis || self.readback.slots.is_empty() {
            // Offscreen captures must not depend on earlier frames' timing;
            // without pixel-pack buffers there is nothing to queue into.
            Readback::Sync
        } else {
            // Live playback never stalls on the GPU, not even for a stream's
            // first frame: its grid comes back with a later one.
            Readback::Async
        };
        let this = picture.map(|p| (p, mode));
        let measured = this.is_some() && self.analysed == this;
        let grids = match mode {
            // (Its own grid may still be on its way.)
            Readback::Async if measured => Ok(self.grids_back()),
            Readback::None if measured => Ok(Vec::new()),
            _ => self.run_analysis(&program, spec, mode),
        };
        let grids = match grids {
            Ok(grids) => {
                self.analysed = this;
                grids
            }
            Err(e) => {
                log::debug!("dmabuf_egl: luminance analysis skipped: {e}");
                self.dynamic_peak = None;
                self.analysed = None;
                return None;
            }
        };
        let peak_nits = if settings.dynamic_peak {
            if mode == Readback::Sync {
                // This frame's own grid; queued older grids are dropped.
                self.readback.epoch = self.readback.epoch.wrapping_add(1);
                // A missing or ragged grid means no analysis for this frame.
                FrameLuminance::from_rgba8(grids.first()?)?;
            }
            let target = settings.hdr_target_nits;
            let max_peak =
                source_peak_nits(spec.transfer, &spec.hdr_metadata, self.peak_nits).max(target);
            // In order, oldest first: each analysed frame updates the
            // tracker once. No grid ready yet keeps the last peak.
            let mut scene = self.dynamic_peak;
            for stats in grids.iter().filter_map(|t| FrameLuminance::from_rgba8(t)) {
                scene = Some(self.peak_tracker.update(stats).min(max_peak));
            }
            match scene {
                Some(scene) => {
                    self.dynamic_peak = Some(scene);
                    Some(dynamic_source_peak(scene, target, max_peak))
                }
                // No grid of this stream is back yet (its first frames, or
                // a synchronous grid without texels): the static peak, as
                // with dynamic peak off; contrast recovery still applies.
                None => {
                    self.peak_pending = mode == Readback::Async;
                    None
                }
            }
        } else {
            self.peak_tracker.reset();
            self.dynamic_peak = None;
            None
        };
        Some(HdrAnalysis {
            peak_nits,
            contrast_recovery: settings.contrast_recovery,
        })
    }

    /// Draws the luminance grid with the analysis `program` and reads it
    /// back per `mode`: the grids returned (RGBA8 texels, oldest first) are
    /// this frame's for [`Readback::Sync`], none for [`Readback::None`],
    /// and for [`Readback::Async`] those of earlier frames whose readback
    /// has completed (often one, none while the GPU is still busy with
    /// them). The caller's framebuffer bindings and pack state are
    /// restored.
    fn run_analysis(
        &mut self,
        program: &Program,
        spec: &DrawSpec,
        mode: Readback,
    ) -> Result<Vec<Vec<u8>>> {
        let gl = self.gl;
        let (gw, gh) = LUMA_GRID;
        let geo = &spec.geo;
        // The state to put back after the grid draw. A shared context's is
        // read from GL. On an exclusive one it is known without asking
        // (each glGet* is a pipeline sync under Mesa's glthread): pack
        // alignment 4 and no pack buffer are what the renderer leaves
        // behind itself, and an offscreen draw's framebuffer is its own
        // target; only a current-framebuffer draw asks for the binding.
        let restore = if self.exclusive_context {
            let fb = self
                .draw_fb
                .map_or_else(|| gl.integer(GL_DRAW_FRAMEBUFFER_BINDING), |fb| fb as GLint);
            [fb, fb, 4, 0]
        } else {
            [
                gl.integer(GL_DRAW_FRAMEBUFFER_BINDING),
                gl.integer(GL_READ_FRAMEBUFFER_BINDING),
                gl.integer(GL_PACK_ALIGNMENT),
                gl.integer(GL_PIXEL_PACK_BUFFER_BINDING),
            ]
        };
        let [draw_fb, read_fb, pack_alignment, pack_buffer] = restore;
        let mut grids = Vec::new();
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.luma.fbo);
            (gl.use_program)(program.id);
            self.bind_dovi(program, spec);
            // Grid texel (i, j) covers picture UV ((i, j) + 0.5) / size,
            // row 0 at the top: the display shader samples it at its
            // (unrotated) picture UV.
            (gl.uniform4f)(program.transform, 1.0, 1.0, 0.0, 0.0);
            (gl.uniform1f)(program.flip_y, -1.0);
            (gl.uniform1i)(program.format, spec.format);
            (gl.uniform1i)(
                program.color_space,
                color_space_mode(spec.color_space) as GLint,
            );
            (gl.uniform1i)(program.transfer, transfer_mode(spec.transfer) as GLint);
            (gl.uniform1i)(program.range, color_range_mode(spec.color_range) as GLint);
            (gl.uniform2f)(program.crop, geo.crop[0], geo.crop[1]);
            (gl.uniform2f)(program.crop_offset, geo.crop_offset[0], geo.crop_offset[1]);
            let [a, b, c, d] = geo.luma_bounds;
            (gl.uniform4f)(program.luma_bounds, a, b, c, d);
            (gl.uniform2f)(program.texel, geo.texel[0], geo.texel[1]);
            let [a, b, c, d] = geo.chroma_bounds;
            (gl.uniform4f)(program.chroma_bounds, a, b, c, d);
            let (sx, sy) = spec.chroma_location.texel_shift();
            (gl.uniform2f)(program.chroma_shift, sx, sy);
            (gl.uniform3f)(program.field, 0.0, 1.0, 1.0);
            (gl.uniform2f)(program.analysis_size, gw as GLfloat, gh as GLfloat);
            (gl.bind_vertex_array)(self.vao);
            for cap in DRAW_CAPS {
                (gl.disable)(cap);
            }
            (gl.viewport)(0, 0, gw as GLsizei, gh as GLsizei);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, 4);
            match mode {
                Readback::None => {}
                Readback::Sync => {
                    let mut texels = vec![0u8; (gw * gh * 4) as usize];
                    (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, 0);
                    (gl.read_pixels)(
                        0,
                        0,
                        gw as GLsizei,
                        gh as GLsizei,
                        GL_RGBA,
                        GL_UNSIGNED_BYTE,
                        texels.as_mut_ptr().cast(),
                    );
                    grids.push(texels);
                }
                Readback::Async => {
                    self.collect_readbacks(&mut grids);
                    self.queue_readback();
                }
            }
            (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, pack_buffer as GLuint);
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, pack_alignment);
            (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, draw_fb as GLuint);
            (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, read_fb as GLuint);
        }
        // A synchronous readback waited for the GPU anyway: its grid is
        // checked. The live (queued or GPU-only) analysis is routine.
        if mode == Readback::Sync {
            gl.check("luminance analysis")?;
        } else {
            gl.check_routine("luminance analysis")?;
        }
        Ok(grids)
    }

    /// The grids of pictures measured before whose readback has completed since.
    fn grids_back(&mut self) -> Vec<Vec<u8>> {
        let gl = self.gl;
        let bound = match self.exclusive_context {
            true => 0,
            false => gl.integer(GL_PIXEL_PACK_BUFFER_BINDING),
        };
        let mut grids = Vec::new();
        // SAFETY: the renderer's context is current in a draw.
        unsafe {
            self.collect_readbacks(&mut grids);
            (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, bound as GLuint);
        }
        grids
    }

    /// Maps, copies and frees every queued grid of the current epoch whose
    /// fence has signalled, oldest first; stops at the first one still in
    /// flight (the GPU finishes them in order). Never waits: the fence is
    /// polled with a zero timeout. Grids of older epochs are dropped.
    ///
    /// # Safety
    /// The renderer's context is current.
    unsafe fn collect_readbacks(&mut self, grids: &mut Vec<Vec<u8>>) {
        let gl = self.gl;
        let (gw, gh) = LUMA_GRID;
        let size = (gw * gh * 4) as usize;
        let order: Vec<usize> = self.readback.age_order().collect();
        let epoch = self.readback.epoch;
        for i in order {
            let slot = &mut self.readback.slots[i];
            if slot.fence.is_null() {
                continue;
            }
            if slot.epoch != epoch {
                (gl.delete_sync)(slot.fence);
                slot.fence = std::ptr::null_mut();
                continue;
            }
            let status = (gl.client_wait_sync)(slot.fence, 0, 0);
            if status != GL_ALREADY_SIGNALED && status != GL_CONDITION_SATISFIED {
                break;
            }
            (gl.delete_sync)(slot.fence);
            slot.fence = std::ptr::null_mut();
            (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, slot.pbo);
            let ptr =
                (gl.map_buffer_range)(GL_PIXEL_PACK_BUFFER, 0, size as GLsizeiptr, GL_MAP_READ_BIT);
            if !ptr.is_null() {
                grids.push(std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec());
                (gl.unmap_buffer)(GL_PIXEL_PACK_BUFFER);
            }
        }
    }

    /// Starts this frame's grid readback into the next ring slot (returns
    /// at once; the GPU copies it after the grid draw) and fences it. A
    /// slot still in flight, the GPU being a whole ring behind, loses its
    /// grid.
    ///
    /// # Safety
    /// The renderer's context is current, the grid framebuffer bound.
    unsafe fn queue_readback(&mut self) {
        let gl = self.gl;
        let (gw, gh) = LUMA_GRID;
        let epoch = self.readback.epoch;
        let n = self.readback.slots.len();
        let slot = &mut self.readback.slots[self.readback.next];
        if !slot.fence.is_null() {
            (gl.delete_sync)(slot.fence);
            slot.fence = std::ptr::null_mut();
        }
        (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, slot.pbo);
        (gl.read_pixels)(
            0,
            0,
            gw as GLsizei,
            gh as GLsizei,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            std::ptr::null_mut(),
        );
        slot.fence = (gl.fence_sync)(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
        slot.epoch = epoch;
        self.readback.next = (self.readback.next + 1) % n;
    }

    /// Creates the pixel-pack buffers of the asynchronous readback ring;
    /// without them (driver refused) readback stays synchronous.
    fn create_readback_ring(&mut self) {
        let gl = self.gl;
        let (gw, gh) = LUMA_GRID;
        let pack_buffer = gl.integer(GL_PIXEL_PACK_BUFFER_BINDING);
        let mut ids = [0 as GLuint; READBACK_SLOTS];
        unsafe {
            (gl.gen_buffers)(READBACK_SLOTS as GLsizei, ids.as_mut_ptr());
            for &id in &ids {
                (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, id);
                (gl.buffer_data)(
                    GL_PIXEL_PACK_BUFFER,
                    (gw * gh * 4) as GLsizeiptr,
                    std::ptr::null(),
                    GL_STREAM_READ,
                );
            }
            (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, pack_buffer as GLuint);
        }
        match gl.check("luminance readback buffers") {
            Ok(()) if ids.iter().all(|&id| id != 0) => {
                self.readback.slots = ids
                    .iter()
                    .map(|&pbo| ReadbackSlot {
                        pbo,
                        fence: std::ptr::null_mut(),
                        epoch: 0,
                    })
                    .collect();
            }
            result => {
                if let Err(e) = result {
                    log::debug!("dmabuf_egl: synchronous luminance readback: {e}");
                }
                unsafe { (gl.delete_buffers)(READBACK_SLOTS as GLsizei, ids.as_ptr()) };
                gl.drain_errors();
            }
        }
    }

    /// Creates the [`LUMA_GRID`] texture (bilinear, clamped) and its
    /// framebuffer; on failure nothing is left behind and the GL error
    /// flags are clear.
    fn create_luma_grid(&mut self) -> Result<()> {
        let gl = self.gl;
        let (gw, gh) = LUMA_GRID;
        let draw_fb = gl.integer(GL_DRAW_FRAMEBUFFER_BINDING);
        let read_fb = gl.integer(GL_READ_FRAMEBUFFER_BINDING);
        let status = unsafe {
            (gl.gen_textures)(1, &mut self.luma.texture);
            (gl.gen_framebuffers)(1, &mut self.luma.fbo);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, self.luma.texture);
            alloc_rgba8(
                gl,
                self.flavor
                    .tex_storage
                    .then_some(gl.tex_storage_2d)
                    .flatten(),
                gw,
                gh,
            );
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.luma.fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                self.luma.texture,
                0,
            );
            let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
            (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, draw_fb as GLuint);
            (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, read_fb as GLuint);
            status
        };
        let result = gl.check("luminance grid").and_then(|()| {
            if status == GL_FRAMEBUFFER_COMPLETE {
                Ok(())
            } else {
                Err(render_err(format!(
                    "luminance grid framebuffer incomplete ({status:#x})"
                )))
            }
        });
        if result.is_err() {
            unsafe {
                (gl.delete_framebuffers)(1, &self.luma.fbo);
                (gl.delete_textures)(1, &self.luma.texture);
            }
            self.luma = LumaGrid::default();
            gl.drain_errors();
        }
        result
    }

    /// Puts `spec`'s Dolby Vision reshaping on [`DOVI_BINDING`] and sets
    /// `u_dovi` of `program` (in use): 1 for an IPT-PQ-c2 frame with an RPU
    /// whose block is in place, else 0.
    fn bind_dovi(&self, program: &Program, spec: &DrawSpec) {
        if program.dovi < 0 {
            return;
        }
        let on = spec.color_space == ColorSpace::DolbyVisionIpt
            && spec
                .dovi
                .as_ref()
                .is_some_and(|d| self.upload_dovi(d.gpu_data()));
        unsafe { (self.gl.uniform1i)(program.dovi, GLint::from(on)) };
    }

    /// Binds the reshaping block to [`DOVI_BINDING`] holding `data`
    /// (uploaded only when it changed: reshaping changes per scene, not per
    /// frame). `false` when the driver refused the buffer.
    fn upload_dovi(&self, data: &[[f32; 4]]) -> bool {
        let gl = self.gl;
        let mut table = self.dovi_table.borrow_mut();
        if table.failed {
            return false;
        }
        let fresh = table.buffer == 0;
        let bytes = std::mem::size_of_val(data) as GLsizeiptr;
        unsafe {
            if fresh {
                (gl.gen_buffers)(1, &mut table.buffer);
            }
            (gl.bind_buffer)(GL_UNIFORM_BUFFER, table.buffer);
            if fresh {
                (gl.buffer_data)(
                    GL_UNIFORM_BUFFER,
                    bytes,
                    data.as_ptr().cast(),
                    GL_DYNAMIC_DRAW,
                );
                table.data = data.to_vec();
            } else if table.data != data {
                (gl.buffer_sub_data)(GL_UNIFORM_BUFFER, 0, bytes, data.as_ptr().cast());
                table.data.clear();
                table.data.extend_from_slice(data);
            }
            // Every draw: whoever else uses the context may have bound
            // another buffer there.
            (gl.bind_buffer_base)(GL_UNIFORM_BUFFER, DOVI_BINDING, table.buffer);
        }
        if fresh {
            if let Err(e) = gl.check("Dolby Vision reshaping block") {
                log::warn!("{e}; Dolby Vision draws without its RPU reshaping");
                unsafe { (gl.delete_buffers)(1, &table.buffer) };
                gl.drain_errors();
                *table = DoviTable {
                    failed: true,
                    ..Default::default()
                };
                return false;
            }
        }
        true
    }

    /// Sets the uniforms of `spec` and draws the fullscreen triangle with
    /// `program` over a `width` x `height` viewport; the planes must be
    /// bound already.
    fn draw_with(
        &self,
        program: &Program,
        spec: &DrawSpec,
        width: u32,
        height: u32,
        flip_y: f32,
        what: &str,
    ) -> Result<()> {
        let gl = self.gl;
        let geo = &spec.geo;
        let settings = &self.settings;
        let target = settings.hdr_target_nits;
        // PQ takes its peak from the HDR10 metadata unless the host forced
        // one, or from the scene once dynamic peak detection measured it.
        let peak = spec.analysis.and_then(|a| a.peak_nits).unwrap_or_else(|| {
            let peak = match settings.hdr_tone_map {
                HdrToneMapMode::Passthrough => source_peak_nits,
                _ => unmeasured_peak_nits,
            };
            peak(spec.transfer, &spec.hdr_metadata, self.peak_nits).max(target)
        });
        let contrast_recovery = spec.analysis.map_or(0.0, |a| a.contrast_recovery);
        let mut info = self.draw_info.get();
        info.tone_map = settings.hdr_tone_map;
        info.passthrough = settings.hdr_tone_map == HdrToneMapMode::Passthrough
            && spec.transfer != TransferFunction::Sdr;
        info.target_nits = target;
        info.source_peak_nits = peak;
        info.output_gamut = settings.output_gamut;
        info.perceptual_gamut = settings.perceptual_gamut;
        info.ten_bit_upload = spec.format == FORMAT_P010 || spec.format == FORMAT_P010_RG8;
        self.draw_info.set(info);
        unsafe {
            (gl.use_program)(program.id);
            self.bind_dovi(program, spec);
            let [sx, sy, ox, oy] = geo.transform;
            (gl.uniform4f)(program.transform, sx, sy, ox, oy);
            (gl.uniform1f)(program.flip_y, flip_y);
            (gl.uniform1i)(program.format, spec.format);
            (gl.uniform1i)(
                program.color_space,
                color_space_mode(spec.color_space) as GLint,
            );
            (gl.uniform1i)(program.transfer, transfer_mode(spec.transfer) as GLint);
            (gl.uniform1f)(program.ref_white, target);
            (gl.uniform1f)(program.peak, peak);
            let white = target.max(1.0);
            (gl.uniform2f)(
                program.tone_pq,
                super::nits_to_pq_signal(f64::from(peak.max(white))) as GLfloat,
                super::nits_to_pq_signal(f64::from(white)) as GLfloat,
            );
            (gl.uniform1i)(program.hdr_mode, settings.hdr_tone_map.shader_mode());
            (gl.uniform4f)(
                program.bcsg,
                settings.brightness,
                settings.contrast,
                settings.saturation,
                settings.gamma,
            );
            (gl.uniform1f)(program.sharpness, settings.sharpness);
            (gl.uniform1f)(program.deband, settings.deband);
            (gl.uniform1i)(program.range, color_range_mode(spec.color_range) as GLint);
            (gl.uniform1i)(program.rotation, geo.rotation as GLint);
            (gl.uniform1i)(program.hq, GLint::from(settings.high_quality_scaling));
            (gl.uniform1i)(program.output_gamut, settings.output_gamut.shader_mode());
            (gl.uniform1i)(
                program.perceptual_gamut,
                GLint::from(settings.perceptual_gamut),
            );
            (gl.uniform1f)(program.contrast_recovery, contrast_recovery);
            (gl.uniform1f)(program.dither_lsb, self.draw_dither_lsb);
            if self.luma.texture != 0 {
                (gl.active_texture)(GL_TEXTURE2);
                (gl.bind_texture)(GL_TEXTURE_2D, self.luma.texture);
                (gl.active_texture)(GL_TEXTURE0);
            }
            (gl.uniform2f)(program.crop, geo.crop[0], geo.crop[1]);
            (gl.uniform2f)(program.crop_offset, geo.crop_offset[0], geo.crop_offset[1]);
            let [a, b, c, d] = geo.luma_bounds;
            (gl.uniform4f)(program.luma_bounds, a, b, c, d);
            (gl.uniform2f)(program.texel, geo.texel[0], geo.texel[1]);
            let [a, b, c, d] = geo.chroma_bounds;
            (gl.uniform4f)(program.chroma_bounds, a, b, c, d);
            let (sx, sy) = spec.chroma_location.texel_shift();
            (gl.uniform2f)(program.chroma_shift, sx, sy);
            let [fm, fy, fc] = spec.field;
            (gl.uniform3f)(program.field, fm, fy, fc);
            if let (Some([w, h]), true) = (spec.yuv_size, program.yuv_size >= 0) {
                (gl.uniform2f)(program.yuv_size, w, h);
            }
            (gl.bind_vertex_array)(self.vao);
            for cap in DRAW_CAPS {
                (gl.disable)(cap);
            }
            (gl.viewport)(0, 0, width as GLsizei, height as GLsizei);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.clear_color)(0.0, 0.0, 0.0, 1.0);
            // The whole viewport is cleared (a fast clear on tile GPUs);
            // a letterboxed picture then runs the fragment shader only
            // inside its own rectangle, not over the black bars.
            (gl.clear)(GL_COLOR_BUFFER_BIT);
            let scissor = picture_scissor(geo.transform, width, height);
            if let Some([x, top, w, h]) = scissor {
                // Top-left rectangle to GL's bottom-left window rows: the
                // picture's top is at the window top unless flipped
                // (offscreen, row 0 = picture top).
                let y = if flip_y < 0.0 { top } else { height - top - h };
                (gl.enable)(GL_SCISSOR_TEST);
                (gl.scissor)(x as GLint, y as GLint, w as GLsizei, h as GLsizei);
            }
            (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
            if scissor.is_some() {
                (gl.disable)(GL_SCISSOR_TEST);
            }
        }
        // Offscreen renders are checked by their readback (`read_target`).
        gl.check_routine(what)
    }

    /// Imports the frame through the cached path, falling back to the other
    /// (Android: its `AHardwareBuffer`).
    fn import(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
    ) -> Result<(Vec<EglImage>, DmaBufImportPath)> {
        if let Some(why) = self.dmabuf_import_gap() {
            return Err(render_err(why));
        }
        #[cfg(target_os = "android")]
        if let Some(buffer) = frame.dmabuf.hardware_buffer.as_ref() {
            return self.import_hardware_buffer(frame, layout, buffer);
        }
        // Android has no DMA-BUFs (`DmaBufExport` carries no fd there).
        #[cfg(target_os = "android")]
        if frame.dmabuf.hardware_buffer.is_none() {
            return Err(render_err(
                "Android zero-copy frames need an AHardwareBuffer",
            ));
        }
        // The images of a buffer drawn before are reused (re-bound).
        #[cfg(target_os = "linux")]
        let key = dmabuf_key(frame);
        #[cfg(target_os = "linux")]
        if let Some(path) = key.and_then(|key| self.reuse_dmabuf_images(frame, layout, key)) {
            return Ok((Vec::new(), path));
        }
        let cached = self.import_path(layout.format);
        let two_plane_ok = layout.format == PixelFormat::Nv12 || self.info.has_r16_norm;
        let order = import_order(
            cached,
            two_plane_ok,
            self.external_program.is_some(),
            frame.color_space,
        );
        let mut errors = Vec::new();
        let mut tried = Vec::new();
        for path in order {
            if tried.contains(&path) {
                continue;
            }
            tried.push(path);
            let attempt = match path {
                DmaBufImportPath::TwoPlaneTexture2D => self.import_two_plane(frame, layout),
                DmaBufImportPath::ExternalOes => self.import_external(frame, layout),
                // Android only (`import_order` never lists them).
                DmaBufImportPath::HardwareBufferYuv | DmaBufImportPath::HardwareBufferExternal => {
                    Err(render_err("not an AHardwareBuffer"))
                }
            };
            match attempt {
                Ok(images) => {
                    if cached != Some(path) {
                        log::debug!("dmabuf_egl: {:?} imports via {path:?}", layout.format);
                    }
                    match layout.format {
                        PixelFormat::P010 => self.p010_path = Some(path),
                        _ => self.nv12_path = Some(path),
                    }
                    // Kept for the buffer's next draws; the caller only
                    // destroys what it gets back.
                    #[cfg(target_os = "linux")]
                    if let Some(key) = key {
                        let entry = DmaBufImages {
                            images: images.clone(),
                            path,
                            hints: (frame.color_space, frame.color_range, frame.chroma_location),
                        };
                        if let Some(evicted) = self.dmabuf_images.insert(key, entry, Instant::now())
                        {
                            self.destroy_dmabuf_images(vec![evicted]);
                        }
                        return Ok((Vec::new(), path));
                    }
                    return Ok((images, path));
                }
                Err(e) => errors.push(format!("{path:?}: {e}")),
            }
        }
        if errors.is_empty() {
            errors.push("no usable import path (need GL_EXT_texture_norm16 or GL_OES_EGL_image_external_essl3)".into());
        }
        Err(render_err(format!(
            "DMA-BUF {:?} {}x{} import failed: {}",
            layout.format,
            layout.width,
            layout.height,
            errors.join("; ")
        )))
    }

    /// Re-binds the cached images of the DMA-BUF `key` (drawn before) to
    /// the textures of their path. `None` when there are none, or they
    /// are dropped because the stream changed shape or colour hints or the
    /// bind failed: the caller imports afresh.
    #[cfg(target_os = "linux")]
    fn reuse_dmabuf_images(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
        key: usize,
    ) -> Option<DmaBufImportPath> {
        let now = Instant::now();
        let stale = self
            .dmabuf_images
            .prepare((layout.width, layout.height, frame.dmabuf.fourcc), now);
        self.destroy_dmabuf_images(stale);
        let hints = (frame.color_space, frame.color_range, frame.chroma_location);
        let entry = self.dmabuf_images.get(key, now)?;
        let (path, images) = (entry.path, entry.images.clone());
        // An external image converts with the hints it was made with.
        let usable = entry.hints == hints || path != DmaBufImportPath::ExternalOes;
        let bound = usable
            && match (path, images.as_slice()) {
                (DmaBufImportPath::TwoPlaneTexture2D, &[y, uv]) => self
                    .attach_image(GL_TEXTURE0, GL_TEXTURE_2D, self.y_tex, y, false)
                    .and_then(|()| {
                        self.attach_image(GL_TEXTURE1, GL_TEXTURE_2D, self.uv_tex, uv, false)
                    })
                    .is_ok(),
                (DmaBufImportPath::ExternalOes, &[image]) => self
                    .attach_image(
                        GL_TEXTURE0,
                        GL_TEXTURE_EXTERNAL_OES,
                        self.ext_tex,
                        image,
                        false,
                    )
                    .is_ok(),
                _ => false,
            };
        if bound {
            return Some(path);
        }
        if let Some(entry) = self.dmabuf_images.remove(key) {
            self.destroy_dmabuf_images(vec![entry]);
        }
        None
    }

    /// Destroys cached DMA-BUF images (EGLImages belong to the display: no
    /// context needs to be current). The buffers go once no image and no
    /// frame refers to them.
    #[cfg(target_os = "linux")]
    fn destroy_dmabuf_images(&mut self, entries: Vec<DmaBufImages>) {
        for entry in entries {
            for image in entry.images {
                self.destroy_image(image);
            }
        }
    }

    /// Drops every cached DMA-BUF image (stop, drop): the decoder's
    /// surfaces are not kept alive past their stream.
    #[cfg(target_os = "linux")]
    fn release_dmabuf_images(&mut self) {
        let entries = self.dmabuf_images.clear();
        self.destroy_dmabuf_images(entries);
    }

    /// Imports an `AHardwareBuffer` as one external image
    /// (`EGL_NATIVE_BUFFER_ANDROID`) on unit 0, sampled through the path
    /// [`hardware_buffer_path`] picks.
    #[cfg(target_os = "android")]
    fn import_hardware_buffer(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
        buffer: &crate::hwdec::android_image::HardwareBufferImage,
    ) -> Result<(Vec<EglImage>, DmaBufImportPath)> {
        let path = self
            .hardware_buffer_choice(frame, buffer)
            .map_err(|refusal| render_err(refusal.message(buffer.format())))?;
        let (image, cached) = self.native_buffer_image(buffer, layout)?;
        if let Err(e) = self.attach_image(
            GL_TEXTURE0,
            GL_TEXTURE_EXTERNAL_OES,
            self.ext_tex,
            image,
            true,
        ) {
            // An image that will not bind is not kept.
            if cached {
                if let Some(entry) = self.native_images.remove(buffer.hardware_buffer() as usize) {
                    self.destroy_native_images(vec![entry]);
                }
            } else {
                self.destroy_image(image);
            }
            return Err(e);
        }
        if self.import_path(layout.format) != Some(path) {
            log::info!(
                "dmabuf_egl: {:?} AHardwareBuffer (format {:#x}, {}x{}) draws via {path:?}",
                layout.format,
                buffer.format(),
                layout.width,
                layout.height
            );
        }
        match layout.format {
            PixelFormat::P010 => self.p010_path = Some(path),
            _ => self.nv12_path = Some(path),
        }
        // A cached image stays for the next draws; an uncached one goes
        // after this draw.
        Ok((if cached { Vec::new() } else { vec![image] }, path))
    }

    /// The EGLImage of `buffer`: the cached one, or a new one that is
    /// cached when the buffer can be held (`AHardwareBuffer_acquire`).
    /// `(image, cached)`; an uncached image is the caller's to destroy.
    #[cfg(target_os = "android")]
    fn native_buffer_image(
        &mut self,
        buffer: &crate::hwdec::android_image::HardwareBufferImage,
        layout: &FrameLayout,
    ) -> Result<(EglImage, bool)> {
        let now = Instant::now();
        let stale = self
            .native_images
            .prepare((layout.width, layout.height, buffer.format()), now);
        self.destroy_native_images(stale);
        let key = buffer.hardware_buffer() as usize;
        if let Some(entry) = self.native_images.get(key, now) {
            return Ok((entry.image, true));
        }
        let image = self.create_native_buffer_image(buffer)?;
        // SAFETY: a live buffer (the frame holds its AImage).
        let Some(held) = (unsafe { AcquiredBuffer::acquire(buffer.hardware_buffer()) }) else {
            return Ok((image, false));
        };
        let entry = NativeImage {
            image,
            _buffer: held,
        };
        if let Some(evicted) = self.native_images.insert(key, entry, now) {
            self.destroy_native_images(vec![evicted]);
        }
        Ok((image, true))
    }

    /// Destroys cached images, then lets go of their buffers. EGLImages
    /// belong to the display, so no context needs to be current.
    #[cfg(target_os = "android")]
    fn destroy_native_images(&mut self, images: Vec<NativeImage>) {
        for entry in images {
            self.destroy_image(entry.image);
        }
    }

    /// Drops every cached hardware-buffer image (and buffer reference).
    #[cfg(target_os = "android")]
    fn release_native_images(&mut self) {
        let images = self.native_images.clear();
        self.destroy_native_images(images);
    }

    /// `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` of an
    /// `AHardwareBuffer` (EGL keeps its own reference to the buffer).
    ///
    /// No colour hints: `EGL_YUV_COLOR_SPACE_HINT_EXT`,
    /// `EGL_SAMPLE_RANGE_HINT_EXT` and the chroma-siting hints belong to
    /// `EGL_EXT_image_dma_buf_import` and are only defined for the
    /// `EGL_LINUX_DMA_BUF_EXT` target; `EGL_ANDROID_image_native_buffer`
    /// takes none (drivers answer `EGL_BAD_PARAMETER`). For
    /// [`DmaBufImportPath::HardwareBufferExternal`] the driver picks the
    /// Y'CbCr matrix and range from the buffer's own metadata (the
    /// dataspace MediaCodec attaches to each output buffer). Its
    /// `samplerExternalOES` result is R'G'B', which the `VEYLO_EXTERNAL`
    /// shader takes as is: no Y'CbCr matrix or range expansion runs a
    /// second time (`portable_tests::external_sampling_converts_once`);
    /// only the transfer / primaries stages (HDR, BT.2020 -> output gamut)
    /// apply, as for every R'G'B' picture.
    #[cfg(target_os = "android")]
    fn create_native_buffer_image(
        &mut self,
        buffer: &crate::hwdec::android_image::HardwareBufferImage,
    ) -> Result<EglImage> {
        let egl = self.egl.ok_or_else(|| render_err("no EGL"))?;
        let (Some(client_buffer_of), Some(create)) =
            (egl.get_native_client_buffer, egl.create_image_khr)
        else {
            return Err(render_err(
                "no eglGetNativeClientBufferANDROID / eglCreateImageKHR",
            ));
        };
        let ahb = buffer.hardware_buffer();
        if ahb.is_null() {
            return Err(render_err("null AHardwareBuffer"));
        }
        // SAFETY: a live AHardwareBuffer (valid while `buffer` lives, which
        // outlasts the image's use in this draw).
        let client = unsafe { client_buffer_of(ahb.cast_const()) };
        if client.is_null() {
            return Err(egl.error("eglGetNativeClientBufferANDROID"));
        }
        let attribs = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_NONE];
        // SAFETY: valid display, client buffer and NONE-terminated list.
        let image = unsafe {
            create(
                self.display,
                EGL_NO_CONTEXT,
                EGL_NATIVE_BUFFER_ANDROID,
                client,
                attribs.as_ptr(),
            )
        };
        if image.is_null() {
            let (w, h) = buffer.size();
            return Err(egl.error(&format!(
                "eglCreateImageKHR(AHardwareBuffer {w}x{h}, format {:#x})",
                buffer.format()
            )));
        }
        self.live_images += 1;
        Ok(image)
    }

    /// Starts the release fence of a hardware-buffer draw: an
    /// `EGL_SYNC_NATIVE_FENCE_ANDROID` sync after the draw's commands (the
    /// flush that follows submits it). `None` for other frames, without
    /// native fences, or when EGL refused one.
    #[cfg(target_os = "android")]
    fn release_sync_begin(&self, frame: &ZeroCopyFrame) -> Option<EglSync> {
        frame.dmabuf.hardware_buffer.as_ref()?;
        if !self.flavor.native_fence {
            return None;
        }
        let egl = self.egl?;
        let create = egl.create_sync_khr?;
        egl.dup_native_fence_fd?;
        egl.destroy_sync_khr?;
        let attribs = [
            EGL_SYNC_NATIVE_FENCE_FD_ANDROID,
            EGL_NO_NATIVE_FENCE_FD_ANDROID,
            EGL_NONE,
        ];
        // SAFETY: valid display, NONE-terminated list; the context is current.
        let sync = unsafe {
            create(
                self.display,
                EGL_SYNC_NATIVE_FENCE_ANDROID,
                attribs.as_ptr(),
            )
        };
        if sync == EGL_NO_SYNC_KHR {
            log::debug!(
                "{}",
                egl.error("eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)")
            );
            return None;
        }
        Some(sync)
    }

    /// Hands the hardware buffer its release fence after the flush (the
    /// decoder reuses the buffer once it signals), or, without one, waits
    /// for the GPU to finish so the buffer is free when the frame drops.
    #[cfg(target_os = "android")]
    fn release_sync_end(&self, frame: &ZeroCopyFrame, sync: Option<EglSync>) {
        use std::os::fd::{FromRawFd, OwnedFd};
        let Some(buffer) = frame.dmabuf.hardware_buffer.as_ref() else {
            return;
        };
        let fd = match (sync, self.egl) {
            (Some(sync), Some(egl)) => {
                // SAFETY: a native fence sync of this display, flushed.
                let fd = egl
                    .dup_native_fence_fd
                    .map_or(EGL_NO_NATIVE_FENCE_FD_ANDROID, |dup| unsafe {
                        dup(self.display, sync)
                    });
                if let Some(destroy) = egl.destroy_sync_khr {
                    // SAFETY: created above, destroyed once (the fd stays valid).
                    unsafe { destroy(self.display, sync) };
                }
                fd
            }
            _ => EGL_NO_NATIVE_FENCE_FD_ANDROID,
        };
        if fd >= 0 {
            // SAFETY: eglDupNativeFenceFDANDROID returns a new fd we own.
            buffer.set_release_fence(unsafe { OwnedFd::from_raw_fd(fd) });
        } else {
            // No fence: the buffer must not go back to the decoder while
            // the GPU may still sample it.
            // SAFETY: glFinish's exact type; the context is current.
            match unsafe { self.gl.lookup_fn::<unsafe extern "C" fn()>("glFinish") } {
                Some(finish) => unsafe { finish() },
                None => log::warn!("dmabuf_egl: no release fence and no glFinish"),
            }
        }
    }

    fn import_two_plane(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
    ) -> Result<Vec<EglImage>> {
        let (luma, chroma) = match layout.format {
            PixelFormat::P010 => (DRM_FORMAT_R16, DRM_FORMAT_GR1616),
            _ => (DRM_FORMAT_R8, DRM_FORMAT_GR88),
        };
        let (w, h) = (layout.width, layout.height);
        let y_image = self.create_image(frame, luma, (w, h), &layout.planes[..1], None)?;
        let uv_image = match self.create_image(
            frame,
            chroma,
            (w.div_ceil(2), h.div_ceil(2)),
            &layout.planes[1..],
            None,
        ) {
            Ok(image) => image,
            Err(e) => {
                self.destroy_image(y_image);
                return Err(e);
            }
        };
        let bound = self
            .attach_image(GL_TEXTURE0, GL_TEXTURE_2D, self.y_tex, y_image, true)
            .and_then(|()| {
                self.attach_image(GL_TEXTURE1, GL_TEXTURE_2D, self.uv_tex, uv_image, true)
            });
        if let Err(e) = bound {
            self.destroy_image(y_image);
            self.destroy_image(uv_image);
            return Err(e);
        }
        Ok(vec![y_image, uv_image])
    }

    fn import_external(
        &mut self,
        frame: &ZeroCopyFrame,
        layout: &FrameLayout,
    ) -> Result<Vec<EglImage>> {
        if self.external_program.is_none() {
            return Err(render_err("no GL_OES_EGL_image_external_essl3"));
        }
        let fourcc = match layout.format {
            PixelFormat::P010 => DRM_FORMAT_P010,
            _ => DRM_FORMAT_NV12,
        };
        let color_space = match frame.color_space {
            ColorSpace::Bt601 => EGL_ITU_REC601_EXT,
            ColorSpace::Bt709 => EGL_ITU_REC709_EXT,
            ColorSpace::Bt2020 => EGL_ITU_REC2020_EXT,
            // The driver's Y'CbCr -> R'G'B' knows no IPT-PQ-c2 matrix and
            // would paint the picture purple and green.
            ColorSpace::DolbyVisionIpt => {
                return Err(render_err(
                    "Dolby Vision IPT-PQ-c2 needs the two-plane import",
                ))
            }
        };
        let image = self.create_image(
            frame,
            fourcc,
            (layout.width, layout.height),
            &layout.planes,
            Some((
                color_space,
                match frame.color_range {
                    ColorRange::Full => EGL_YUV_FULL_RANGE_EXT,
                    ColorRange::Limited => EGL_YUV_NARROW_RANGE_EXT,
                },
            )),
        )?;
        if let Err(e) = self.attach_image(
            GL_TEXTURE0,
            GL_TEXTURE_EXTERNAL_OES,
            self.ext_tex,
            image,
            true,
        ) {
            self.destroy_image(image);
            return Err(e);
        }
        Ok(vec![image])
    }

    /// `eglCreateImageKHR(EGL_LINUX_DMA_BUF_EXT)` over `planes` of the
    /// frame's buffers. EGL takes its own reference to each dma-buf.
    fn create_image(
        &mut self,
        frame: &ZeroCopyFrame,
        fourcc: u32,
        (width, height): (u32, u32),
        planes: &[DmaBufPlane],
        yuv_hints: Option<(EglInt, EglInt)>,
    ) -> Result<EglImage> {
        const PLANE_ATTRS: [[EglInt; 5]; 2] = [
            [
                EGL_DMA_BUF_PLANE0_FD_EXT,
                EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                EGL_DMA_BUF_PLANE0_PITCH_EXT,
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
            ],
            [
                EGL_DMA_BUF_PLANE1_FD_EXT,
                EGL_DMA_BUF_PLANE1_OFFSET_EXT,
                EGL_DMA_BUF_PLANE1_PITCH_EXT,
                EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT,
                EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT,
            ],
        ];
        let egl = self.egl.ok_or_else(|| render_err("no EGL"))?;
        let create = egl
            .create_image_khr
            .ok_or_else(|| render_err("no eglCreateImageKHR"))?;
        #[cfg(target_os = "linux")]
        let buffer_of = |plane: &DmaBufPlane| match &frame.dmabuf.second {
            Some(second) if plane.object == 1 => (second.fd.as_raw_fd(), second.modifier),
            _ => (frame.dmabuf.fd.as_raw_fd(), frame.dmabuf.modifier),
        };
        // Unreachable off Linux: `import` stops at `dmabuf_import_gap`.
        #[cfg(not(target_os = "linux"))]
        let buffer_of = |_: &DmaBufPlane| (-1 as EglInt, frame.dmabuf.modifier);
        let explicit = |modifier: u64| modifier != DRM_FORMAT_MOD_INVALID;
        let tiled = planes
            .iter()
            .map(|plane| buffer_of(plane).1)
            .find(|&m| explicit(m) && m != DRM_FORMAT_MOD_LINEAR);
        if let Some(modifier) = tiled.filter(|_| !self.info.has_dmabuf_modifiers) {
            return Err(render_err(format!(
                "modifier {modifier:#x} needs EGL_EXT_image_dma_buf_import_modifiers"
            )));
        }
        let mut attribs = vec![
            EGL_WIDTH,
            width as EglInt,
            EGL_HEIGHT,
            height as EglInt,
            EGL_LINUX_DRM_FOURCC_EXT,
            fourcc as EglInt,
        ];
        for (plane, names) in planes.iter().zip(PLANE_ATTRS) {
            let (fd, modifier) = buffer_of(plane);
            attribs.extend([
                names[0],
                fd,
                names[1],
                plane.offset as EglInt,
                names[2],
                plane.pitch as EglInt,
            ]);
            if explicit(modifier) && self.info.has_dmabuf_modifiers {
                attribs.extend([
                    names[3],
                    (modifier & 0xffff_ffff) as u32 as EglInt,
                    names[4],
                    (modifier >> 32) as u32 as EglInt,
                ]);
            }
        }
        if let Some((color_space, range)) = yuv_hints {
            attribs.extend([
                EGL_YUV_COLOR_SPACE_HINT_EXT,
                color_space,
                EGL_SAMPLE_RANGE_HINT_EXT,
                range,
            ]);
            // Where the driver's conversion takes chroma from: EGL knows
            // offsets 0 and 0.5 only, so bottom siting (types 4 / 5) gets
            // the nearer 0.5.
            let (h, v) = frame.chroma_location.luma_offset();
            let siting = |offset: f32| {
                if offset == 0.0 {
                    EGL_YUV_CHROMA_SITING_0_EXT
                } else {
                    EGL_YUV_CHROMA_SITING_0_5_EXT
                }
            };
            attribs.extend([
                EGL_YUV_CHROMA_HORIZONTAL_SITING_HINT_EXT,
                siting(h),
                EGL_YUV_CHROMA_VERTICAL_SITING_HINT_EXT,
                siting(v),
            ]);
        }
        attribs.push(EGL_NONE);
        let image = unsafe {
            create(
                self.display,
                EGL_NO_CONTEXT,
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                attribs.as_ptr(),
            )
        };
        if image.is_null() {
            let what = format!(
                "eglCreateImageKHR({}, {width}x{height})",
                String::from_utf8_lossy(&fourcc.to_le_bytes()).trim_end()
            );
            return Err(egl.error(&what));
        }
        let code = unsafe { (egl.get_error)() };
        if code != EGL_SUCCESS {
            log::debug!("dmabuf_egl: stale EGL error {}", egl_error_name(code));
        }
        self.live_images += 1;
        Ok(image)
    }

    fn destroy_image(&mut self, image: EglImage) {
        if let Some(destroy) = self.egl.and_then(|egl| egl.destroy_image_khr) {
            unsafe { destroy(self.display, image) };
            self.live_images = self.live_images.saturating_sub(1);
        }
    }

    /// Binds `image` as the storage of `texture` on `unit`. `checked`: a
    /// new image, whose bind is checked in full (a refusal there picks
    /// another import path); re-binds of cached images take the routine
    /// check only.
    fn attach_image(
        &self,
        unit: GLenum,
        target: GLenum,
        texture: GLuint,
        image: EglImage,
        checked: bool,
    ) -> Result<()> {
        let gl = self.gl;
        let target_image = gl
            .egl_image_target_texture_2d_oes
            .ok_or_else(|| render_err("no glEGLImageTargetTexture2DOES"))?;
        unsafe {
            (gl.active_texture)(unit);
            (gl.bind_texture)(target, texture);
            target_image(target, image);
        }
        if checked {
            gl.check("glEGLImageTargetTexture2DOES")
        } else {
            // Every draw re-binds cached images: a full check would sync
            // the pipeline each frame (see `check_routine`).
            gl.check_routine("glEGLImageTargetTexture2DOES")
        }
    }
}

impl Drop for EglDmaBufRenderer {
    fn drop(&mut self) {
        // The cached hardware-buffer images go whether or not a context
        // can be made current (they are the display's, and the buffer
        // references must not leak).
        #[cfg(target_os = "android")]
        self.release_native_images();
        #[cfg(target_os = "linux")]
        self.release_dmabuf_images();
        // Owned: make our context current. Attached: the caller's context
        // must be current (see `new_in_current_gl_context`); without any
        // current context the objects are left to the context's teardown.
        let Ok(_current) = self.bind_owned() else {
            return;
        };
        let gl = self.gl;
        for (_, pending) in self.pending.drain(..) {
            pending.discard(gl);
        }
        unsafe {
            let variants = self.variants.iter().filter_map(|(_, p)| p.as_ref());
            for program in [
                Some(&self.program),
                self.external_program.as_ref(),
                self.yuv_program.as_ref(),
            ]
            .into_iter()
            .flatten()
            .chain(variants)
            {
                if program.id != 0 {
                    (gl.delete_program)(program.id);
                }
            }
            if self.vao != 0 {
                (gl.delete_vertex_arrays)(1, &self.vao);
            }
            let textures: Vec<GLuint> = [
                self.y_tex,
                self.uv_tex,
                self.ext_tex,
                self.target.texture,
                self.cpu_y.id,
                self.cpu_uv.id,
                self.luma.texture,
            ]
            .into_iter()
            .filter(|&t| t != 0)
            .collect();
            if !textures.is_empty() {
                (gl.delete_textures)(textures.len() as GLsizei, textures.as_ptr());
            }
            let dovi = self.dovi_table.get_mut().buffer;
            if dovi != 0 {
                (gl.delete_buffers)(1, &dovi);
            }
            for fbo in [self.target.fbo, self.luma.fbo] {
                if fbo != 0 {
                    (gl.delete_framebuffers)(1, &fbo);
                }
            }
            for slot in self.readback.slots.drain(..) {
                if !slot.fence.is_null() {
                    (gl.delete_sync)(slot.fence);
                }
                (gl.delete_buffers)(1, &slot.pbo);
            }
        }
        self.upload_ring.delete(gl);
        if let Some(timer) = self.gpu_timer.as_mut() {
            timer.delete_queries();
        }
        gl.drain_errors();
        // `_current` restores the previous binding, then `owned` (if any)
        // destroys the context and releases the display.
    }
}

/// The luminance analysis a draw of `spec` runs (HDR, tone-mapped, with
/// dynamic peak or contrast recovery on): `Some(u_contrast_recovery)`,
/// `None` when it runs none.
fn analysis_contrast(spec: &DrawSpec, settings: &VideoRenderSettings) -> Option<f32> {
    let hdr = matches!(spec.transfer, TransferFunction::Pq | TransferFunction::Hlg);
    (hdr && settings.hdr_tone_map != HdrToneMapMode::Passthrough
        && spec.format != FORMAT_RGBA
        && (settings.dynamic_peak || settings.contrast_recovery > 0.0))
        .then_some(settings.contrast_recovery)
}

/// Settings / transfer pairs [`EglDmaBufRenderer::warm_up`] remembers.
const MAX_WARMED: usize = 8;

/// The tiny picture [`EglDmaBufRenderer::warm_up`] draws for `transfer`:
/// 4x4 mid grey, 8-bit BT.709 for SDR, 10-bit BT.2020 for PQ / HLG (the
/// formats such streams come in), big enough for every shader branch.
fn warm_up_frame(transfer: TransferFunction) -> VideoFrame {
    let (w, h) = (4u32, 4u32);
    let hdr = transfer != TransferFunction::Sdr;
    let (format, color_space, bytes, [y, c]) = if hdr {
        // P010: the 10-bit code in the top bits of little-endian u16s.
        (
            PixelFormat::P010,
            ColorSpace::Bt2020,
            2,
            [502u16 << 6, 512 << 6],
        )
    } else {
        (PixelFormat::Nv12, ColorSpace::Bt709, 1, [126, 128])
    };
    let sample = |v: u16, n: usize| -> Vec<u8> {
        let one: Vec<u8> = if bytes == 2 {
            v.to_le_bytes().to_vec()
        } else {
            vec![v as u8]
        };
        one.iter().copied().cycle().take(n * bytes).collect()
    };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    VideoFrame {
        width: w,
        height: h,
        pts_secs: 0.0,
        format,
        color_space,
        transfer,
        color_range: ColorRange::Limited,
        hdr_metadata: HdrMetadata::default(),
        sar: (1, 1),
        rotation_deg: 0,
        y_plane: sample(y, (w * h) as usize),
        y_stride: w * bytes as u32,
        uv_plane: sample(c, (cw * 2 * ch) as usize),
        uv_stride: cw * 2 * bytes as u32,
        chroma_location: crate::ChromaLocation::default(),
        dovi: None,
    }
}

/// True for software / paravirtualised GL implementations too slow for the
/// heavy passes, matched case-insensitively: SwiftShader (Android
/// emulators, also behind ANGLE), softpipe, Mesa's "Software Rasterizer",
/// Microsoft Basic Render Driver (behind ANGLE) and Apple's Software
/// Renderer / Paravirtual device (macOS CI). llvmpipe is left out: its
/// threaded JIT runs the full shader at video rates on desktop CPUs, and
/// the headless renderer tests exercise every pass on it.
fn is_software_gl(gl_renderer: &str) -> bool {
    let renderer = gl_renderer.to_ascii_lowercase();
    [
        "swiftshader",
        "softpipe",
        "software",
        "basic render driver",
        "apple paravirtual",
    ]
    .iter()
    .any(|name| renderer.contains(name))
}

/// Android: the renderer drawing into a window of its own (the HDR video layer).
#[cfg(target_os = "android")]
#[path = "android_window.rs"]
mod android_window;
#[cfg(target_os = "android")]
pub use android_window::{EglWindowOutput, WindowSignal};

#[cfg(test)]
mod portable_tests {
    use super::*;

    /// Calls of builtin `name` in GLSL `code` (not `spow(` for `pow`, nor
    /// a `pow` inside a longer name).
    fn builtin_calls(code: &str, name: &str) -> usize {
        code.match_indices(name)
            .filter(|&(at, _)| {
                let before = code[..at].chars().next_back();
                let after = code[at + name.len()..].trim_start();
                !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                    && after.starts_with('(')
            })
            .count()
    }

    /// GLSL without its `//` comments.
    fn strip_comments(src: &str) -> String {
        src.lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every pow / sqrt / tanh (and kin) of the fragment shader goes through
    /// the domain-safe helpers of the VEYLO_SAFE_MATH block, whose guards
    /// keep each argument inside the builtin's domain; and every colour
    /// written goes through `finite01` (NaN scrub + [0, 1]). Mesa and
    /// Adreno forgive pow of a negative or zero base, sqrt(0) as
    /// x * inversesqrt(x) or an overflowing tanh, so a render test there
    /// cannot see a slip: this check does, on the source.
    #[test]
    fn fragment_math_goes_through_the_domain_safe_helpers() {
        let (head, rest) = FRAGMENT_BODY
            .split_once("// VEYLO_SAFE_MATH_BEGIN\n")
            .expect("safe math block");
        let (helpers, tail) = rest
            .split_once("// VEYLO_SAFE_MATH_END\n")
            .expect("safe math block end");
        let helpers = strip_comments(helpers);
        let code = strip_comments(&format!("{head}{tail}"));
        // Undefined or NaN-prone outside their domain: only in the helpers.
        for f in [
            "pow",
            "sqrt",
            "inversesqrt",
            "log",
            "log2",
            "tanh",
            "sinh",
            "cosh",
            "atan",
            "asin",
            "acos",
            "length",
            "distance",
            "normalize",
            "mod",
        ] {
            assert_eq!(
                builtin_calls(&code, f),
                0,
                "bare {f}( outside the safe helpers"
            );
        }
        // The helpers guard their arguments.
        for guard in [
            "pow(max(x, TINY), e)",
            "pow(max(x, vec3(TINY)), e)",
            "x > 0.0 ? sqrt(x) : 0.0",
            "tanh(clamp(x, -10.0, 10.0))",
            "mix(vec3(0.0), spow(x, e), greaterThan(x, vec3(0.0)))",
            "floatBitsToUint(c.r + c.g + c.b) & 0x7fffffffu) > 0x7f800000u",
        ] {
            assert!(
                helpers.contains(guard),
                "safe helper lost its guard: {guard}"
            );
        }
        assert_eq!(builtin_calls(&helpers, "pow"), 2);
        assert_eq!(builtin_calls(&helpers, "sqrt"), 1);
        assert_eq!(builtin_calls(&helpers, "tanh"), 1);
        // exp overflows to inf (inf * 0 = NaN): its one use, HLG's inverse
        // OETF, takes x <= 1, so at most e^((1 - HLG_C) / HLG_A) ~ 11.7.
        assert_eq!(builtin_calls(&code, "exp"), 1);
        assert!(
            code.contains("exp((x - HLG_C) / HLG_A)")
                && code.contains("float x = clamp(e, 0.0, 1.0);")
        );
        // Every computed colour leaves through finite01 (the letterbox's
        // constant black aside), before the dither.
        let writes: Vec<&str> = code
            .lines()
            .filter(|l| l.contains("frag_color ="))
            .collect();
        assert_eq!(writes.len(), 4, "{writes:#?}");
        for w in writes {
            assert!(
                w.contains("finite01(") || w.contains("vec4(0.0, 0.0, 0.0, 1.0)"),
                "colour written without the NaN scrub: {w}"
            );
        }
        assert!(code.contains("dither(finite01(picture_adjust(to_display(rgb))))"));
        // Every variant keeps it all: the helpers sit outside any #if.
        for key in [
            ShaderKey::display(Sampler::Planes, ShaderFeatures::NONE),
            ShaderKey::display(Sampler::Planes, ShaderFeatures::ALL),
            ShaderKey::display(Sampler::External, ShaderFeatures::ALL),
            ShaderKey::display(Sampler::Yuv, ShaderFeatures::ALL),
            ShaderKey::analysis(Sampler::Planes),
        ] {
            let kept = expand(&key.fragment_source(true));
            assert!(kept.contains("vec3 finite01(vec3 c)"), "{key:?}");
            assert!(kept.contains("float spow(float x, float e)"), "{key:?}");
        }
    }

    fn spec(format: GLint, color_space: ColorSpace, transfer: TransferFunction) -> DrawSpec {
        DrawSpec {
            geo: dmabuf_geometry((64, 64), (64, 64), (64, 64), FitMode::Fit),
            format,
            color_space,
            transfer: effective_transfer(color_space, transfer),
            color_range: ColorRange::Limited,
            hdr_metadata: HdrMetadata::default(),
            analysis: None,
            yuv_size: None,
            chroma_location: ChromaLocation::default(),
            field: NO_FIELD,
            dovi: None,
        }
    }

    #[test]
    fn shader_variants_take_only_the_stages_a_frame_reaches() {
        use ShaderFeatures as F;
        let sdr = spec(0, ColorSpace::Bt709, TransferFunction::Sdr);
        let defaults = VideoRenderSettings::default();
        // The library default on plain SDR: the light program.
        assert_eq!(F::for_draw(&sdr, &defaults, false, 0.0), F::NONE);
        // The app's defaults (bicubic, Oklab, dynamic peak, contrast
        // recovery) on SDR BT.709: only bicubic scaling is reachable.
        let app = VideoRenderSettings {
            high_quality_scaling: true,
            perceptual_gamut: true,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            hdr_tone_map: HdrToneMapMode::Spline,
            ..defaults
        };
        assert_eq!(F::for_draw(&sdr, &app, false, 0.0), F::HQ);
        assert_eq!(
            F::for_draw(&sdr, &app, true, 0.0),
            F::NONE,
            "OES never scales bicubically"
        );
        // Oklab only where map_gamut runs: SDR BT.2020 and HDR.
        let sdr2020 = spec(0, ColorSpace::Bt2020, TransferFunction::Sdr);
        assert_eq!(
            F::for_draw(&sdr2020, &app, false, 0.0),
            F(F::HQ.0 | F::OKLAB.0)
        );
        let pq = spec(2, ColorSpace::Bt2020, TransferFunction::Pq);
        assert_eq!(
            F::for_draw(&pq, &app, false, 0.3),
            F(F::HDR.0 | F::HQ.0 | F::OKLAB.0 | F::CONTRAST.0)
        );
        // Contrast recovery follows the analysis, not the setting.
        assert_eq!(
            F::for_draw(&pq, &app, false, 0.0),
            F(F::HDR.0 | F::HQ.0 | F::OKLAB.0)
        );
        let hlg = spec(2, ColorSpace::Bt2020, TransferFunction::Hlg);
        assert_eq!(
            F::for_draw(&hlg, &defaults, false, 0.0),
            F(F::HDR.0 | F::OKLAB.0)
        );
        // Dolby Vision IPT is HDR whatever its transfer says.
        let dv = spec(2, ColorSpace::DolbyVisionIpt, TransferFunction::Sdr);
        assert!(F::for_draw(&dv, &defaults, false, 0.0).has(F::HDR));
        // Sharpening or debanding bring the enhance stage.
        let sharp = VideoRenderSettings {
            sharpness: 0.5,
            ..defaults
        };
        assert_eq!(F::for_draw(&sdr, &sharp, false, 0.0), F::ENHANCE);
        let deband = VideoRenderSettings {
            deband: 0.2,
            ..defaults
        };
        assert_eq!(F::for_draw(&sdr, &deband, true, 0.0), F::ENHANCE);
        // RGBA leaves before the colour pipeline: scaling and enhance only.
        let rgba = spec(1, ColorSpace::Bt2020, TransferFunction::Pq);
        let all = VideoRenderSettings {
            sharpness: 0.5,
            ..app
        };
        assert_eq!(
            F::for_draw(&rgba, &all, false, 0.3),
            F(F::HQ.0 | F::ENHANCE.0)
        );
        // The software profile keeps every SDR frame on the light program.
        assert_eq!(
            F::for_draw(&sdr, &all.without_heavy_passes(), false, 0.0),
            F::NONE
        );
        assert_eq!(
            F::for_draw(&pq, &all.without_heavy_passes(), false, 0.0),
            F::HDR,
            "software HDR: tone curve and clip only"
        );
    }

    #[test]
    fn shader_variant_sources_define_the_missing_stages() {
        use ShaderFeatures as F;
        let light = ShaderKey::display(false, F::NONE).fragment_source(true);
        for (_, name) in F::DEFINES {
            assert!(light.contains(&format!("#define {name} 1\n")), "{name}");
        }
        assert!(light.starts_with("#version 300 es\n"));
        let full = ShaderKey::display(true, F::ALL).fragment_source(true);
        assert!(!full.contains("#define VEYLO_NO_"));
        assert!(full.contains("#define VEYLO_EXTERNAL 1\n"));
        let analysis = ShaderKey::analysis(false).fragment_source(false);
        assert!(analysis.contains("#define VEYLO_ANALYSIS 1\n"));
        assert!(!analysis.contains("VEYLO_NO_HDR 1"));
        assert!(analysis.contains("#define VEYLO_NO_HQ 1\n"));
        // Every conditional block of the shader is closed.
        let opened = FRAGMENT_BODY
            .lines()
            .filter(|l| l.starts_with("#if"))
            .count();
        let closed = FRAGMENT_BODY
            .lines()
            .filter(|l| l.starts_with("#endif"))
            .count();
        assert_eq!(opened, closed);
        // The light SDR program is a fraction of the uber-shader: none of
        // the HDR, Oklab, bicubic or sharpening code survives the
        // preprocessor (checked on a crude expansion of the #if blocks).
        let kept = expand(&light);
        for gone in [
            "pq_eotf",
            "tone_map(",
            "gamut_map_oklab",
            "catmull_rom9",
            "luma_delta",
            "dv_ipt_to_lms_pq",
            "u_luma_low,",
        ] {
            assert!(!kept.contains(gone), "{gone} left in the light program");
        }
        let full_kept = expand(&ShaderKey::display(false, F::ALL).fragment_source(true));
        assert!(full_kept.contains("gamut_map_oklab(rgb)") && full_kept.contains("catmull_rom9("));
        eprintln!(
            "fragment shader lines: light {}, full {}",
            kept.lines().count(),
            full_kept.lines().count()
        );
        assert!(kept.lines().count() * 2 < full_kept.lines().count());
    }

    #[test]
    fn hardware_buffers_prefer_raw_yuv_and_keep_dolby_vision_off_the_driver() {
        use BufferContent::{Rgb, Unsupported, Yuv};
        use DmaBufImportPath::{HardwareBufferExternal, HardwareBufferYuv};
        for cs in [
            ColorSpace::Bt709,
            ColorSpace::Bt601,
            ColorSpace::Bt2020,
            ColorSpace::DolbyVisionIpt,
        ] {
            // Raw Y'CbCr whenever its program exists, Dolby Vision included.
            assert_eq!(
                hardware_buffer_path(true, true, cs, Yuv),
                Ok(HardwareBufferYuv),
                "{cs:?}"
            );
            assert_eq!(
                hardware_buffer_path(true, false, cs, Yuv),
                Ok(HardwareBufferYuv),
                "{cs:?}"
            );
            assert_eq!(
                hardware_buffer_path(false, false, cs, Yuv),
                Err(PathRefusal::NoProgram),
                "{cs:?}"
            );
            // Not a picture, whatever the programs.
            assert_eq!(
                hardware_buffer_path(true, true, cs, Unsupported),
                Err(PathRefusal::Format),
                "{cs:?}"
            );
        }
        for cs in [ColorSpace::Bt709, ColorSpace::Bt601, ColorSpace::Bt2020] {
            assert_eq!(
                hardware_buffer_path(false, true, cs, Yuv),
                Ok(HardwareBufferExternal),
                "{cs:?}"
            );
            // R'G'B' buffers never take the raw Y'CbCr program.
            assert_eq!(
                hardware_buffer_path(true, true, cs, Rgb),
                Ok(HardwareBufferExternal)
            );
            assert_eq!(
                hardware_buffer_path(true, false, cs, Rgb),
                Err(PathRefusal::NoProgram)
            );
        }
        // The driver's conversion would paint IPT-PQ-c2 purple and green:
        // a per-stream refusal.
        for content in [Yuv, Rgb] {
            assert_eq!(
                hardware_buffer_path(false, true, ColorSpace::DolbyVisionIpt, content),
                Err(PathRefusal::DolbyVision)
            );
        }
        assert_eq!(
            hardware_buffer_path(true, true, ColorSpace::DolbyVisionIpt, Rgb),
            Err(PathRefusal::DolbyVision)
        );
        assert!(PathRefusal::Format.message(0x21).contains("0x21"));
        assert!(PathRefusal::DolbyVision
            .message(0)
            .contains("GL_EXT_YUV_target"));
        assert_eq!(path_sampler(HardwareBufferYuv), Sampler::Yuv);
        assert_eq!(path_sampler(HardwareBufferExternal), Sampler::External);
        assert_eq!(
            path_sampler(DmaBufImportPath::ExternalOes),
            Sampler::External
        );
        assert_eq!(
            path_sampler(DmaBufImportPath::TwoPlaneTexture2D),
            Sampler::Planes
        );
    }

    #[test]
    fn hardware_buffer_formats_sort_into_yuv_rgb_and_other() {
        use BufferContent::{Rgb, Unsupported, Yuv};
        // Public Y'CbCr, HAL Y'CbCr (NV21, IMPLEMENTATION_DEFINED,
        // YCbCr_420_888, YV12), vendor decoder formats, unknown.
        for format in [
            0x23,
            0x36,
            0x3c,
            0x11,
            0x22,
            0x3231_5659,
            0x7fa3_0c06,
            0x109,
            0,
        ] {
            assert_eq!(ahb_format_content(format), Yuv, "{format:#x}");
        }
        for format in [0x01, 0x02, 0x03, 0x04, 0x05, 0x16, 0x2b, 0x3b] {
            assert_eq!(ahb_format_content(format), Rgb, "{format:#x}");
        }
        for format in [0x21, 0x30, 0x32, 0x35, 0x38, 0x3a] {
            assert_eq!(ahb_format_content(format), Unsupported, "{format:#x}");
        }
    }

    #[test]
    fn hardware_buffer_draw_failures_disable_only_in_a_row() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut f = DrawFailures::default();
        // Failure, success, failure: never three in a row.
        let v = f.failure(at(0), true);
        assert_eq!(
            v,
            FailureVerdict {
                log: Some(0),
                disable: false
            }
        );
        f.success();
        assert!(!f.failure(at(10), true).disable);
        assert!(!f.failure(at(20), true).disable);
        f.success();
        // Three in a row turn it off, once; the third is logged even
        // inside the quiet period, with the count it held back.
        assert_eq!(
            f.failure(at(30), true),
            FailureVerdict {
                log: None,
                disable: false
            }
        );
        assert_eq!(
            f.failure(at(40), true),
            FailureVerdict {
                log: None,
                disable: false
            }
        );
        assert_eq!(
            f.failure(at(50), true),
            FailureVerdict {
                log: Some(4),
                disable: true
            }
        );
        assert_eq!(
            f.failure(at(60), true),
            FailureVerdict {
                log: None,
                disable: false
            }
        );
        // Per-stream refusals never count, and stay rate-limited.
        let mut g = DrawFailures::default();
        for i in 0..10 {
            let v = g.failure(at(i * 100), false);
            assert!(!v.disable);
            assert_eq!(v.log.is_some(), i == 0, "{i}");
        }
        assert_eq!(g.consecutive, 0);
        // After the quiet period the next failure logs what it held back.
        assert_eq!(g.failure(at(10_000), false).log, Some(9));
    }

    #[test]
    fn image_cache_keeps_a_pool_and_lets_go_of_stale_buffers() {
        let t0 = Instant::now();
        let shape = (1920, 1088, 0x23);
        let mut cache: ImageCache<u32> = ImageCache::default();
        assert!(cache.prepare(shape, t0).is_empty());
        // A pool of CAPACITY buffers cycled twice: one miss each, then hits.
        let n = ImageCache::<u32>::CAPACITY;
        for lap in 0..2 {
            for key in 0..n {
                assert!(cache.prepare(shape, t0).is_empty());
                if lap == 0 {
                    assert!(cache.get(key, t0).is_none());
                    assert_eq!(cache.insert(key, key as u32, t0), None);
                } else {
                    assert_eq!(cache.get(key, t0), Some(&(key as u32)));
                }
            }
        }
        assert_eq!(cache.len(), n);
        // Full: the least recently used goes (key 0 was just used again,
        // so key 1 is the oldest).
        assert!(cache.get(0, t0).is_some());
        assert_eq!(cache.insert(100, 100, t0), Some(1));
        assert_eq!(cache.len(), n);
        // A failed bind takes its entry out.
        assert_eq!(cache.remove(100), Some(100));
        assert_eq!(cache.remove(100), None);
        // Idle entries go; recently used ones stay.
        let later = t0 + ImageCache::<u32>::MAX_IDLE;
        assert!(cache.get(2, later).is_some());
        let mut stale = cache.prepare(shape, later);
        stale.sort_unstable();
        assert_eq!(stale.len(), n - 2, "{stale:?}");
        assert_eq!(cache.len(), 1);
        // A new buffer size or format (a new pool) flushes everything.
        assert_eq!(cache.prepare((3840, 2160, 0x36), later), vec![2]);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.insert(7, 7, later), None);
        assert_eq!(cache.clear(), vec![7]);
    }

    #[test]
    fn external_sampling_converts_once() {
        // The driver's samplerExternalOES hands back R'G'B': the external
        // programs (display and analysis) never run the Y'CbCr matrix or
        // the range expansion on it again.
        for key in [
            ShaderKey::display(Sampler::External, ShaderFeatures::ALL),
            ShaderKey::display(Sampler::External, ShaderFeatures::NONE),
            ShaderKey::analysis(Sampler::External),
        ] {
            let kept = expand(&key.fragment_source(true));
            assert!(kept.contains("texture(ext_tex,"), "{key:?}");
            for gone in [
                "ycbcr8_to_rgb(vec3(y, c)",
                "p010_to_rgb(vec3(y, c)",
                "plane_chroma(",
                "LUMA_TAP(",
            ] {
                // Only the (unused) function definitions may remain.
                let calls = kept
                    .lines()
                    .filter(|l| l.contains(gone) && !l.trim_start().starts_with("vec"))
                    .filter(|l| !l.trim_start().starts_with("#define"))
                    .count();
                assert_eq!(calls, 0, "{key:?} still calls {gone}");
            }
        }
    }

    // -- crop geometry (Android hardware buffers) ---------------------------

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn hardware_buffer_crop_hides_the_padding_rows() {
        // An H.264 1080p picture in a 1920x1088 buffer: the coded size is
        // the buffer's (u_yuv_size), the 1080 visible rows are the picture.
        let s = VideoRenderSettings::default();
        let g = dmabuf_geometry_rect(
            (1920, 1088),
            (0, 0, 1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &s,
        );
        assert_eq!(g.transform, [1.0, 1.0, 0.0, 0.0], "1080p into 1080p is 1:1");
        assert_eq!(g.crop_offset, [0.0, 0.0]);
        assert!(
            near(g.crop[0], 1.0) && near(g.crop[1], 1080.0 / 1088.0),
            "{g:?}"
        );
        // Sampling never reaches row 1080 (the first padding row).
        assert!(near(g.luma_bounds[3], 1079.5 / 1088.0));
        assert!(near(g.chroma_bounds[3], 539.5 / 544.0));
        assert!(g.luma_bounds[3] < 1080.0 / 1088.0 && g.chroma_bounds[3] < 540.0 / 544.0);
        // Picture UV 1 lands on the bottom edge of the visible rows.
        assert!(near(g.crop[1] + g.crop_offset[1], 1080.0 / 1088.0));
        // The top-left origin case is exactly the DMA-BUF geometry.
        let view = dmabuf_geometry_view(
            (1920, 1088),
            (1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &s,
        );
        assert_eq!(g, view);
    }

    #[test]
    fn hardware_buffer_crop_with_left_and_top_offsets() {
        // A 1280x720 picture at (16, 8) in a 1344x768 buffer.
        let s = VideoRenderSettings::default();
        let (cw, ch) = (1344.0, 768.0);
        let g = dmabuf_geometry_rect(
            (1344, 768),
            (16, 8, 1280, 720),
            (1, 1),
            0,
            (1280, 720),
            FitMode::Fit,
            &s,
        );
        // The aspect (and so the transform) is the visible picture's.
        assert_eq!(g.transform, [1.0, 1.0, 0.0, 0.0]);
        // texture_uv = picture_uv * crop + crop_offset maps [0, 1] onto
        // luma texels 16..1296 x 8..728.
        assert!(near(g.crop_offset[0], 16.0 / cw) && near(g.crop_offset[1], 8.0 / ch));
        assert!(near(g.crop[0], 1280.0 / cw) && near(g.crop[1], 720.0 / ch));
        assert!(near(g.crop_offset[0] + g.crop[0], 1296.0 / cw));
        assert!(near(g.crop_offset[1] + g.crop[1], 728.0 / ch));
        // Luma clamps: first / last visible texel centres.
        let want = [16.5 / cw, 8.5 / ch, 1295.5 / cw, 727.5 / ch];
        assert!(
            g.luma_bounds.iter().zip(want).all(|(a, b)| near(*a, b)),
            "{g:?}"
        );
        // Chroma (672x384 texels): 8..648 x 4..364.
        let want = [8.5 / 672.0, 4.5 / 384.0, 647.5 / 672.0, 363.5 / 384.0];
        assert!(
            g.chroma_bounds.iter().zip(want).all(|(a, b)| near(*a, b)),
            "{g:?}"
        );
        // Odd offsets: the chroma texel holding the first visible column
        // and the one holding the last.
        let g = dmabuf_geometry_rect(
            (1344, 768),
            (3, 5, 1279, 719),
            (1, 1),
            0,
            (1280, 720),
            FitMode::Fit,
            &s,
        );
        let want = [1.5 / 672.0, 2.5 / 384.0, 640.5 / 672.0, 361.5 / 384.0];
        assert!(
            g.chroma_bounds.iter().zip(want).all(|(a, b)| near(*a, b)),
            "{g:?}"
        );
        let want = [3.5 / cw, 5.5 / ch, 1281.5 / cw, 723.5 / ch];
        assert!(
            g.luma_bounds.iter().zip(want).all(|(a, b)| near(*a, b)),
            "{g:?}"
        );
        // A rectangle reaching past the buffer is clamped to it; a zero size
        // runs to the buffer's edge.
        let g = dmabuf_geometry_rect(
            (1344, 768),
            (64, 32, 4000, 0),
            (1, 1),
            0,
            (1280, 720),
            FitMode::Stretch,
            &s,
        );
        assert!(
            near(g.crop[0], 1280.0 / cw) && near(g.crop[1], 736.0 / ch),
            "{g:?}"
        );
        assert!(near(g.luma_bounds[2], 1343.5 / cw) && near(g.luma_bounds[3], 767.5 / ch));
    }

    #[test]
    fn raw_yuv_variant_keeps_the_shader_colour_pipeline() {
        use ShaderFeatures as F;
        let app = VideoRenderSettings {
            high_quality_scaling: true,
            ..VideoRenderSettings::default()
        };
        let sdr = spec(FORMAT_YUV8, ColorSpace::Bt709, TransferFunction::Sdr);
        // Unlike the driver-converted image, raw samples scale bicubically.
        assert_eq!(F::for_draw(&sdr, &app, Sampler::Yuv, 0.0), F::HQ);
        assert_eq!(F::for_draw(&sdr, &app, Sampler::External, 0.0), F::NONE);
        let pq = spec(FORMAT_P010, ColorSpace::Bt2020, TransferFunction::Pq);
        assert_eq!(
            F::for_draw(&pq, &app, Sampler::Yuv, 0.3),
            F::for_draw(&pq, &app, Sampler::Planes, 0.3)
        );

        let source = ShaderKey::display(Sampler::Yuv, F::ALL).fragment_source(true);
        assert!(source.contains("#extension GL_EXT_YUV_target : require\n"));
        assert!(source.contains("#define VEYLO_YUV_TARGET 1\n"));
        let kept = expand(&source);
        for want in [
            "uniform highp __samplerExternal2DY2YEXT yuv_tex;",
            "uniform vec2 u_yuv_size;",
            "#define LUMA_TAP(p) texture(yuv_tex, p)",
            "#define CHROMA_TAP(p) texture(yuv_tex, p).gbgb",
            "#define P010_SCALE 1023.0",
            "#define LUMA_SIZE u_yuv_size",
            // The same conversion, HDR, scaling and enhancement stages.
            "p010_to_rgb(vec3(y, c) * P010_SCALE, u_color_space)",
            "ycbcr8_to_rgb(vec3(y, c), u_color_space)",
            "catmull_rom9(tex_uv, luma_size)",
            "luma_delta(y, tex_uv)",
            "tone_map(nits, luma_weights(u_color_space))",
            "gamut_map_oklab",
        ] {
            assert!(
                kept.contains(want),
                "{want} missing from the raw Y'CbCr program"
            );
        }
        for gone in [
            "sampler2D y_tex",
            "sampler2D uv_tex",
            "samplerExternalOES ext_tex",
            "textureLod(y_tex",
            "65535.0 / 64.0",
        ] {
            assert!(
                !kept.contains(gone),
                "{gone} left in the raw Y'CbCr program"
            );
        }
        // The planes program keeps its own taps and 16-bit P010 scale.
        let planes = ShaderKey::display(Sampler::Planes, F::ALL);
        assert!(!planes.header(true).contains("GL_EXT_YUV_target"));
        let planes = planes.fragment_source(true);
        let planes = expand(&planes);
        assert!(planes.contains("uniform highp sampler2D y_tex;"));
        assert!(!planes.contains("yuv_tex;"));
        assert!(planes.contains("#define P010_SCALE (65535.0 / 64.0)"));
        assert!(planes.contains("#define LUMA_TAP(p) textureLod(y_tex, p, 0.0)"));
        // Luminance analysis samples raw Y'CbCr too.
        let analysis = expand(&ShaderKey::analysis(Sampler::Yuv).fragment_source(true));
        assert!(analysis.contains("p010_to_rgb(vec3(y, c) * P010_SCALE, u_color_space)"));
        assert!(analysis.contains("yuv_tex;"));
    }

    /// Every raw Y'CbCr variant (no GPU here has `GL_EXT_YUV_target`)
    /// passes the Khronos reference compiler, when it is installed; the
    /// other samplers' plain programs and the byte-split P010 programs too
    /// (strict GLES compilers such as PowerVR's run those).
    #[test]
    fn raw_yuv_variants_pass_glslang() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let run = |source: &str, stage: &str| -> Option<(bool, String)> {
            let mut child = Command::new("glslangValidator")
                .args(["--stdin", "-S", stage])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .ok()?;
            child.stdin.take()?.write_all(source.as_bytes()).ok()?;
            let out = child.wait_with_output().ok()?;
            let log = String::from_utf8_lossy(&out.stdout).into_owned();
            Some((out.status.success(), log))
        };
        if run("#version 300 es\nvoid main() {}\n", "vert").is_none() {
            eprintln!("skipping: no glslangValidator");
            return;
        }
        let mut keys = vec![
            ShaderKey::display(Sampler::Planes, ShaderFeatures::ALL),
            ShaderKey::display(Sampler::External, ShaderFeatures::ALL),
            ShaderKey::analysis(Sampler::Yuv),
        ];
        keys.extend(
            (0..=ShaderFeatures::ALL.0)
                .map(|bits| ShaderKey::display(Sampler::Yuv, ShaderFeatures(bits))),
        );
        // Byte-split P010 programs (texelFetch, joined in highp).
        keys.extend(
            [
                ShaderKey::display(Sampler::Planes, ShaderFeatures::NONE),
                ShaderKey::display(Sampler::Planes, ShaderFeatures::ALL),
                ShaderKey::analysis(Sampler::Planes),
            ]
            .map(|key| key.for_format(FORMAT_P010_RG8)),
        );
        keys.push(
            ShaderKey::display(Sampler::Yuv, ShaderFeatures::ALL).specialised(SpecConsts {
                format: FORMAT_P010,
                color_space: 2,
                transfer: 1,
                hdr_mode: 4,
                output_gamut: 1,
                range: 0,
            }),
        );
        // A Dolby Vision program (the RPU reshaping block).
        keys.push(
            ShaderKey::display(Sampler::Planes, ShaderFeatures::ALL).specialised(SpecConsts {
                format: FORMAT_P010,
                color_space: 3,
                transfer: 1,
                hdr_mode: 0,
                output_gamut: 0,
                range: 1,
            }),
        );
        for key in keys {
            let (ok, log) = run(&key.fragment_source(true), "frag").expect("glslangValidator ran");
            assert!(ok, "{key:?} fragment shader:\n{log}");
            let vertex = format!("{}{VERTEX_BODY}", key.vertex_header(true));
            let (ok, log) = run(&vertex, "vert").expect("glslangValidator ran");
            assert!(ok, "{key:?} vertex shader:\n{log}");
        }
        // Desktop GL 3.3 (macOS's CGL context) builds the plane programs.
        for key in [
            ShaderKey::display(Sampler::Planes, ShaderFeatures::ALL),
            ShaderKey::analysis(Sampler::Planes),
        ] {
            let (ok, log) = run(&key.fragment_source(false), "frag").expect("glslangValidator ran");
            assert!(ok, "{key:?} desktop fragment shader:\n{log}");
        }
    }

    /// Byte-split P010 programs (`VEYLO_BYTE_SPLIT`) read their planes
    /// with `texelFetch` only and filter the joined texels in the shader:
    /// no hardware-filtered tap of a byte plane survives the preprocessor
    /// in any of them (display, bicubic, specialised, analysis). Every other
    /// program is left as it was, with no byte-split code.
    #[test]
    fn byte_split_programs_fetch_texels_only() {
        use ShaderFeatures as F;
        let spec = SpecConsts {
            format: FORMAT_P010_RG8,
            color_space: 2,
            transfer: 1,
            hdr_mode: 4,
            output_gamut: 0,
            range: 0,
        };
        let split = [
            ShaderKey::display(Sampler::Planes, F::NONE),
            ShaderKey::display(Sampler::Planes, F::ALL),
            ShaderKey::display(Sampler::Planes, F::ALL).specialised(spec),
            ShaderKey::analysis(Sampler::Planes),
        ]
        .map(|key| key.for_format(FORMAT_P010_RG8));
        for key in split {
            assert!(key.byte_split && !key.is_base(), "{key:?}");
            let source = key.fragment_source(true);
            assert!(source.contains("#define VEYLO_BYTE_SPLIT 1\n"), "{key:?}");
            let kept = expand(&source);
            for want in [
                "texelFetch(y_tex, p, 0)",
                "texelFetch(uv_tex, p, 0)",
                "#define LUMA_TAP(p) vec4(luma_bilinear(p), 0.0, 0.0, 1.0)",
                "#define CHROMA_TAP(p) vec4(chroma_bilinear(p), 0.0, 1.0)",
            ] {
                assert!(kept.contains(want), "{key:?}: {want} missing");
            }
            for gone in [
                "texture(y_tex",
                "texture(uv_tex",
                "textureLod(y_tex",
                "textureLod(uv_tex",
                "u16_of_bytes(t.",
                "catmull_rom9(",
                "uniform int u_format;",
            ] {
                assert!(!kept.contains(gone), "{key:?}: {gone} left in");
            }
        }
        let full = expand(&split[1].fragment_source(true));
        assert!(full.contains("? catmull_rom16(tex_uv, luma_size)"));
        assert!(full.contains("const int u_format = 3;"));
        // Only CPU planes of byte-split P010 take it.
        for (sampler, format) in [
            (Sampler::Planes, FORMAT_YUV8),
            (Sampler::Planes, FORMAT_RGBA),
            (Sampler::Planes, FORMAT_P010),
            (Sampler::External, FORMAT_P010_RG8),
            (Sampler::Yuv, FORMAT_P010_RG8),
        ] {
            for key in [
                ShaderKey::display(sampler, F::ALL),
                ShaderKey::display(sampler, F::NONE),
                ShaderKey::analysis(sampler),
            ] {
                let key = key.for_format(format);
                assert!(!key.byte_split, "{key:?}");
                let source = key.fragment_source(true);
                assert!(!source.contains("VEYLO_BYTE_SPLIT 1"), "{key:?}");
                let kept = expand(&source);
                assert!(!kept.contains("texelFetch("), "{key:?}");
                assert!(!kept.contains("catmull_rom16"), "{key:?}");
            }
        }
        assert!(ShaderKey::display(Sampler::Planes, F::NONE).is_base());
    }

    /// The lines a GLSL preprocessor keeps from `src`, for its `#define X 1`
    /// / `#ifdef` / `#ifndef` / `#if !defined(A) && !defined(B)` / `#else`
    /// / `#endif` subset.
    fn expand(src: &str) -> String {
        let mut defined = std::collections::HashSet::new();
        let mut stack: Vec<(bool, bool)> = Vec::new(); // (parent live, this branch live)
        let mut out = String::new();
        let live = |stack: &[(bool, bool)]| stack.iter().all(|&(p, b)| p && b);
        for line in src.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("#ifdef ") {
                let parent = live(&stack);
                stack.push((parent, defined.contains(rest.trim())));
            } else if let Some(rest) = t.strip_prefix("#ifndef ") {
                let parent = live(&stack);
                stack.push((parent, !defined.contains(rest.trim())));
            } else if let Some(rest) = t.strip_prefix("#if ") {
                let parent = live(&stack);
                let all_undefined = rest.split("&&").all(|term| {
                    let name = term
                        .trim()
                        .trim_start_matches("!defined(")
                        .trim_end_matches(')');
                    !defined.contains(name)
                });
                stack.push((parent, all_undefined));
            } else if t.starts_with("#else") {
                let top = stack.last_mut().expect("#else without #if");
                top.1 = !top.1;
            } else if t.starts_with("#endif") {
                stack.pop().expect("#endif without #if");
            } else if live(&stack) {
                if let Some(rest) = t.strip_prefix("#define ") {
                    // Macro names end at whitespace or their parameter list.
                    let name = rest.split(|c: char| c.is_whitespace() || c == '(').next();
                    defined.insert(name.unwrap_or("").to_string());
                }
                // Live definitions stay in the output (the tests look for
                // the sampling macros a variant ends up with).
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(stack.is_empty(), "unbalanced #if");
        out
    }

    #[test]
    fn software_gl_turns_heavy_passes_off() {
        for software in [
            "Apple Software Renderer",
            "Apple Paravirtual device",
            "Android Emulator OpenGL ES Translator (Google SwiftShader)",
            "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), \
             SwiftShader driver-5.0.0)",
            "softpipe",
            "Software Rasterizer",
            "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0)",
        ] {
            assert!(is_software_gl(software), "{software}");
        }
        for hardware in [
            "AMD Radeon Graphics (radeonsi, gfx1103)",
            "llvmpipe (LLVM 19.1.7, 256 bits)",
            "Mali-G78",
            "Adreno (TM) 650",
            "ANGLE (Apple, ANGLE Metal Renderer: Apple M2, Unspecified Version)",
        ] {
            assert!(!is_software_gl(hardware), "{hardware}");
        }
        let heavy = VideoRenderSettings {
            high_quality_scaling: true,
            deband: 0.5,
            sharpness: 0.5,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            perceptual_gamut: true,
            brightness: 0.1,
            ..VideoRenderSettings::default()
        };
        let light = heavy.without_heavy_passes();
        assert!(!light.high_quality_scaling && !light.dynamic_peak && !light.perceptual_gamut);
        assert_eq!(
            (light.deband, light.sharpness, light.contrast_recovery),
            (0.0, 0.0, 0.0)
        );
        assert_eq!(light.brightness, 0.1, "picture controls stay");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::hwdec::{probe_vaapi_dmabuf_with, DRM_FORMAT_NV12, DRM_FORMAT_P010};
    use crate::render::uv_transform;
    use crate::{DmaBufExport, TransferFunction};
    use std::os::fd::RawFd;

    fn skip(why: &str) {
        eprintln!("skipping: {why}");
    }

    // -- pure geometry ------------------------------------------------------

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn sar_and_rotation_shape_the_geometry() {
        // 720x576 anamorphic 16:9 (SAR 64:45) fills a 16:9 target.
        let g = dmabuf_geometry_oriented(
            (720, 576),
            (720, 576),
            (64, 45),
            0,
            (1920, 1080),
            FitMode::Fit,
        );
        assert!(
            g.transform
                .iter()
                .zip([1.0, 1.0, 0.0, 0.0])
                .all(|(a, b)| close(*a, b)),
            "{g:?}"
        );
        assert_eq!(g.rotation, 0);
        // A 1920x1088 surface holding 1920x1080, rotated 90: portrait target
        // is filled, crop and texel bounds still describe the coded surface.
        for (deg, quarter) in [(90u16, 1u32), (270, 3)] {
            let g = dmabuf_geometry_oriented(
                (1920, 1088),
                (1920, 1080),
                (1, 1),
                deg,
                (1080, 1920),
                FitMode::Fit,
            );
            assert!(
                g.transform
                    .iter()
                    .zip([1.0, 1.0, 0.0, 0.0])
                    .all(|(a, b)| close(*a, b)),
                "{deg}: {g:?}"
            );
            assert_eq!(g.rotation, quarter);
            assert!(close(g.crop[1], 1080.0 / 1088.0));
            // In a landscape target the rotated picture is pillarboxed.
            let g = dmabuf_geometry_oriented(
                (1920, 1088),
                (1920, 1080),
                (1, 1),
                deg,
                (1920, 1080),
                FitMode::Fit,
            );
            assert!(g.transform[0] > 1.0 && close(g.transform[1], 1.0), "{g:?}");
        }
        let g = dmabuf_geometry_oriented(
            (1920, 1080),
            (1920, 1080),
            (1, 1),
            180,
            (1920, 1080),
            FitMode::Fit,
        );
        assert_eq!(g.rotation, 2);
        // The plain call is the unrotated, square-pixel case.
        assert_eq!(
            dmabuf_geometry((1920, 1088), (1920, 1080), (1000, 1000), FitMode::Fit),
            dmabuf_geometry_oriented(
                (1920, 1088),
                (1920, 1080),
                (1, 1),
                0,
                (1000, 1000),
                FitMode::Fit
            )
        );
    }

    #[test]
    fn crop_hides_vaapi_padding_rows() {
        // VA-API pads 1080 to 1088: only the top 1080 rows are picture.
        let g = dmabuf_geometry((1920, 1088), (1920, 1080), (1920, 1080), FitMode::Fit);
        assert_eq!(g.transform, [1.0, 1.0, 0.0, 0.0], "1080p into 1080p is 1:1");
        assert!(close(g.crop[0], 1.0));
        assert!(close(g.crop[1], 1080.0 / 1088.0));
        // Sampling stops at the centre of the last visible row / column...
        assert!(close(g.luma_bounds[3], 1079.5 / 1088.0));
        assert!(close(g.luma_bounds[2], 1919.5 / 1920.0));
        assert!(close(g.chroma_bounds[3], 539.5 / 544.0));
        assert!(close(g.chroma_bounds[2], 959.5 / 960.0));
        // ...which lies inside the visible share of the texture.
        assert!(g.luma_bounds[3] < g.crop[1]);
        assert!(g.chroma_bounds[3] < g.crop[1]);
        // The first texel centres bound the other side.
        assert!(close(g.luma_bounds[0], 0.5 / 1920.0));
        assert!(close(g.chroma_bounds[1], 0.5 / 544.0));
    }

    #[test]
    fn zero_or_oversized_display_means_whole_surface() {
        for display in [(0, 0), (4000, 4000)] {
            let g = dmabuf_geometry((1280, 720), display, (1280, 720), FitMode::Fill);
            assert_eq!(g.crop, [1.0, 1.0]);
            assert_eq!(g.transform, [1.0, 1.0, 0.0, 0.0]);
        }
    }

    #[test]
    fn fit_fill_stretch_use_the_display_aspect() {
        // Aspect comes from the cropped 1920x1080 picture, not the coded 1088.
        let fit = dmabuf_geometry((1920, 1088), (1920, 1080), (1000, 1000), FitMode::Fit);
        assert_eq!(
            fit.transform,
            uv_transform(1920, 1080, 1000, 1000, FitMode::Fit)
        );
        assert!(close(fit.transform[0], 1.0));
        assert!(close(fit.transform[1], 16.0 / 9.0));
        let fill = dmabuf_geometry((1920, 1088), (1920, 1080), (1000, 1000), FitMode::Fill);
        assert!(close(fill.transform[0], 9.0 / 16.0));
        assert!(close(fill.transform[1], 1.0));
        let stretch = dmabuf_geometry((1920, 1088), (1920, 1080), (1000, 1000), FitMode::Stretch);
        assert_eq!(stretch.transform, [1.0, 1.0, 0.0, 0.0]);
        // The crop is independent of the fit.
        for g in [fit, fill, stretch] {
            assert!(close(g.crop[1], 1080.0 / 1088.0));
        }
    }

    #[test]
    fn odd_sizes_round_chroma_up() {
        let g = dmabuf_geometry((1281, 721), (1279, 719), (640, 360), FitMode::Stretch);
        // Chroma planes are ceil(w/2) x ceil(h/2): 641 x 361, visible 640 x 360.
        assert!(close(g.chroma_bounds[2], 639.5 / 641.0));
        assert!(close(g.chroma_bounds[3], 359.5 / 361.0));
        assert!(close(g.luma_bounds[2], 1278.5 / 1281.0));
    }

    #[test]
    fn shader_headers_match_context_flavour() {
        assert!(shader_header(true, Sampler::Planes, true).starts_with("#version 300 es\n"));
        let ext = shader_header(true, Sampler::External, true);
        assert!(ext.contains("GL_OES_EGL_image_external_essl3"));
        assert!(ext.contains("#define VEYLO_EXTERNAL"));
        assert!(!ext.contains("GL_EXT_YUV_target") && !ext.contains("VEYLO_YUV_TARGET"));
        assert!(shader_header(false, Sampler::Planes, true).starts_with("#version 330 core\n"));
        // Raw Y'CbCr: both extensions before the first declaration, the
        // YUV one in the fragment shader only.
        let yuv = shader_header(true, Sampler::Yuv, true);
        assert_eq!(
            yuv,
            "#version 300 es\n\
             #extension GL_OES_EGL_image_external_essl3 : require\n\
             #extension GL_EXT_YUV_target : require\n\
             precision highp float;\nprecision highp int;\n\
             #define VEYLO_YUV_TARGET 1\n"
        );
        let yuv_vs = shader_header(true, Sampler::Yuv, false);
        assert!(!yuv_vs.contains("GL_EXT_YUV_target") && yuv_vs.contains("VEYLO_YUV_TARGET"));
        // Every other sampler's vertex preamble is its fragment one.
        for sampler in [Sampler::Planes, Sampler::External] {
            let key = ShaderKey::display(sampler, ShaderFeatures::ALL);
            assert_eq!(key.vertex_header(true), key.header(true));
        }
    }

    // -- live EGL / GPU -----------------------------------------------------

    #[test]
    fn probe_reports_egl_and_gl() {
        let probe = match probe_egl_dmabuf() {
            Ok(p) => p,
            Err(e) => return skip(&format!("no headless EGL: {e}")),
        };
        eprintln!("{probe:#?}");
        assert!(!probe.egl_vendor.is_empty());
        assert!(probe.egl_version.starts_with('1'), "{}", probe.egl_version);
        assert!(!probe.gl_renderer.is_empty());
        assert!(
            probe.gl_version.starts_with("OpenGL ES 3"),
            "{}",
            probe.gl_version
        );
        // Probing twice works: the first probe tore everything down cleanly.
        let again = probe_egl_dmabuf().expect("second probe");
        assert_eq!(again, probe);
    }

    /// A CPU mapping of a dma-buf, bracketed by `DMA_BUF_IOCTL_SYNC`.
    struct Mapping {
        fd: RawFd,
        ptr: *mut u8,
        len: usize,
    }

    /// `_IOW('b', 0, struct dma_buf_sync)`.
    const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
    const DMA_BUF_SYNC_WRITE: u64 = 2;
    const DMA_BUF_SYNC_END: u64 = 4;

    fn dma_buf_sync(fd: RawFd, flags: u64) {
        let arg = flags;
        unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC as _, &arg) };
    }

    impl Mapping {
        fn new(export: &DmaBufExport) -> Option<Self> {
            let fd = export.fd.as_raw_fd();
            unsafe {
                let len = libc::lseek(fd, 0, libc::SEEK_END);
                libc::lseek(fd, 0, libc::SEEK_SET);
                if len <= 0 {
                    return None;
                }
                let ptr = libc::mmap(
                    std::ptr::null_mut(),
                    len as usize,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                );
                if ptr == libc::MAP_FAILED {
                    return None;
                }
                dma_buf_sync(fd, DMA_BUF_SYNC_WRITE);
                Some(Self {
                    fd,
                    ptr: ptr.cast(),
                    len: len as usize,
                })
            }
        }

        fn bytes(&mut self) -> &mut [u8] {
            unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            dma_buf_sync(self.fd, DMA_BUF_SYNC_WRITE | DMA_BUF_SYNC_END);
            unsafe { libc::munmap(self.ptr.cast(), self.len) };
        }
    }

    /// Paints a coded surface through `sample(x, y) -> [Y, Cb, Cr]` codes
    /// (chroma taken at even x/y), `bytes` per sample, P010 codes shifted
    /// into the top 10 bits. Returns false if the planes do not fit the map.
    fn paint(
        map: &mut Mapping,
        export: &DmaBufExport,
        bytes: usize,
        sample: impl Fn(u32, u32) -> [u16; 3],
    ) -> bool {
        let (w, h) = (export.width as usize, export.height as usize);
        let (y_plane, uv_plane) = (export.planes[0], export.planes[1]);
        let y_end = y_plane.offset as usize + y_plane.pitch as usize * h;
        let uv_end = uv_plane.offset as usize + uv_plane.pitch as usize * h.div_ceil(2);
        if y_end > map.len || uv_end > map.len {
            return false;
        }
        let shift = if bytes == 2 { 6 } else { 0 };
        let put = |buf: &mut [u8], at: usize, v: u16| {
            if bytes == 2 {
                buf[at..at + 2].copy_from_slice(&(v << shift).to_le_bytes());
            } else {
                buf[at] = v as u8;
            }
        };
        let buf = map.bytes();
        for y in 0..h {
            for x in 0..w {
                let at = y_plane.offset as usize + y * y_plane.pitch as usize + x * bytes;
                put(buf, at, sample(x as u32, y as u32)[0]);
            }
        }
        for cy in 0..h.div_ceil(2) {
            for cx in 0..w.div_ceil(2) {
                let [_, cb, cr] = sample(cx as u32 * 2, cy as u32 * 2);
                let at = uv_plane.offset as usize + cy * uv_plane.pitch as usize + cx * 2 * bytes;
                put(buf, at, cb);
                put(buf, at + bytes, cr);
            }
        }
        true
    }

    fn px(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        pixels[i..i + 4].try_into().unwrap()
    }

    #[track_caller]
    fn assert_px(pixels: &[u8], width: u32, x: u32, y: u32, want: [u8; 3], tol: u8, what: &str) {
        let got = px(pixels, width, x, y);
        assert_eq!(got[3], 255, "{what}: alpha at ({x}, {y})");
        for c in 0..3 {
            assert!(
                got[c].abs_diff(want[c]) <= tol,
                "{what}: pixel ({x}, {y}) = {got:?}, want {want:?} +- {tol}"
            );
        }
    }

    /// BT.709 limited-range codes of the quadrant test picture: red, blue,
    /// white, black; rows past the display height are (0, 0, 0), which
    /// converts to bright green if it ever leaks into the picture.
    const RED: [u16; 3] = [63, 102, 240];
    const BLUE: [u16; 3] = [32, 240, 118];
    const WHITE: [u16; 3] = [235, 128, 128];
    const BLACK: [u16; 3] = [16, 128, 128];
    const PADDING: [u16; 3] = [0, 0, 0];

    fn quadrants(display: (u32, u32)) -> impl Fn(u32, u32) -> [u16; 3] {
        move |x, y| {
            if y >= display.1 || x >= display.0 {
                return PADDING;
            }
            match (y >= display.1 / 2, x >= display.0 / 2) {
                (false, false) => RED,
                (false, true) => BLUE,
                (true, false) => WHITE,
                (true, true) => BLACK,
            }
        }
    }

    fn zero_copy_frame(
        export: DmaBufExport,
        display: (u32, u32),
        format: PixelFormat,
        color_space: ColorSpace,
        transfer: TransferFunction,
    ) -> ZeroCopyFrame {
        ZeroCopyFrame {
            dmabuf: export,
            display_width: display.0,
            display_height: display.1,
            pts_secs: 0.0,
            format,
            color_space,
            transfer,
            surface_lease: None,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            crop_origin: (0, 0),
            chroma_location: crate::ChromaLocation::default(),
            deinterlace: None,
            dovi: None,
        }
    }

    fn headless() -> Option<EglDmaBufRenderer> {
        match EglDmaBufRenderer::new_headless() {
            // These tests predate CPU-only renderers: they keep skipping
            // where a renderer used to need DMA-BUF import.
            Ok(r) if !r.supports_dmabuf_import() => {
                skip("headless EGL renderer without DMA-BUF import");
                None
            }
            Ok(r) => {
                eprintln!("renderer: {r:?}");
                Some(r)
            }
            Err(e) => {
                skip(&format!("no headless EGL renderer: {e}"));
                None
            }
        }
    }

    /// End-to-end zero copy: a real VA-API NV12 surface, exported as a
    /// DMA-BUF, imported into EGL and drawn by the GPU.
    #[test]
    fn nv12_vaapi_dmabuf_renders_zero_copy() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (1920, 1080);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API DMA-BUF export: {e}")),
        };
        assert_eq!(export.fourcc, DRM_FORMAT_NV12);
        eprintln!(
            "NV12 surface {}x{} modifier {:#x} planes {:?}",
            export.width, export.height, export.modifier, export.planes
        );
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, quadrants(display)))
            .unwrap_or(false);
        if !painted {
            eprintln!("dma-buf is not CPU-mappable here: checking the draw only");
        }
        let frame = zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );

        // Native size, Stretch: every quadrant lands where it belongs.
        let (w, h) = display;
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("NV12 zero-copy render");
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        assert_eq!(renderer.live_egl_images(), 0, "EGL images destroyed");
        let path = renderer.import_path(PixelFormat::Nv12);
        eprintln!("NV12 import path: {path:?}");
        assert!(path.is_some());
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 255));
        if !painted {
            return;
        }
        assert_px(&pixels, w, w / 4, h / 4, [255, 0, 0], 4, "red (top-left)");
        assert_px(
            &pixels,
            w,
            w * 3 / 4,
            h / 4,
            [0, 0, 255],
            4,
            "blue (top-right)",
        );
        assert_px(
            &pixels,
            w,
            w / 4,
            h * 3 / 4,
            [255, 255, 255],
            4,
            "white (bottom-left)",
        );
        assert_px(
            &pixels,
            w,
            w * 3 / 4,
            h * 3 / 4,
            [0, 0, 0],
            4,
            "black (bottom-right)",
        );
        // The last picture row is the picture, not the padding.
        assert_px(&pixels, w, 10, h - 1, [255, 255, 255], 4, "bottom row");

        // Upscaled vertically, the bottom output rows sample past the last
        // visible texel centre: the clamp keeps the green padding out.
        let (uw, uh) = (960, 1440);
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, uw, uh, FitMode::Stretch)
            .expect("upscaled render");
        for y in [uh - 1, uh - 2] {
            assert_px(
                &pixels,
                uw,
                10,
                y,
                [255, 255, 255],
                4,
                "no padding bleed (white)",
            );
            assert_px(
                &pixels,
                uw,
                uw - 10,
                y,
                [0, 0, 0],
                4,
                "no padding bleed (black)",
            );
        }

        // Fit into a square: black bars above and below the 16:9 picture.
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, 1000, 1000, FitMode::Fit)
            .expect("fit render");
        let bar = (1000.0 - 1000.0 * 9.0 / 16.0) / 2.0;
        assert_px(&pixels, 1000, 500, 5, [0, 0, 0], 1, "top bar");
        assert_px(
            &pixels,
            1000,
            250,
            bar as u32 + 60,
            [255, 0, 0],
            4,
            "fit red",
        );
        assert_px(
            &pixels,
            1000,
            250,
            1000 - bar as u32 - 60,
            [255, 255, 255],
            4,
            "fit white",
        );
        assert_px(&pixels, 1000, 500, 995, [0, 0, 0], 1, "bottom bar");

        // Fill into a square: no bars, the sides are cropped.
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, 1000, 1000, FitMode::Fill)
            .expect("fill render");
        assert_px(&pixels, 1000, 100, 5, [255, 0, 0], 4, "fill red at the top");
        assert_px(
            &pixels,
            1000,
            900,
            5,
            [0, 0, 255],
            4,
            "fill blue at the top",
        );
        assert_px(
            &pixels,
            1000,
            100,
            995,
            [255, 255, 255],
            4,
            "fill white at the bottom",
        );
        assert_eq!(renderer.live_egl_images(), 0);
    }

    /// The window path: draw into whatever framebuffer is bound, GL
    /// orientation (row 0 of the framebuffer is the bottom of the picture).
    #[test]
    fn nv12_renders_into_the_bound_framebuffer() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (1280, 720);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API DMA-BUF export: {e}")),
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, quadrants(display)))
            .unwrap_or(false);
        let frame = zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        let (w, h) = (640, 360);
        {
            let _current = renderer.bind_owned().unwrap();
            renderer.ensure_target(w, h).unwrap();
            unsafe { (renderer.gl.bind_framebuffer)(GL_FRAMEBUFFER, renderer.target.fbo) };
        }
        for _ in 0..8 {
            renderer
                .render_dmabuf_to_current_fb(&frame, w, h, FitMode::Fit)
                .expect("draw into bound framebuffer");
        }
        assert_eq!(renderer.live_egl_images(), 0);
        let pixels = {
            let _current = renderer.bind_owned().unwrap();
            renderer.read_target(w, h).unwrap()
        };
        if painted {
            // glReadPixels row 0 = window bottom = picture bottom.
            assert_px(
                &pixels,
                w,
                w / 4,
                h / 4,
                [255, 255, 255],
                4,
                "bottom-left white",
            );
            assert_px(&pixels, w, w / 4, h * 3 / 4, [255, 0, 0], 4, "top-left red");
        }
    }

    #[test]
    fn p010_vaapi_dmabuf_renders_sdr_and_hdr() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (1920, 1080);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::P010, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API P010 DMA-BUF export: {e}")),
        };
        assert_eq!(export.fourcc, DRM_FORMAT_P010);
        eprintln!(
            "P010 surface {}x{} modifier {:#x} planes {:?}",
            export.width, export.height, export.modifier, export.planes
        );
        // 10-bit codes: left half bright, right half black, padding zeros.
        // PQ 1000 nits: Y = 64 + 876 * PQ(0.1) = 723.
        let left = [723, 512, 512];
        let right = [64, 512, 512];
        let painted = Mapping::new(&export)
            .map(|mut map| {
                paint(&mut map, &export, 2, |x, y| {
                    if y >= display.1 {
                        PADDING
                    } else if x < display.0 / 2 {
                        left
                    } else {
                        right
                    }
                })
            })
            .unwrap_or(false);
        let info = renderer.info().clone();
        let can_import = info.has_r16_norm || renderer.external_program.is_some();
        let mut frame = zero_copy_frame(
            export,
            display,
            PixelFormat::P010,
            ColorSpace::Bt2020,
            TransferFunction::Pq,
        );
        let (w, h) = (960, 540);
        let pixels = match renderer.render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch) {
            Ok(p) => p,
            Err(e) if !can_import => return skip(&format!("P010 not importable here: {e}")),
            Err(e) => panic!("P010 zero-copy render: {e}"),
        };
        assert_eq!(renderer.live_egl_images(), 0);
        eprintln!(
            "P010 import path: {:?}",
            renderer.import_path(PixelFormat::P010)
        );
        if !painted {
            return;
        }
        // HDR10: 1000-nit grey tone-maps to a bright neutral grey; black stays black.
        let hdr = px(&pixels, w, w / 4, h / 2);
        eprintln!("PQ 1000-nit grey -> {hdr:?}");
        assert!(hdr[0] > 200, "bright: {hdr:?}");
        assert!(
            hdr[0].abs_diff(hdr[1]) <= 3 && hdr[1].abs_diff(hdr[2]) <= 3,
            "neutral: {hdr:?}"
        );
        assert_px(&pixels, w, w * 3 / 4, h / 2, [0, 0, 0], 2, "PQ black");
        // Bottom row: cropped, no green padding.
        let bottom = px(&pixels, w, w / 4, h - 1);
        assert!(
            bottom[1].abs_diff(bottom[0]) <= 3,
            "no green bar: {bottom:?}"
        );

        // The same codes as SDR BT.2020 stay neutral; SDR grey is darker
        // than the tone-mapped 1000-nit HDR grey.
        frame.transfer = TransferFunction::Sdr;
        let sdr = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("P010 SDR render");
        let grey = px(&sdr, w, w / 4, h / 2);
        let expect = ((723.0 - 64.0) / 876.0 * 255.0_f64).round() as u8;
        assert_px(&sdr, w, w / 4, h / 2, [expect; 3], 3, "SDR P010 grey");
        assert!(grey[0] < hdr[0], "SDR {grey:?} vs HDR {hdr:?}");
    }

    /// The `samplerExternalOES` fallback (driver-side Y'CbCr conversion)
    /// draws the same picture as the two-plane path, cropped the same way.
    #[test]
    fn external_oes_fallback_matches_two_plane() {
        let Some(mut renderer) = headless() else {
            return;
        };
        if renderer.external_program.is_none() {
            return skip("no GL_OES_EGL_image_external_essl3");
        }
        for (format, bytes) in [(PixelFormat::Nv12, 1), (PixelFormat::P010, 2)] {
            let display = (1920, 1080);
            let export = match probe_vaapi_dmabuf_with(format, display.0, display.1) {
                Ok(e) => e,
                Err(e) => return skip(&format!("no VA-API {format:?} export: {e}")),
            };
            // 8-bit quadrant codes, scaled to 10 bits for P010.
            let scale = if bytes == 2 { 4 } else { 1 };
            let painted = Mapping::new(&export)
                .map(|mut map| {
                    let q = quadrants(display);
                    paint(&mut map, &export, bytes, |x, y| q(x, y).map(|c| c * scale))
                })
                .unwrap_or(false);
            if !painted {
                return skip("dma-buf is not CPU-mappable");
            }
            let frame = zero_copy_frame(
                export,
                display,
                format,
                ColorSpace::Bt709,
                TransferFunction::Sdr,
            );
            let (w, h) = (960, 1440);
            let two_plane = renderer
                .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("two-plane render");
            // Force the external path for this format.
            match format {
                PixelFormat::P010 => renderer.p010_path = Some(DmaBufImportPath::ExternalOes),
                _ => renderer.nv12_path = Some(DmaBufImportPath::ExternalOes),
            }
            let external = match renderer.render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{format:?} external import failed, two-plane only: {e}");
                    continue;
                }
            };
            assert_eq!(
                renderer.import_path(format),
                Some(DmaBufImportPath::ExternalOes)
            );
            assert_eq!(renderer.live_egl_images(), 0);
            let what = format!("{format:?} external");
            assert_px(&external, w, w / 4, h / 4, [255, 0, 0], 6, &what);
            assert_px(&external, w, w * 3 / 4, h / 4, [0, 0, 255], 6, &what);
            assert_px(&external, w, w / 4, h * 3 / 4, [255, 255, 255], 6, &what);
            assert_px(&external, w, w * 3 / 4, h * 3 / 4, [0, 0, 0], 6, &what);
            // Cropped: the upscaled bottom row shows no padding.
            assert_px(&external, w, 10, h - 1, [255, 255, 255], 6, &what);
            assert_px(&external, w, w - 10, h - 1, [0, 0, 0], 6, &what);
            let worst = two_plane
                .iter()
                .zip(&external)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            eprintln!("{format:?}: two-plane vs external max channel difference {worst}");
        }
    }

    #[test]
    fn renderer_rejects_foreign_formats_and_empty_targets() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, 64, 64) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API DMA-BUF export: {e}")),
        };
        let mut frame = zero_copy_frame(
            export,
            (64, 64),
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        assert!(renderer
            .render_dmabuf_to_fbo(&frame, 0, 10, FitMode::Fit)
            .is_err());
        frame.dmabuf.fourcc = u32::from_le_bytes(*b"YUYV");
        let err = renderer
            .render_dmabuf_to_fbo(&frame, 64, 64, FitMode::Fit)
            .unwrap_err();
        assert!(err.to_string().contains("not NV12 or P010"), "{err}");
        assert_eq!(renderer.live_egl_images(), 0);
        // A failed call leaves the renderer usable.
        frame.dmabuf.fourcc = DRM_FORMAT_NV12;
        renderer
            .render_dmabuf_to_fbo(&frame, 64, 64, FitMode::Fit)
            .expect("render after a rejected frame");
    }

    #[test]
    fn attaches_to_a_context_made_current_elsewhere() {
        let egl = match egl_api() {
            Ok(egl) => egl,
            Err(e) => return skip(&e.to_string()),
        };
        let owned = match OwnedContext::new_headless(egl) {
            Ok(o) => o,
            Err(e) => return skip(&e.to_string()),
        };
        let _current = CurrentGuard::bind(egl, owned.display.raw, owned.context).unwrap();
        let renderer =
            unsafe { EglDmaBufRenderer::new_in_current_gl_context(std::ptr::null_mut()) }
                .expect("attach to current context");
        assert!(!renderer.owns_context());
        assert!(
            !renderer.exclusive_context(),
            "an attached context is shared"
        );
        assert_eq!(renderer.info().egl_platform, "current");
        assert!(renderer.info().gl_version.starts_with("OpenGL ES"));
        drop(renderer);
        // The caller's context is untouched and still current.
        assert_eq!(unsafe { (egl.get_current_context)() }, owned.context);
    }

    // -- CPU frames -----------------------------------------------------------

    #[test]
    fn plane_upload_uses_row_length_or_repacks() {
        let data: Vec<u8> = (0..64).collect();
        // Tight rows: no row length, borrowed.
        let tight = plane_upload(&data, 8, (4, 2), NV12_CHROMA, "tight").unwrap();
        assert_eq!(tight.row_length, 0);
        assert!(matches!(tight.data, Cow::Borrowed(_)));
        assert_eq!(tight.data.len(), 16);
        // Whole-texel padding: uploaded in place through GL_UNPACK_ROW_LENGTH.
        let padded = plane_upload(&data, 12, (4, 3), NV12_CHROMA, "padded").unwrap();
        assert_eq!(padded.row_length, 6, "12-byte stride / 2 bytes per texel");
        assert!(matches!(padded.data, Cow::Borrowed(_)));
        assert_eq!(padded.data.len(), 12 * 2 + 8, "last row needs no padding");
        // A stride that is not a whole number of texels is repacked tightly.
        let odd = plane_upload(&data, 9, (4, 3), NV12_CHROMA, "odd").unwrap();
        assert_eq!(odd.row_length, 0);
        assert!(matches!(odd.data, Cow::Owned(_)));
        assert_eq!(
            &odd.data[..],
            &[
                0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 18, 19, 20, 21, 22, 23, 24,
                25
            ]
        );
        // Bad input.
        assert!(plane_upload(&data, 4, (4, 2), NV12_CHROMA, "short stride").is_err());
        assert!(plane_upload(&data, 32, (4, 3), NV12_CHROMA, "short data").is_err());
        assert!(plane_upload(&data, 8, (0, 2), NV12_LUMA, "empty").is_err());
        assert!(plane_upload(&data, 8, (4, 0), NV12_LUMA, "empty").is_err());
    }

    #[test]
    fn p010_byte_split_uploads_the_raw_samples() {
        let codes = [64u16, 512, 940, 1019];
        let mut row: Vec<u8> = codes.iter().flat_map(|c| (c << 6).to_le_bytes()).collect();
        row.extend([0xEE; 6]); // stride padding (whole RG8 texels)
        let mut data = row.clone();
        data.extend(&row);
        // No CPU pass: the plane is uploaded in place, row length in texels.
        let luma = plane_upload(&data, row.len() as u32, (4, 2), P010_RG8_LUMA, "luma").unwrap();
        assert_eq!(luma.internal, GL_RG8);
        assert!(matches!(luma.data, Cow::Borrowed(_)));
        assert_eq!(luma.row_length, 7, "14-byte stride / 2 bytes per texel");
        let chroma =
            plane_upload(&data, row.len() as u32, (2, 2), P010_RG8_CHROMA, "chroma").unwrap();
        assert_eq!(chroma.internal, GL_RGBA8);
        assert!(
            matches!(chroma.data, Cow::Owned(_)),
            "14 bytes is not whole RGBA texels"
        );
        // What the shader joins back (u16_of_bytes on unorm bytes): high
        // byte * 256 + low byte, over 65535.
        let join = |lo: u8, hi: u8| {
            let (lo, hi) = (f64::from(lo) / 255.0, f64::from(hi) / 255.0);
            (lo * 255.0 + hi * 65280.0) / 65535.0
        };
        for (i, &code) in codes.iter().enumerate() {
            let v = join(luma.data[2 * i], luma.data[2 * i + 1]) * 65535.0 / 64.0;
            assert!((v - f64::from(code)).abs() < 1e-9, "{code} -> {v}");
        }
        assert!(plane_upload(&data, 4, (4, 2), P010_RG8_LUMA, "short stride").is_err());
        assert!(plane_upload(&data[..20], 14, (4, 2), P010_RG8_LUMA, "short").is_err());
    }

    /// An NV12 CPU frame of `size` with the given (y, uv) byte strides;
    /// stride padding is zero, which shows bright green if it is sampled.
    fn cpu_nv12(
        size: (u32, u32),
        (y_stride, uv_stride): (u32, u32),
        pick: impl Fn(u32, u32) -> [u16; 3],
    ) -> VideoFrame {
        let (w, h) = size;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut y_plane = vec![0u8; (y_stride * h) as usize];
        let mut uv_plane = vec![0u8; (uv_stride * ch) as usize];
        for y in 0..h {
            for x in 0..w {
                y_plane[(y * y_stride + x) as usize] = pick(x, y)[0] as u8;
            }
        }
        for cy in 0..ch {
            for cx in 0..cw {
                let [_, cb, cr] = pick(cx * 2, cy * 2);
                let i = (cy * uv_stride + cx * 2) as usize;
                uv_plane[i] = cb as u8;
                uv_plane[i + 1] = cr as u8;
            }
        }
        VideoFrame {
            width: w,
            height: h,
            pts_secs: 0.0,
            format: PixelFormat::Nv12,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            y_plane,
            y_stride,
            uv_plane,
            uv_stride,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        }
    }

    /// A P010 CPU frame (10-bit codes from `pick`), BT.2020 PQ.
    fn cpu_p010(
        size: (u32, u32),
        (y_stride, uv_stride): (u32, u32),
        pick: impl Fn(u32, u32) -> [u16; 3],
    ) -> VideoFrame {
        let (w, h) = size;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut y_plane = vec![0u8; (y_stride * h) as usize];
        let mut uv_plane = vec![0u8; (uv_stride * ch) as usize];
        let put = |plane: &mut [u8], at: u32, code: u16| {
            plane[at as usize..at as usize + 2].copy_from_slice(&(code << 6).to_le_bytes());
        };
        for y in 0..h {
            for x in 0..w {
                put(&mut y_plane, y * y_stride + x * 2, pick(x, y)[0]);
            }
        }
        for cy in 0..ch {
            for cx in 0..cw {
                let [_, cb, cr] = pick(cx * 2, cy * 2);
                put(&mut uv_plane, cy * uv_stride + cx * 4, cb);
                put(&mut uv_plane, cy * uv_stride + cx * 4 + 2, cr);
            }
        }
        VideoFrame {
            width: w,
            height: h,
            pts_secs: 0.0,
            format: PixelFormat::P010,
            color_space: ColorSpace::Bt2020,
            transfer: TransferFunction::Pq,
            y_plane,
            y_stride,
            uv_plane,
            uv_stride,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        }
    }

    #[track_caller]
    fn assert_quadrants(pixels: &[u8], (w, h): (u32, u32), what: &str) {
        assert_px(
            pixels,
            w,
            w / 4,
            h / 4,
            [255, 0, 0],
            4,
            &format!("{what}: red"),
        );
        assert_px(
            pixels,
            w,
            w * 3 / 4,
            h / 4,
            [0, 0, 255],
            4,
            &format!("{what}: blue"),
        );
        assert_px(
            pixels,
            w,
            w / 4,
            h * 3 / 4,
            [255, 255, 255],
            4,
            &format!("{what}: white"),
        );
        assert_px(
            pixels,
            w,
            w * 3 / 4,
            h * 3 / 4,
            [0, 0, 0],
            4,
            &format!("{what}: black"),
        );
        // Edges: no stride padding (green) sampled into the picture.
        for (x, y) in [(w - 1, h / 4), (w - 1, h - 1), (0, h - 1)] {
            let p = px(pixels, w, x, y);
            assert!(
                p[1] <= p[0].max(p[2]).saturating_add(4),
                "{what}: green at ({x}, {y}): {p:?}"
            );
        }
    }

    #[test]
    fn cpu_nv12_renders_any_stride() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (320, 180);
        let out = (160, 90);
        // Tight rows, whole-texel padding (row length), odd padding (repack).
        for strides in [(320, 320), (384, 336), (323, 325)] {
            let frame = cpu_nv12(display, strides, quadrants(display));
            let pixels = renderer
                .render_cpu_to_fbo(&frame, out.0, out.1, FitMode::Stretch)
                .expect("NV12 CPU render");
            assert_quadrants(&pixels, out, &format!("strides {strides:?}"));
        }
        let texture = renderer.cpu_y.id;
        assert_ne!(texture, 0);

        // A new size reallocates the same textures; Fit letterboxes 4:3 in 16:9.
        let small = (64, 48);
        let frame = cpu_nv12(small, (64, 64), quadrants(small));
        let pixels = renderer
            .render_cpu_to_fbo(&frame, out.0, out.1, FitMode::Fit)
            .expect("smaller NV12 CPU render");
        assert_eq!(renderer.cpu_y.id, texture, "textures are reused");
        assert_eq!((renderer.cpu_y.width, renderer.cpu_y.height), small);
        assert_px(&pixels, out.0, 4, out.1 / 2, [0, 0, 0], 0, "left bar");
        assert_px(
            &pixels,
            out.0,
            out.0 - 4,
            out.1 / 2,
            [0, 0, 0],
            0,
            "right bar",
        );
        assert_px(
            &pixels,
            out.0,
            out.0 / 2 - 20,
            out.1 / 4,
            [255, 0, 0],
            4,
            "fit red",
        );
        assert_px(
            &pixels,
            out.0,
            out.0 / 2 + 20,
            out.1 * 3 / 4,
            [0, 0, 0],
            4,
            "fit black",
        );
        assert_px(
            &pixels,
            out.0,
            out.0 / 2 - 20,
            out.1 * 3 / 4,
            [255, 255, 255],
            4,
            "fit white",
        );
    }

    #[test]
    fn cpu_nv12_test_pattern_matches_the_wgpu_bars() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (320, 180);
        let frame = super::super::generate_test_nv12_frame(w, h, 0);
        let pixels = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("test pattern render");
        let bar_centre = |i: u32| (2 * i + 1) * w / 14;
        // 75% bars: white, yellow, cyan, green, magenta, red, blue.
        let bars: [[u8; 3]; 7] = [
            [191, 191, 191],
            [191, 191, 0],
            [0, 191, 191],
            [0, 191, 0],
            [191, 0, 191],
            [191, 0, 0],
            [0, 0, 191],
        ];
        for (i, want) in bars.into_iter().enumerate() {
            assert_px(
                &pixels,
                w,
                bar_centre(i as u32),
                h / 4,
                want,
                4,
                &format!("bar {i}"),
            );
        }
    }

    #[test]
    fn draw_info_reports_the_path_and_hdr_mapping() {
        assert_eq!(DrawInfo::default().path, DrawPath::None);
        assert_eq!(DrawInfo::default().gpu_ms, None);
        let Some(mut renderer) = headless() else {
            return;
        };
        assert_eq!(renderer.draw_info().path, DrawPath::None);
        let sdr = grey((64, 32), 128);
        let mut gpu_seen = false;
        for _ in 0..6 {
            renderer
                .render_cpu_to_fbo(&sdr, 32, 16, FitMode::Stretch)
                .expect("NV12 render");
            gpu_seen |= renderer.draw_info().gpu_ms.is_some();
        }
        let info = renderer.draw_info();
        eprintln!("draw info: {info:?}");
        assert_eq!(info.path, DrawPath::CpuUpload);
        assert!(info.upload_ms >= 0.0 && info.upload_ms.is_finite());
        assert_eq!(info.import_ms, 0.0);
        assert!(!info.ten_bit_upload);
        assert!(!info.passthrough);
        assert_eq!(info.tone_map, renderer.settings().hdr_tone_map);
        assert_eq!(info.target_nits, renderer.settings().hdr_target_nits);
        if renderer.gpu_timer.is_none() {
            assert!(!gpu_seen, "no timer queries, no GPU time");
        }
        if let Some(ms) = info.gpu_ms {
            assert!(ms.is_finite() && ms >= 0.0, "{ms}");
        }

        let mut hdr = cpu_p010((64, 32), (128, 128), |_, _| [723, 512, 512]);
        hdr.transfer = TransferFunction::Pq;
        renderer.set_settings(VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            ..VideoRenderSettings::default()
        });
        renderer
            .render_cpu_to_fbo(&hdr, 32, 16, FitMode::Stretch)
            .expect("P010 render");
        let info = renderer.draw_info();
        assert_eq!(info.path, DrawPath::CpuUpload);
        assert!(info.passthrough);
        assert!(info.ten_bit_upload, "P010 keeps 10 bits on either path");
        assert!(info.source_peak_nits >= info.target_nits, "{info:?}");
    }

    #[test]
    fn cpu_p010_renders_sdr_and_hdr_at_16_and_8_bits() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (320, 180);
        // PQ 1000 nits: Y = 64 + 876 * PQ(0.1) = 723. Odd chroma stride.
        let left = [723, 512, 512];
        let right = [64, 512, 512];
        let mut frame = cpu_p010(display, (704, 650), |x, _| {
            if x < display.0 / 2 {
                left
            } else {
                right
            }
        });
        let (w, h) = (160, 90);
        let mut results = Vec::new();
        let paths = if renderer.cpu_p010_is_16bit() {
            vec![true, false]
        } else {
            vec![false]
        };
        for norm16 in paths {
            renderer.cpu_p010_norm16 = norm16;
            frame.transfer = TransferFunction::Pq;
            let hdr = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("P010 CPU HDR render");
            assert_eq!(renderer.cpu_p010_is_16bit(), norm16, "no fallback needed");
            let bright = px(&hdr, w, w / 4, h / 2);
            eprintln!(
                "CPU P010 ({}) PQ 1000-nit grey -> {bright:?}",
                if norm16 { "R16" } else { "RG8 bytes" }
            );
            assert!(bright[0] > 200, "bright: {bright:?}");
            assert!(
                bright[0].abs_diff(bright[1]) <= 3 && bright[1].abs_diff(bright[2]) <= 3,
                "neutral: {bright:?}"
            );
            assert_px(&hdr, w, w * 3 / 4, h / 2, [0, 0, 0], 2, "PQ black");
            assert_px(
                &hdr,
                w,
                w - 1,
                h - 1,
                [0, 0, 0],
                2,
                "no padding at the edge",
            );

            frame.transfer = TransferFunction::Sdr;
            let sdr = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("P010 CPU SDR render");
            let expect = ((723.0 - 64.0) / 876.0 * 255.0_f64).round() as u8;
            assert_px(&sdr, w, w / 4, h / 2, [expect; 3], 3, "SDR P010 grey");
            assert!(px(&sdr, w, w / 4, h / 2)[0] < bright[0]);
            results.push((bright, px(&sdr, w, w / 4, h / 2)));
        }
        if let [(hdr16, sdr16), (hdr8, sdr8)] = results[..] {
            for c in 0..3 {
                assert!(hdr16[c].abs_diff(hdr8[c]) <= 3, "{hdr16:?} vs {hdr8:?}");
                assert!(sdr16[c].abs_diff(sdr8[c]) <= 3, "{sdr16:?} vs {sdr8:?}");
            }
        }
    }

    #[test]
    fn cpu_p010_hdr10_pattern_tone_maps_in_order() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (360, 200);
        let frame = super::super::generate_test_p010_hdr10_frame(w, h, 0);
        let bars = super::super::HDR10_TEST_LUMINANCE_NITS.len() as u32;
        let norm16 = renderer.cpu_p010_is_16bit();
        for path in [norm16, false] {
            renderer.cpu_p010_norm16 = path;
            let pixels = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("HDR10 pattern render");
            let levels: Vec<[u8; 4]> = (0..bars)
                .map(|i| px(&pixels, w, (2 * i + 1) * w / (2 * bars), h * 5 / 8))
                .collect();
            eprintln!(
                "HDR10 neutral bars ({}): {levels:?}",
                if path { "R16" } else { "RG8 bytes" }
            );
            assert!(levels[0][0] <= 2, "0 nits is black: {:?}", levels[0]);
            for pair in levels.windows(2) {
                assert!(
                    pair[1][0] >= pair[0][0],
                    "brighter bars stay brighter: {levels:?}"
                );
            }
            assert!(
                levels[4][0] > levels[1][0] + 40,
                "1000 nits >> 100 nits: {levels:?}"
            );
            for p in &levels {
                assert!(
                    p[0].abs_diff(p[1]) <= 3 && p[1].abs_diff(p[2]) <= 3,
                    "neutral: {p:?}"
                );
            }
        }
    }

    /// Mean of channel 0 over the pixels whose column `x` satisfies `pick`.
    fn columns_mean(pixels: &[u8], (w, h): (u32, u32), pick: impl Fn(u32) -> bool) -> f64 {
        let (mut sum, mut n) = (0.0, 0.0);
        for y in 0..h {
            for x in (0..w).filter(|&x| pick(x)) {
                sum += f64::from(px(pixels, w, x, y)[0]);
                n += 1.0;
            }
        }
        sum / n
    }

    /// Without `GL_EXT_texture_norm16` P010 still draws at 10 bits: codes
    /// that share their top 8 bits (500..=503) come out at distinct levels
    /// (on average over the dither), and the byte-split picture matches the
    /// 16-bit one, bicubic scaling included.
    #[test]
    fn cpu_p010_byte_split_keeps_ten_bits() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let has_norm16 = renderer.cpu_p010_is_16bit();
        let size = (256, 64);
        let mut frame = cpu_p010(size, (512, 512), |x, _| [500 + (x % 4) as u16, 512, 512]);
        frame.color_space = ColorSpace::Bt709;
        frame.transfer = TransferFunction::Sdr;
        renderer.cpu_p010_norm16 = false;
        let pixels = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("byte-split P010 render");
        assert!(renderer.draw_info().ten_bit_upload);
        assert!(!renderer.cpu_p010_is_16bit());
        let low = columns_mean(&pixels, size, |x| x % 4 == 0);
        let high = columns_mean(&pixels, size, |x| x % 4 == 3);
        // (503 - 500) / 876 * 255 = 0.87 levels; 8 bits would give 0.
        let expect = 3.0 / 876.0 * 255.0;
        eprintln!("P010 500 -> {low:.3}, 503 -> {high:.3} (want +{expect:.3})");
        assert!(
            (high - low - expect).abs() < 0.25,
            "10-bit steps survive: {low} -> {high}"
        );
        let level = (500.0 - 64.0) / 876.0 * 255.0;
        assert!((low - level).abs() < 0.3, "500 -> {low}, want {level}");

        if !has_norm16 {
            return skip("no 16-bit textures to compare the byte-split P010 with");
        }
        let hdr = super::super::generate_test_p010_hdr10_frame(320, 180, 0);
        for settings in [VideoRenderSettings::default(), hq()] {
            renderer.set_settings(settings);
            // Enlarged, so high-quality scaling runs bicubic; 2x, so every
            // bilinear weight is one the hardware filters R16 with exactly
            // (at odd ratios it rounds them to its subtexel grid, and the
            // shader-filtered byte-split planes are the exact ones: see
            // byte_split_matches_norm16_on_worst_case_pictures).
            let (w, h) = (640, 360);
            let mut out = Vec::new();
            for norm16 in [true, false] {
                renderer.cpu_p010_norm16 = norm16;
                out.push(
                    renderer
                        .render_cpu_to_fbo(&hdr, w, h, FitMode::Stretch)
                        .expect("P010 render"),
                );
                assert_eq!(renderer.cpu_p010_is_16bit(), norm16);
            }
            let diffs: Vec<u8> = out[0]
                .iter()
                .zip(&out[1])
                .map(|(a, b)| a.abs_diff(*b))
                .collect();
            let worst = diffs.iter().copied().max().unwrap();
            let off = diffs.iter().filter(|&&d| d > 1).count();
            eprintln!(
                "R16 vs RG8 bytes (hq {}): worst channel difference {worst}, {off} of {} > 1",
                settings.high_quality_scaling,
                diffs.len()
            );
            // Hardware and shader filtering round a little differently: a
            // stray level near black (steep sRGB slope), never a lost bit.
            assert!(worst <= 2, "byte-split P010 matches R16: {worst}");
            assert!(off * 10_000 <= diffs.len(), "{off} channels off by 2");
        }
    }

    /// Redrawing the same CPU picture (resize, settings change while
    /// paused) reuses its textures; a new picture, changed bytes or a
    /// different P010 path uploads again.
    #[test]
    fn redraws_of_the_same_cpu_frame_skip_the_upload() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (320, 180);
        let mut frame = cpu_nv12(display, (352, 330), quadrants(display));
        let uploads = |r: &EglDmaBufRenderer| r.cpu_uploads;
        let first = renderer
            .render_cpu_to_fbo(&frame, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 1);
        // A resize and a settings change redraw from the same textures.
        let resized = renderer
            .render_cpu_to_fbo(&frame, 200, 120, FitMode::Fit)
            .unwrap();
        assert_quadrants(&resized, (200, 120), "resized redraw");
        renderer.set_settings(VideoRenderSettings {
            brightness: 0.1,
            ..VideoRenderSettings::default()
        });
        renderer
            .render_cpu_to_fbo(&frame, 160, 90, FitMode::Stretch)
            .unwrap();
        renderer.set_settings(VideoRenderSettings::default());
        let again = renderer
            .render_cpu_to_fbo(&frame, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 1, "redraws reuse the textures");
        assert_eq!(first, again);
        // The same buffer rewritten in place (same address and pts), as a
        // frame pool does: uploaded again, and the new picture shows.
        let before = frame.y_plane.as_ptr();
        for b in frame.y_plane.iter_mut() {
            *b = 16;
        }
        for b in frame.uv_plane.iter_mut() {
            *b = 128;
        }
        assert_eq!(before, frame.y_plane.as_ptr());
        let black = renderer
            .render_cpu_to_fbo(&frame, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 2);
        assert_px(&black, 160, 40, 22, [0, 0, 0], 2, "rewritten frame");
        // A new presentation time is a new picture.
        frame.pts_secs = 1.0;
        renderer
            .render_cpu_to_fbo(&frame, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 3);
        // A different P010 path needs other textures.
        let p010 = cpu_p010(display, (704, 704), |_, _| [512, 512, 512]);
        renderer
            .render_cpu_to_fbo(&p010, 160, 90, FitMode::Stretch)
            .unwrap();
        renderer
            .render_cpu_to_fbo(&p010, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 4);
        renderer.cpu_p010_norm16 = !renderer.cpu_p010_norm16;
        renderer
            .render_cpu_to_fbo(&p010, 160, 90, FitMode::Stretch)
            .unwrap();
        assert_eq!(uploads(&renderer), 5);
        // A failed upload forgets the textures' picture.
        let mut short = frame.clone();
        short.y_plane.truncate(100);
        assert!(renderer
            .render_cpu_to_fbo(&short, 160, 90, FitMode::Stretch)
            .is_err());
        assert!(renderer.last_upload.is_none());
    }

    /// Staged (pixel-unpack buffer) and client-memory uploads draw the
    /// same picture, for every plane layout and odd strides.
    #[test]
    fn buffer_staged_uploads_match_client_memory() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (322, 182);
        let frames = [
            cpu_nv12(display, (325, 331), quadrants(display)),
            cpu_p010(display, (650, 650), |x, y| {
                [
                    64 + ((x * 3 + y) % 876) as u16,
                    300 + (x % 400) as u16,
                    700 - (y % 300) as u16,
                ]
            }),
        ];
        for frame in &frames {
            renderer.upload_ring.disabled = false;
            let staged = renderer
                .render_cpu_to_fbo(frame, 200, 120, FitMode::Fit)
                .expect("staged upload");
            assert_ne!(
                renderer.upload_ring.slots[0].buffer, 0,
                "staging buffers in use"
            );
            assert!(!renderer.upload_ring.disabled);
            renderer.upload_ring.disabled = true;
            renderer.last_upload = None;
            let client = renderer
                .render_cpu_to_fbo(frame, 200, 120, FitMode::Fit)
                .expect("client-memory upload");
            assert_eq!(staged, client, "{:?}", frame.format);
        }
        renderer.upload_ring.disabled = false;
        // Steady playback rewrites buffers the GPU has finished with instead
        // of orphaning one per frame (each readback above drained the GPU).
        let before = renderer.upload_ring.orphaned;
        for i in 0..6u32 {
            let frame = cpu_nv12(display, (325, 331), move |x, y| {
                [16 + ((x + y + i) % 200) as u16, 128, 128]
            });
            renderer
                .render_cpu_to_fbo(&frame, 200, 120, FitMode::Fit)
                .expect("staged upload");
        }
        assert!(
            renderer.upload_ring.reused >= 5,
            "{:?}",
            renderer.upload_ring
        );
        assert!(
            renderer.upload_ring.orphaned - before <= 1,
            "{:?}",
            renderer.upload_ring
        );
    }

    /// An exclusive context skips saving and restoring the caller's state
    /// and draws exactly the same pictures.
    #[test]
    fn exclusive_and_shared_contexts_draw_the_same() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (320, 180);
        let frame = cpu_nv12(display, (352, 330), quadrants(display));
        let p010 = super::super::generate_test_p010_hdr10_frame(320, 180, 0);
        let mut out = Vec::new();
        for exclusive in [true, false, true] {
            renderer.set_exclusive_context(exclusive);
            assert_eq!(renderer.exclusive_context(), exclusive);
            out.push((
                renderer
                    .render_cpu_to_fbo(&frame, 200, 90, FitMode::Fit)
                    .unwrap(),
                renderer
                    .render_cpu_to_fbo(&p010, 160, 90, FitMode::Stretch)
                    .unwrap(),
            ));
        }
        assert_eq!(out[0], out[1]);
        assert_eq!(out[1], out[2]);
        assert_quadrants(&out[0].0[..], (200, 90), "exclusive letterboxed draw");
    }

    /// Drawn at a quarter of its size, a picture keeps the light of its fine
    /// lines wherever they fall, on a surface with coded padding too.
    #[test]
    fn small_pictures_read_every_line() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (64, 32);
        for at in 0..4 {
            let lines = cpu_nv12((w * 4, h * 4), (w * 4, w * 4), |x, _| {
                [if x % 4 == at { 235 } else { 16 }, 128, 128]
            });
            let pixels = renderer
                .render_cpu_to_fbo(&lines, w, h, FitMode::Stretch)
                .unwrap();
            for x in 1..w - 1 {
                assert_px(&pixels, w, x, 16, [64, 64, 64], 3, "one line in four");
            }
        }
        // One luma texel of the coded surface, whatever part of it is shown.
        let geo = dmabuf_geometry_view(
            (3840, 2176),
            (3840, 1600),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &renderer.settings(),
        );
        assert_eq!(geo.texel, [1.0 / 3840.0, 1.0 / 2176.0]);
    }

    /// Letterboxed pictures are scissored to their rectangle (the bars are
    /// only cleared): bars stay black, the picture's edge rows and columns
    /// are complete in both orientations, and the caller's scissor state
    /// survives.
    #[test]
    fn letterbox_scissor_keeps_bars_black_and_the_picture_whole() {
        let Some(mut renderer) = headless() else {
            return;
        };
        // A uniform white 2.39:1 picture.
        let display = (478, 200);
        let frame = cpu_nv12(display, (480, 480), |_, _| [235, 128, 128]);
        let (w, h) = (320, 180);
        let geo = dmabuf_geometry_view(
            display,
            display,
            (1, 1),
            0,
            (w, h),
            FitMode::Fit,
            &renderer.settings(),
        );
        let [x, top, sw, sh] = picture_scissor(geo.transform, w, h).expect("letterboxed");
        assert_eq!((x, sw), (0, w));
        assert!(top > 0 && sh < h, "{top} {sh}");
        // Offscreen (row 0 = picture top).
        let offscreen = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
            .unwrap();
        // The bound framebuffer, GL orientation, shared context with a
        // scissor set by the caller.
        renderer.set_exclusive_context(false);
        let gl = renderer.gl;
        {
            let _current = renderer.bind_owned().unwrap();
            renderer.ensure_target(w, h).unwrap();
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, renderer.target.fbo);
                (gl.scissor)(1, 2, 3, 4);
                (gl.enable)(GL_SCISSOR_TEST);
            }
        }
        renderer
            .render_cpu_to_current_fb(&frame, w, h, FitMode::Fit)
            .unwrap();
        let _current = renderer.bind_owned().unwrap();
        assert_ne!(unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) }, 0);
        let mut scissor = [0; 4];
        unsafe { (gl.get_integerv)(GL_SCISSOR_BOX, scissor.as_mut_ptr()) };
        assert_eq!(scissor, [1, 2, 3, 4]);
        unsafe { (gl.disable)(GL_SCISSOR_TEST) };
        let window = renderer.read_target(w, h).unwrap();
        for (pixels, what) in [(&offscreen, "offscreen"), (&window, "window")] {
            // Picture rows: the bars above and below are exactly black,
            // every picture row is white from edge to edge.
            let white_rows: Vec<u32> = (0..h)
                .filter(|&y| px(pixels, w, w / 2, y)[0] > 128)
                .collect();
            let (first, last) = (white_rows[0], *white_rows.last().unwrap());
            assert_eq!(white_rows.len() as u32, last - first + 1, "{what}");
            assert!(first > 0 && last < h - 1, "{what}: bars exist");
            let picture_h = f64::from(w) * 200.0 / 478.0;
            assert!(
                (f64::from(last - first + 1) - picture_h).abs() <= 2.0,
                "{what}: {first}..={last}"
            );
            for y in [first + 1, last - 1] {
                for x in [0, w - 1] {
                    assert_px(pixels, w, x, y, [255, 255, 255], 2, what);
                }
            }
            for y in (0..first.saturating_sub(1)).chain(last + 2..h) {
                assert_px(pixels, w, w / 2, y, [0, 0, 0], 0, what);
            }
        }
        // Both orientations draw the same rows.
        let flipped: Vec<u8> = window
            .chunks(w as usize * 4)
            .rev()
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            flipped, offscreen,
            "window rows are the offscreen rows flipped"
        );
    }

    #[test]
    fn cpu_rgba_is_shown_as_is() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let colours = [
            [200u8, 30, 60, 255],
            [10, 220, 90, 255],
            [40, 50, 240, 255],
            [128, 128, 128, 255],
        ];
        // 2x2 picture, rows padded to 12 bytes (3 texels: row length path).
        let mut y_plane = vec![0u8; 24];
        for (i, c) in colours.iter().enumerate() {
            let at = (i / 2) * 12 + (i % 2) * 4;
            y_plane[at..at + 4].copy_from_slice(c);
        }
        let frame = VideoFrame {
            width: 2,
            height: 2,
            pts_secs: 0.0,
            format: PixelFormat::Rgba8,
            // Ignored for RGBA, like the wgpu presenter.
            color_space: ColorSpace::Bt2020,
            transfer: TransferFunction::Pq,
            y_plane,
            y_stride: 12,
            uv_plane: Vec::new(),
            uv_stride: 0,
            color_range: crate::ColorRange::Full,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        };
        let (w, h) = (64, 64);
        let pixels = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("RGBA CPU render");
        for (i, c) in colours.iter().enumerate() {
            let (x, y) = ((i as u32 % 2) * 48 + 8, (i as u32 / 2) * 48 + 8);
            assert_px(
                &pixels,
                w,
                x,
                y,
                [c[0], c[1], c[2]],
                1,
                &format!("texel {i}"),
            );
        }
    }

    #[test]
    fn cpu_frames_are_rejected_cleanly() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (64, 36);
        let good = cpu_nv12(display, (64, 64), quadrants(display));
        let mut short = good.clone();
        short.y_plane.truncate(100);
        let mut narrow = good.clone();
        narrow.uv_stride = 32;
        let mut empty = good.clone();
        empty.width = 0;
        for (frame, what) in [
            (&short, "short plane"),
            (&narrow, "narrow stride"),
            (&empty, "empty"),
        ] {
            assert!(
                renderer
                    .render_cpu_to_fbo(frame, 32, 18, FitMode::Fit)
                    .is_err(),
                "{what} accepted"
            );
        }
        assert!(renderer
            .render_cpu_to_fbo(&good, 0, 18, FitMode::Fit)
            .is_err());
        assert!(renderer
            .render_cpu_to_current_fb(&good, 32, 0, FitMode::Fit)
            .is_err());
        // Still usable afterwards.
        let pixels = renderer
            .render_cpu_to_fbo(&good, 64, 36, FitMode::Stretch)
            .expect("render after rejects");
        assert_quadrants(&pixels, (64, 36), "after rejects");
    }

    /// The subsurface path: an engine CPU frame drawn into whatever
    /// framebuffer is bound, GL orientation, with the caller's GL state put
    /// back; then `clear_current_fb` blanks part of it.
    #[test]
    fn engine_cpu_frames_draw_into_the_bound_framebuffer() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (320, 180);
        let frame = EngineFrame::Cpu(cpu_nv12(display, (352, 330), quadrants(display)));
        let (w, h) = (160, 90);
        let gl = renderer.gl;
        // The subsurface case: a toolkit shares the context.
        assert!(renderer.exclusive_context(), "own headless context");
        renderer.set_exclusive_context(false);
        {
            let _current = renderer.bind_owned().unwrap();
            renderer.ensure_target(w, h).unwrap();
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, renderer.target.fbo);
                (gl.pixel_storei)(GL_UNPACK_ALIGNMENT, 8);
                (gl.pixel_storei)(GL_UNPACK_ROW_LENGTH, 7);
                (gl.clear_color)(0.25, 0.5, 0.75, 1.0);
                (gl.scissor)(1, 2, 3, 4);
                (gl.disable)(GL_SCISSOR_TEST);
                (gl.viewport)(5, 6, 7, 8);
            }
        }
        for _ in 0..4 {
            renderer
                .render_engine_frame_to_current_fb(&frame, w, h, FitMode::Stretch)
                .expect("engine CPU frame into bound framebuffer");
        }
        let _current = renderer.bind_owned().unwrap();
        // The caller's state survived the upload and draw.
        assert_eq!(gl.integer(GL_UNPACK_ALIGNMENT), 8);
        assert_eq!(gl.integer(GL_UNPACK_ROW_LENGTH), 7);
        assert_eq!(
            gl.integer(GL_DRAW_FRAMEBUFFER_BINDING),
            renderer.target.fbo as GLint
        );
        let mut clear = [0.0f32; 4];
        unsafe { (gl.get_floatv)(GL_COLOR_CLEAR_VALUE, clear.as_mut_ptr()) };
        assert_eq!(clear, [0.25, 0.5, 0.75, 1.0]);
        let mut viewport = [0; 4];
        unsafe { (gl.get_integerv)(GL_VIEWPORT, viewport.as_mut_ptr()) };
        assert_eq!(viewport, [5, 6, 7, 8]);

        // glReadPixels row 0 = window bottom = picture bottom.
        let pixels = renderer.read_target(w, h).unwrap();
        assert_px(
            &pixels,
            w,
            w / 4,
            h / 4,
            [255, 255, 255],
            4,
            "bottom-left white",
        );
        assert_px(&pixels, w, w / 4, h * 3 / 4, [255, 0, 0], 4, "top-left red");

        // Clear the bottom half only: the top keeps the picture.
        renderer.clear_current_fb(w, h / 2);
        let _current = renderer.bind_owned().unwrap();
        let pixels = renderer.read_target(w, h).unwrap();
        assert_px(&pixels, w, w / 4, h / 4, [0, 0, 0], 0, "cleared");
        assert_px(
            &pixels,
            w,
            w / 4,
            h * 3 / 4,
            [255, 0, 0],
            4,
            "kept above the clear",
        );
        assert_eq!(unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) }, 0);
        let mut scissor = [0; 4];
        unsafe { (gl.get_integerv)(GL_SCISSOR_BOX, scissor.as_mut_ptr()) };
        assert_eq!(scissor, [1, 2, 3, 4]);
        unsafe { (gl.get_floatv)(GL_COLOR_CLEAR_VALUE, clear.as_mut_ptr()) };
        assert_eq!(clear, [0.25, 0.5, 0.75, 1.0]);
        renderer.clear_current_fb(0, 10); // no-op
        assert!(renderer
            .render_engine_frame_to_current_fb(&frame, 0, h, FitMode::Fit)
            .is_err());
    }

    /// The driver-converted (`samplerExternalOES`) program runs the
    /// sharpening, debanding and picture controls too.
    #[test]
    fn external_oes_applies_settings() {
        let Some(mut renderer) = headless() else {
            return;
        };
        if renderer.external_program.is_none() {
            return skip("no GL_OES_EGL_image_external_essl3");
        }
        let display = (640, 360);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API NV12 export: {e}")),
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, quadrants(display)))
            .unwrap_or(false);
        if !painted {
            return skip("dma-buf is not CPU-mappable");
        }
        let frame = zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        renderer.nv12_path = Some(DmaBufImportPath::ExternalOes);
        renderer.set_settings(VideoRenderSettings {
            saturation: 0.0,
            sharpness: 0.8,
            deband: 0.7,
            ..VideoRenderSettings::default()
        });
        let (w, h) = (320, 180);
        let pixels = match renderer.render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch) {
            Ok(p) => p,
            Err(e) => return skip(&format!("external import failed: {e}")),
        };
        assert_eq!(
            renderer.import_path(PixelFormat::Nv12),
            Some(DmaBufImportPath::ExternalOes)
        );
        // Red -> its Rec.709 luma (0.2126 * 255 = 54), white and black kept.
        assert_px(&pixels, w, w / 4, h / 4, [54; 3], 6, "grey red");
        assert_px(&pixels, w, w / 4, h * 3 / 4, [255; 3], 3, "white");
        assert_px(&pixels, w, w * 3 / 4, h * 3 / 4, [0; 3], 3, "black");
    }

    // -- picture settings ---------------------------------------------------

    #[test]
    fn settings_clamp_out_of_range_and_nan() {
        let wild = VideoRenderSettings {
            brightness: 3.0,
            contrast: f32::NAN,
            saturation: -1.0,
            gamma: f32::INFINITY,
            sharpness: 7.0,
            deband: -0.5,
            hdr_target_nits: 5.0,
            hdr_tone_map: HdrToneMapMode::Hable,
            output_gamut: OutputGamut::DisplayP3,
            dynamic_peak: false,
            contrast_recovery: f32::NAN,
            perceptual_gamut: false,
            high_quality_scaling: true,
            zoom: 9.0,
            pan_x: f32::NAN,
            pan_y: -3.0,
            aspect_override: Some(100.0),
        }
        .clamped();
        assert!(wild.high_quality_scaling);
        assert_eq!(wild.zoom, 4.0);
        assert_eq!(wild.pan_x, 0.0, "NaN pan falls back to centred");
        assert_eq!(wild.pan_y, -1.0);
        assert_eq!(wild.aspect_override, Some(4.0));
        assert_eq!(wild.brightness, 0.5);
        assert_eq!(wild.contrast, 1.0, "NaN falls back to neutral");
        assert_eq!(wild.saturation, 0.0);
        assert_eq!(wild.gamma, 1.0, "infinity falls back to neutral");
        assert_eq!(wild.sharpness, 1.0);
        assert_eq!(wild.deband, 0.0);
        assert_eq!(wild.hdr_target_nits, 80.0);
        assert_eq!(wild.hdr_tone_map, HdrToneMapMode::Hable);
        assert_eq!(wild.output_gamut, OutputGamut::DisplayP3);
        assert!(!wild.dynamic_peak && !wild.perceptual_gamut);
        assert_eq!(wild.contrast_recovery, 0.3, "NaN falls back to the default");
        let over = VideoRenderSettings {
            contrast_recovery: 4.0,
            ..VideoRenderSettings::default()
        };
        assert_eq!(over.clamped().contrast_recovery, 1.0);
        let under = VideoRenderSettings {
            contrast_recovery: -1.0,
            ..VideoRenderSettings::default()
        };
        assert_eq!(under.clamped().contrast_recovery, 0.0);
        let d = VideoRenderSettings::default();
        assert_eq!(d.output_gamut, OutputGamut::Bt709);
        assert!(d.dynamic_peak && d.perceptual_gamut);
        assert_eq!(d.contrast_recovery, 0.3);
        assert_eq!(d.hdr_tone_map, HdrToneMapMode::Bt2390);
        assert_eq!(d.clamped(), d);
        assert!(d.picture_controls_neutral());
        assert_eq!(d.hdr_target_nits, super::super::SDR_REFERENCE_WHITE_NITS);
    }

    /// Mean of channel 0 over rows `rows` at column `x`.
    fn column_mean(pixels: &[u8], width: u32, x: u32, rows: std::ops::Range<u32>) -> f64 {
        let n = rows.len() as f64;
        rows.map(|y| f64::from(px(pixels, width, x, y)[0]))
            .sum::<f64>()
            / n
    }

    /// A flat NV12 grey with limited-range luma `y`.
    fn grey(size: (u32, u32), y: u16) -> VideoFrame {
        cpu_nv12(size, (size.0, size.0), move |_, _| [y, 128, 128])
    }

    #[test]
    fn default_settings_render_bit_exactly() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (160, 90);
        let frame = cpu_nv12(display, (display.0, display.0), quadrants(display));
        let (w, h) = (240, 136);
        let before = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
            .expect("render");
        renderer.set_settings(VideoRenderSettings {
            brightness: 0.1,
            sharpness: 0.5,
            deband: 0.5,
            hdr_tone_map: HdrToneMapMode::Reinhard,
            ..VideoRenderSettings::default()
        });
        let changed = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
            .expect("render");
        assert_ne!(before, changed, "settings take effect");
        renderer.set_settings(VideoRenderSettings::default());
        let after = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
            .expect("render");
        assert_eq!(before, after, "default settings are bit-exact");
    }

    #[test]
    fn every_shader_variant_compiles_and_links() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let _current = renderer.bind_owned().expect("current");
        let externals: &[bool] = if renderer.external_program.is_some() {
            &[false, true]
        } else {
            &[false]
        };
        for &external in externals {
            for bits in 0..=ShaderFeatures::ALL.0 {
                let key = ShaderKey::display(external, ShaderFeatures(bits));
                let built = renderer.variant(key).expect("no pending GL error");
                assert!(built.is_some(), "{key:?} did not build");
            }
            let analysis = renderer.variant(ShaderKey::analysis(external));
            assert!(matches!(analysis, Ok(Some(_))), "analysis {external}");
            // Specialised on every format, colour space, transfer, HDR
            // mode, gamut and range value (each at least once).
            for (i, features) in [ShaderFeatures::NONE, ShaderFeatures::ALL]
                .into_iter()
                .enumerate()
            {
                for format in 0..4 {
                    for color_space in 0..4 {
                        let spec = SpecConsts {
                            format,
                            color_space,
                            transfer: (format + color_space) % 3,
                            hdr_mode: (format + color_space + i as GLint) % 5,
                            output_gamut: color_space % 2,
                            range: (format + i as GLint) % 2,
                        };
                        let key = ShaderKey::display(external, features).specialised(spec);
                        let built = renderer.variant(key).expect("no pending GL error");
                        assert!(built.is_some(), "{key:?} did not build");
                    }
                }
            }
        }
        assert!(renderer.gl.check("variant builds").is_ok());
    }

    /// The raw Y'CbCr (`GL_EXT_YUV_target`) programs of Android's hardware
    /// buffers, built on a GL that has the extension: every variant,
    /// analysis and specialisation compiles and links.
    #[test]
    fn raw_yuv_variants_compile_where_the_gl_has_yuv_target() {
        let Some(mut renderer) = headless() else {
            return;
        };
        if !renderer.flavor.yuv_target {
            return skip("no GL_EXT_YUV_target");
        }
        let _current = renderer.bind_owned().expect("current");
        let gl = renderer.gl;
        let base = build_program(
            gl,
            true,
            ShaderKey::display(Sampler::Yuv, ShaderFeatures::NONE),
        )
        .expect("raw Y'CbCr program");
        assert!(base.yuv_size >= 0, "u_yuv_size is live");
        renderer.yuv_program = Some(base);
        for bits in 0..=ShaderFeatures::ALL.0 {
            let key = ShaderKey::display(Sampler::Yuv, ShaderFeatures(bits));
            let built = renderer.variant(key).expect("no pending GL error");
            assert!(built.is_some(), "{key:?} did not build");
        }
        let analysis = renderer.variant(ShaderKey::analysis(Sampler::Yuv));
        assert!(matches!(analysis, Ok(Some(_))), "raw Y'CbCr analysis");
        for (format, color_space, transfer) in [(0, 0, 0), (2, 2, 1), (2, 2, 2), (2, 3, 1)] {
            let spec = SpecConsts {
                format,
                color_space,
                transfer,
                hdr_mode: 0,
                output_gamut: 0,
                range: 0,
            };
            let key = ShaderKey::display(Sampler::Yuv, ShaderFeatures::ALL).specialised(spec);
            let built = renderer.variant(key).expect("no pending GL error");
            assert!(built.is_some(), "{key:?} did not build");
        }
        assert!(renderer.gl.check("raw Y'CbCr builds").is_ok());
    }

    #[test]
    fn plain_sdr_builds_no_extra_shader() {
        let Some(mut renderer) = headless() else {
            return;
        };
        // The uniform-driven variants only (specialised programs have their
        // own tests).
        renderer.specialize = false;
        let display = (160, 90);
        let frame = cpu_nv12(display, (display.0, display.0), quadrants(display));
        renderer
            .render_cpu_to_fbo(&frame, 240, 136, FitMode::Fit)
            .expect("render");
        assert!(renderer.variants.is_empty(), "{:?}", renderer.variants);
        assert_eq!(renderer.luma.fbo, 0, "no luminance grid for SDR");
        // The app's defaults on SDR add bicubic scaling only.
        renderer.set_settings(VideoRenderSettings {
            high_quality_scaling: true,
            perceptual_gamut: true,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            ..VideoRenderSettings::default()
        });
        for _ in 0..3 {
            renderer
                .render_cpu_to_fbo(&frame, 240, 136, FitMode::Fit)
                .expect("render");
        }
        let keys: Vec<ShaderKey> = renderer.variants.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, [ShaderKey::display(false, ShaderFeatures::HQ)]);
        // HDR brings the HDR variant and the analysis program, once.
        for _ in 0..2 {
            renderer
                .render_cpu_to_fbo(&split_scene((96, 54), 1000.0), 96, 54, FitMode::Fit)
                .expect("HDR render");
        }
        let keys: Vec<ShaderKey> = renderer.variants.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(keys.contains(&ShaderKey::analysis(false)));
        assert!(keys
            .iter()
            .any(|k| !k.analysis && k.features.has(ShaderFeatures::HDR)));
    }

    /// Frames that reach every stage and mode of the colour pipeline: 8-bit
    /// limited and full range, SDR BT.2020, PQ, HLG, saturated PQ, Dolby
    /// Vision IPT and RGBA.
    fn equivalence_frames() -> [(&'static str, VideoFrame); 8] {
        let display = (160, 90);
        let nv12 = cpu_nv12(display, (display.0, display.0), quadrants(display));
        let mut full_range = nv12.clone();
        full_range.color_range = crate::ColorRange::Full;
        let mut sdr2020 = cpu_p010(display, (display.0 * 2, display.0 * 2), |x, _| {
            [64 + (x * 5).min(876) as u16, 300 + x as u16, 700 - x as u16]
        });
        sdr2020.color_space = ColorSpace::Bt2020;
        sdr2020.transfer = TransferFunction::Sdr;
        let hdr = split_scene(display, 4000.0);
        let mut hlg = hdr.clone();
        hlg.transfer = TransferFunction::Hlg;
        let saturated = cpu_p010(display, (display.0 * 2, display.0 * 2), |x, y| {
            pq_codes([1000.0, 5.0 + f64::from(y), 40.0 + f64::from(x)])
        });
        let dv = dv_ipt_frame(display, |x, _| [0.2 + f64::from(x) / 400.0, 0.05, -0.04]);
        let mut rgba_plane = Vec::new();
        for y in 0..display.1 {
            for x in 0..display.0 {
                rgba_plane.extend_from_slice(&[(x * 3) as u8, (y * 2) as u8, 200, 255]);
            }
        }
        let rgba = VideoFrame {
            format: PixelFormat::Rgba8,
            dovi: None,
            y_plane: rgba_plane,
            y_stride: display.0 * 4,
            uv_plane: Vec::new(),
            uv_stride: 0,
            ..nv12.clone()
        };
        [
            ("NV12", nv12),
            ("NV12 full range", full_range),
            ("SDR BT.2020", sdr2020),
            ("PQ", hdr),
            ("HLG", hlg),
            ("PQ saturated", saturated),
            ("DV IPT", dv),
            ("RGBA", rgba),
        ]
    }

    /// Settings that switch every optional stage and HDR mode on and off.
    fn equivalence_settings() -> [(&'static str, VideoRenderSettings); 7] {
        let base = VideoRenderSettings::default();
        [
            ("defaults", base),
            ("static", static_hdr()),
            ("bicubic", hq()),
            (
                "app",
                VideoRenderSettings {
                    high_quality_scaling: true,
                    perceptual_gamut: true,
                    dynamic_peak: true,
                    contrast_recovery: 0.3,
                    hdr_tone_map: HdrToneMapMode::Spline,
                    ..base
                },
            ),
            (
                "enhance",
                VideoRenderSettings {
                    sharpness: 0.6,
                    deband: 0.4,
                    brightness: 0.05,
                    perceptual_gamut: false,
                    hdr_tone_map: HdrToneMapMode::Hable,
                    ..base
                },
            ),
            (
                "reinhard p3",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Reinhard,
                    output_gamut: OutputGamut::DisplayP3,
                    contrast_recovery: 0.6,
                    ..base
                },
            ),
            ("software", hq().without_heavy_passes()),
        ]
    }

    /// Every variant draws exactly what the full uber-shader draws.
    #[test]
    fn shader_variants_match_the_full_shader() {
        let Some(mut renderer) = headless() else {
            return;
        };
        renderer.specialize = false;
        let frames = equivalence_frames();
        let settings = equivalence_settings();
        // Upscaled, so bicubic scaling takes effect.
        let (w, h) = (300, 170);
        let mut checked = 0;
        let mut worst_seen = 0;
        for (frame_name, frame) in &frames {
            for (settings_name, s) in &settings {
                let mut draw = |full: bool| {
                    renderer.full_shader_only = full;
                    renderer.set_settings(*s);
                    renderer.reset_dynamic_peak();
                    renderer
                        .render_cpu_to_fbo(frame, w, h, FitMode::Fit)
                        .expect("render")
                };
                let variant = draw(false);
                let full = draw(true);
                let worst = variant
                    .iter()
                    .zip(&full)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap_or(0);
                assert!(
                    worst <= 1,
                    "{frame_name} / {settings_name}: variant differs from the full shader by {worst}"
                );
                worst_seen = worst_seen.max(worst);
                checked += 1;
            }
        }
        renderer.full_shader_only = false;
        eprintln!(
            "{checked} draws matched (worst difference {worst_seen}); {} variants built",
            renderer.variants.len()
        );
    }

    /// A program specialised on the stream's modes draws what the
    /// uniform-driven variant draws, for every frame kind and setting: it
    /// may replace the variant mid-stream without a visible change. (The
    /// two are compiled apart, so a dithered value may round to the other
    /// side here and there.)
    #[test]
    fn specialised_programs_draw_exactly_the_variants() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (300, 170);
        let mut checked = 0;
        for (frame_name, frame) in &equivalence_frames() {
            for (settings_name, s) in &equivalence_settings() {
                let mut draw = |special: bool| {
                    renderer.specialize = special;
                    renderer.specialize_sync = special;
                    renderer.set_settings(*s);
                    renderer.reset_dynamic_peak();
                    renderer
                        .render_cpu_to_fbo(frame, w, h, FitMode::Fit)
                        .expect("render")
                };
                let variant = draw(false);
                let special = draw(true);
                let worst = variant
                    .iter()
                    .zip(&special)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max();
                let differing = variant.iter().zip(&special).filter(|(a, b)| a != b).count();
                assert!(
                    worst <= Some(1) && differing * 500 <= variant.len(),
                    "{frame_name} / {settings_name}: the specialised program differs in \
                     {differing} bytes, by {worst:?} at most"
                );
                checked += 1;
            }
        }
        let specialised = renderer.variants.iter().filter(|(k, _)| k.spec.is_some());
        assert!(
            specialised.clone().all(|(_, p)| p.is_some()),
            "a specialised program did not build"
        );
        eprintln!(
            "{checked} specialised draws identical; {} specialised programs kept",
            specialised.count()
        );
        assert!(
            renderer
                .variants
                .iter()
                .filter(|(k, _)| k.spec.is_some())
                .count()
                <= MAX_SPECIALISED
        );
    }

    /// With parallel shader compiles the specialised program builds in
    /// the background while the uniform variant draws, then takes over;
    /// the picture never changes.
    #[test]
    fn specialised_program_takes_over_in_the_background() {
        let Some(mut renderer) = headless() else {
            return;
        };
        if !renderer.flavor.parallel_compile {
            skip("no GL_KHR_parallel_shader_compile");
            return;
        }
        assert!(
            renderer.specialize,
            "specialisation is on with parallel compiles"
        );
        let display = (160, 90);
        let frame = cpu_nv12(display, (display.0, display.0), quadrants(display));
        let first = renderer
            .render_cpu_to_fbo(&frame, 240, 136, FitMode::Fit)
            .expect("render");
        assert!(
            renderer.variants.iter().all(|(k, _)| k.spec.is_none()),
            "the first frame never waits for a specialised build"
        );
        assert_eq!(renderer.pending.len(), 1, "{:?}", renderer.pending);
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        while renderer.variants.iter().all(|(k, _)| k.spec.is_none()) {
            assert!(
                Instant::now() < deadline,
                "the specialised program never took over"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
            let again = renderer
                .render_cpu_to_fbo(&frame, 240, 136, FitMode::Fit)
                .expect("render");
            assert_eq!(first, again);
        }
        assert!(renderer.pending.is_empty());
        let specialised = renderer
            .render_cpu_to_fbo(&frame, 240, 136, FitMode::Fit)
            .expect("render");
        assert_eq!(
            first, specialised,
            "the specialised program draws the same picture"
        );
    }

    /// The dither is one LSB of the target: on a 10-bit framebuffer an
    /// HDR10 passthrough picture keeps its 10-bit precision (±1 code)
    /// instead of carrying the 8-bit dither's ±4 codes, a float target gets
    /// none, a 10-bit target is detected on its own, and the offscreen
    /// RGBA8 output does not change at all.
    #[test]
    fn output_depth_sets_the_dither_of_the_target() {
        const GL_RGB10_A2: GLint = 0x8059;
        const GL_UNSIGNED_INT_2_10_10_10_REV: GLenum = 0x8368;
        let Some(mut renderer) = headless() else {
            return;
        };
        assert_eq!(renderer.output_depth(), 8, "8 bits until told or detected");
        // A smooth PQ ramp over the 10-bit code range.
        let (w, h) = (256u32, 64u32);
        let frame = cpu_p010((w, h), (w * 2, w * 2), |x, y| {
            let code = 64 + (x * 876 / (w - 1) + y % 3).min(876);
            [code as u16, 512, 512]
        });
        renderer.set_settings(VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            ..VideoRenderSettings::default()
        });
        let offscreen = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("offscreen render");
        let gl = renderer.gl;
        let _current = renderer.bind_owned().expect("current");
        let (mut fbo, mut tex) = (0, 0);
        unsafe {
            (gl.gen_textures)(1, &mut tex);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                GL_RGB10_A2,
                w as GLsizei,
                h as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_INT_2_10_10_10_REV,
                std::ptr::null(),
            );
            (gl.gen_framebuffers)(1, &mut fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                tex,
                0,
            );
            assert_eq!(
                (gl.check_framebuffer_status)(GL_FRAMEBUFFER),
                GL_FRAMEBUFFER_COMPLETE
            );
        }
        gl.check("10-bit target").expect("RGB10_A2 framebuffer");
        // 10-bit R'G'B' codes of the picture drawn into the 10-bit target.
        let draw = |r: &mut EglDmaBufRenderer| -> Vec<[i32; 3]> {
            unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
            r.render_cpu_to_current_fb(&frame, w, h, FitMode::Stretch)
                .expect("10-bit draw");
            let mut words = vec![0u32; (w * h) as usize];
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                (gl.pixel_storei)(GL_PACK_ALIGNMENT, 4);
                (gl.read_pixels)(
                    0,
                    0,
                    w as GLsizei,
                    h as GLsizei,
                    GL_RGBA,
                    GL_UNSIGNED_INT_2_10_10_10_REV,
                    words.as_mut_ptr().cast(),
                );
            }
            gl.check("10-bit readback").expect("readback");
            words
                .iter()
                .map(|v| [0, 10, 20].map(|shift| ((v >> shift) & 0x3ff) as i32))
                .collect()
        };
        let detected = draw(&mut renderer);
        assert_eq!(renderer.output_depth(), 10, "the 10-bit target is detected");
        renderer.set_output_depth(16);
        let exact = draw(&mut renderer);
        renderer.set_output_depth(10);
        let ten = draw(&mut renderer);
        renderer.set_output_depth(8);
        let eight = draw(&mut renderer);
        let error = |dithered: &[[i32; 3]]| {
            let diffs: Vec<i32> = dithered
                .iter()
                .zip(&exact)
                .flat_map(|(a, b)| (0..3).map(move |c| (a[c] - b[c]).abs()))
                .collect();
            let worst = diffs.iter().copied().max().unwrap_or(0);
            let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
            (worst, mean)
        };
        let (ten_worst, ten_mean) = error(&ten);
        let (eight_worst, eight_mean) = error(&eight);
        eprintln!(
            "10-bit target: 10-bit dither worst {ten_worst} mean {ten_mean:.3} codes, \
             8-bit dither worst {eight_worst} mean {eight_mean:.3} codes"
        );
        assert_eq!(
            detected, ten,
            "detected 10 bits dithers as set_output_depth(10)"
        );
        assert!(ten_worst <= 1, "10-bit dither moves a code by {ten_worst}");
        assert!(
            eight_worst >= 3,
            "8-bit dither on 10 bits: ±{eight_worst} codes"
        );
        assert!(ten_mean * 2.0 < eight_mean);
        unsafe {
            (gl.delete_framebuffers)(1, &fbo);
            (gl.delete_textures)(1, &tex);
        }
        drop(_current);
        // The offscreen RGBA8 output dithers for 8 bits whatever the setting.
        renderer.last_upload = None;
        let again = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("offscreen render");
        assert_eq!(offscreen, again, "offscreen RGBA8 output changed");
    }

    #[test]
    fn cpu_full_range_decodes_every_code() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (64, 32);
        let level = |r: &mut EglDmaBufRenderer, y: u16, range: crate::ColorRange| {
            let mut frame = grey(size, y);
            frame.color_range = range;
            let p = r
                .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
                .expect("render");
            px(&p, size.0, 10, 10)[0]
        };
        use crate::ColorRange::{Full, Limited};
        // Limited: 16 is black, 235 white. Full: 16 and 235 are greys.
        assert!(level(&mut renderer, 16, Limited) <= 1);
        assert!(level(&mut renderer, 235, Limited) >= 254);
        let dark = level(&mut renderer, 16, Full);
        let light = level(&mut renderer, 235, Full);
        eprintln!("full range: 16 -> {dark}, 235 -> {light}");
        assert!(dark.abs_diff(16) <= 1, "full 16 -> {dark}");
        assert!(light.abs_diff(235) <= 1, "full 235 -> {light}");
        assert!(level(&mut renderer, 0, Full) <= 1);
        assert!(level(&mut renderer, 255, Full) >= 254);
    }

    #[test]
    fn cpu_rotation_turns_the_picture() {
        let Some(mut renderer) = headless() else {
            return;
        };
        // 64x32: dark left half, bright right half.
        let mut frame = cpu_nv12((64, 32), (64, 64), |x, _| {
            [if x < 32 { 16 } else { 235 }, 128, 128]
        });
        let (w, h) = (32, 64);
        for (deg, top, bottom) in [(90u16, 0u8, 255u8), (270, 255, 0)] {
            frame.rotation_deg = deg;
            let p = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
                .expect("render");
            assert_px(&p, w, 16, 8, [top; 3], 2, &format!("{deg}: top"));
            assert_px(&p, w, 16, 56, [bottom; 3], 2, &format!("{deg}: bottom"));
        }
        frame.rotation_deg = 180;
        let p = renderer
            .render_cpu_to_fbo(&frame, 64, 32, FitMode::Fit)
            .expect("render");
        assert_px(&p, 64, 8, 16, [255; 3], 2, "180: left is the right half");
        assert_px(&p, 64, 56, 16, [0; 3], 2, "180: right is the left half");
    }

    #[test]
    fn brightness_shifts_mid_grey() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (64, 32);
        // Y' = 126 -> (126 - 16) / 219 = 0.502.
        let frame = grey(size, 126);
        let level = |r: &mut EglDmaBufRenderer, brightness: f32| {
            r.set_settings(VideoRenderSettings {
                brightness,
                ..VideoRenderSettings::default()
            });
            let p = r
                .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
                .expect("render");
            assert_px(
                &p,
                size.0,
                10,
                10,
                [px(&p, size.0, 10, 10)[0]; 3],
                1,
                "grey",
            );
            px(&p, size.0, 10, 10)[0]
        };
        let base = level(&mut renderer, 0.0);
        let up = level(&mut renderer, 0.2);
        let down = level(&mut renderer, -0.2);
        eprintln!("brightness: -0.2 -> {down}, 0 -> {base}, +0.2 -> {up}");
        assert!(base.abs_diff(128) <= 2, "neutral grey {base}");
        assert!(up.abs_diff(base + 51) <= 2, "+0.2: {up}");
        assert!(down.abs_diff(base - 51) <= 2, "-0.2: {down}");
    }

    #[test]
    fn contrast_scales_around_mid_grey() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (64, 32);
        // 0.25 and 0.75 limited-range luma.
        let frame = cpu_nv12(size, (size.0, size.0), |x, _| {
            [if x < 32 { 71 } else { 180 }, 128, 128]
        });
        let render = |r: &mut EglDmaBufRenderer, contrast: f32| {
            r.set_settings(VideoRenderSettings {
                contrast,
                ..VideoRenderSettings::default()
            });
            let p = r
                .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
                .expect("render");
            (px(&p, size.0, 8, 16)[0], px(&p, size.0, 56, 16)[0])
        };
        let (dark, light) = render(&mut renderer, 1.0);
        let expect = |v: u8, c: f64| ((f64::from(v) / 255.0 - 0.5) * c + 0.5) * 255.0;
        for c in [1.5f32, 0.5] {
            let (d, l) = render(&mut renderer, c);
            eprintln!("contrast {c}: ({dark}, {light}) -> ({d}, {l})");
            assert!(
                (f64::from(d) - expect(dark, c.into())).abs() <= 2.5,
                "dark {d}"
            );
            assert!(
                (f64::from(l) - expect(light, c.into())).abs() <= 2.5,
                "light {l}"
            );
        }
        let (d, l) = render(&mut renderer, 1.5);
        assert!(l - d > light - dark, "more contrast");
    }

    #[test]
    fn zero_saturation_turns_colour_grey() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (64, 64);
        let frame = cpu_nv12(size, (size.0, size.0), quadrants(size));
        let colour = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(VideoRenderSettings {
            saturation: 0.0,
            ..VideoRenderSettings::default()
        });
        let grey = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        for (x, y, what) in [(16, 16, "red"), (48, 16, "blue")] {
            let c = px(&colour, size.0, x, y);
            let g = px(&grey, size.0, x, y);
            eprintln!("{what}: {c:?} -> {g:?}");
            let luma =
                0.2126 * f64::from(c[0]) + 0.7152 * f64::from(c[1]) + 0.0722 * f64::from(c[2]);
            for ch in 0..3 {
                assert!(
                    (f64::from(g[ch]) - luma).abs() <= 2.5,
                    "{what}: {g:?} is the Rec.709 luma {luma}"
                );
            }
            assert!(c[0].abs_diff(c[2]) > 50, "{what} was saturated: {c:?}");
        }
    }

    #[test]
    fn cas_sharpens_a_step_edge() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (64, 32);
        let frame = cpu_nv12(size, (size.0, size.0), |x, _| {
            [if x < 32 { 80 } else { 170 }, 128, 128]
        });
        let soft = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(VideoRenderSettings {
            sharpness: 0.8,
            ..VideoRenderSettings::default()
        });
        let sharp = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        let rows = 4..28;
        let at = |p: &[u8], x| column_mean(p, size.0, x, rows.clone());
        eprintln!(
            "edge 31/32: soft {:.1}/{:.1}, sharp {:.1}/{:.1}",
            at(&soft, 31),
            at(&soft, 32),
            at(&sharp, 31),
            at(&sharp, 32)
        );
        assert!(at(&sharp, 31) < at(&soft, 31) - 3.0, "dark side darker");
        assert!(at(&sharp, 32) > at(&soft, 32) + 3.0, "bright side brighter");
        assert!(
            at(&sharp, 31) > 5.0 && at(&sharp, 32) < 250.0,
            "no clipping"
        );
        assert!(
            (at(&sharp, 8) - at(&soft, 8)).abs() <= 1.0,
            "flat area untouched"
        );
        assert!(
            (at(&sharp, 56) - at(&soft, 56)).abs() <= 1.0,
            "flat area untouched"
        );
        assert_eq!(px(&sharp, size.0, 31, 16)[3], 255);
    }

    #[test]
    fn deband_smooths_steps_but_keeps_edges() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (256, 64);
        // Top: 2-code luma bands 16 pixels wide. Bottom: a hard edge.
        let frame = cpu_nv12(size, (size.0, size.0), |x, y| {
            let luma = if y < 32 {
                60 + 2 * (x / 16) as u16
            } else if x < 128 {
                40
            } else {
                200
            };
            [luma, 128, 128]
        });
        let plain = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(VideoRenderSettings {
            deband: 0.7,
            ..VideoRenderSettings::default()
        });
        let smooth = renderer
            .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
            .expect("render");
        let band = |p: &[u8], x| column_mean(p, size.0, x, 4..28);
        let edge = |p: &[u8], x| column_mean(p, size.0, x, 36..60);
        // Mean step across the band boundaries at x = 16k - 1 | 16k.
        let step = |p: &[u8]| {
            (2..14)
                .map(|k| band(p, 16 * k) - band(p, 16 * k - 1))
                .sum::<f64>()
                / 12.0
        };
        let (before, after) = (step(&plain), step(&smooth));
        eprintln!("band step {before:.2} -> {after:.2}");
        assert!(before > 1.5, "the ramp bands: {before}");
        assert!(after < before * 0.6, "debanded: {before} -> {after}");
        for x in [126, 127, 128, 129] {
            assert!(
                (edge(&plain, x) - edge(&smooth, x)).abs() <= 1.0,
                "edge kept at x = {x}"
            );
        }
        assert!(
            edge(&smooth, 128) - edge(&smooth, 127) > 150.0,
            "edge stays hard"
        );
    }

    #[test]
    fn hdr_tone_map_modes_differ_and_stay_ordered() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (360, 200);
        let frame = super::super::generate_test_p010_hdr10_frame(w, h, 0);
        let nits = super::super::HDR10_TEST_LUMINANCE_NITS;
        let bars = nits.len() as u32;
        let mut by_mode = Vec::new();
        for (mode, target) in [
            (HdrToneMapMode::Bt2390, 203.0),
            (HdrToneMapMode::Bt2390, 600.0),
            (HdrToneMapMode::Hable, 203.0),
            (HdrToneMapMode::Reinhard, 203.0),
            (HdrToneMapMode::Passthrough, 203.0),
        ] {
            renderer.set_settings(VideoRenderSettings {
                hdr_tone_map: mode,
                hdr_target_nits: target,
                ..VideoRenderSettings::default()
            });
            let pixels = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("HDR render");
            let levels: Vec<u8> = (0..bars)
                .map(|i| {
                    let p = px(&pixels, w, (2 * i + 1) * w / (2 * bars), h * 5 / 8);
                    assert!(
                        p[0].abs_diff(p[1]) <= 3 && p[1].abs_diff(p[2]) <= 3,
                        "{mode:?}: neutral {p:?}"
                    );
                    p[0]
                })
                .collect();
            eprintln!("{mode:?} @ {target} nits: {levels:?}");
            assert!(levels[0] <= 2, "{mode:?}: black stays black");
            assert!(
                levels.windows(2).all(|p| p[1] >= p[0]),
                "{mode:?}: ordered {levels:?}"
            );
            assert!(
                levels[4] > levels[1] + 30,
                "{mode:?}: highlights {levels:?}"
            );
            by_mode.push(levels);
        }
        for i in 0..by_mode.len() {
            for j in i + 1..by_mode.len() {
                let differ = by_mode[i]
                    .iter()
                    .zip(&by_mode[j])
                    .any(|(a, b)| a.abs_diff(*b) > 4);
                assert!(differ, "modes {i} and {j} differ: {by_mode:?}");
            }
        }
        // A brighter target keeps more highlight separation but shows
        // 100-nit content darker (output 1.0 is now 600 nits).
        assert!(by_mode[1][1] < by_mode[0][1], "{by_mode:?}");
        assert!(by_mode[1][5] - by_mode[1][4] >= by_mode[0][5] - by_mode[0][4]);
        // Passthrough: the PQ signal itself (ST 2084 inverse EOTF).
        let pq = |n: f64| {
            let (m1, m2, c1, c2, c3) = (0.1593017578125, 78.84375, 0.8359375, 18.8515625, 18.6875);
            let p = (n / 10000.0).powf(m1);
            ((c1 + c2 * p) / (1.0 + c3 * p)).powf(m2)
        };
        for (i, n) in nits.iter().enumerate().skip(1) {
            let want = pq(*n) * 255.0;
            let got = f64::from(by_mode[4][i]);
            assert!(
                (got - want).abs() <= 4.0,
                "passthrough {n} nits: {got} vs {want:.1}"
            );
        }
    }

    // -- high-quality scaling, zoom / pan / aspect, screenshots --------------

    /// `warm_up` builds every program a stream's first picture needs (that
    /// picture then builds none), leaves no trace in the diagnostics, and
    /// the picture draws exactly as without it.
    #[test]
    fn warm_up_builds_the_first_pictures_programs() {
        let settings = VideoRenderSettings {
            high_quality_scaling: true,
            deband: 0.3,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            ..VideoRenderSettings::default()
        };
        let frames = [
            ("SDR", TransferFunction::Sdr, grey((64, 36), 120)),
            (
                "PQ",
                TransferFunction::Pq,
                cpu_p010((64, 36), (128, 128), |x, _| [100 + x as u16 * 10, 480, 560]),
            ),
        ];
        for (what, transfer, frame) in frames {
            let (Some(mut warm), Some(mut cold)) = (headless(), headless()) else {
                return;
            };
            for r in [&mut warm, &mut cold] {
                // A deterministic program choice: no background specialisation.
                r.specialize = false;
                r.set_settings(settings);
            }
            let before = warm.draw_info();
            assert!(
                warm.exclusive_context,
                "{what}: the owned context is exclusive"
            );
            warm.warm_up(transfer).expect("warm-up");
            assert!(warm.exclusive_context);
            assert_eq!(warm.draw_info(), before, "{what}: diagnostics untouched");
            {
                // The window's framebuffer stays bound for the next draw.
                let _current = warm.bind_owned().expect("current");
                assert_eq!(warm.gl.integer(GL_DRAW_FRAMEBUFFER_BINDING), 0, "{what}");
                assert_eq!(warm.gl.integer(GL_READ_FRAMEBUFFER_BINDING), 0, "{what}");
            }
            assert_eq!(
                warm.cpu_uploads, 0,
                "{what}: the warm-up upload is not counted"
            );
            let built = |r: &EglDmaBufRenderer| r.variants.len();
            let warmed = built(&warm);
            assert!(warmed > 0, "{what}: warm-up built the stream's variants");
            // Warming the same pair again does nothing.
            warm.warm_up(transfer).expect("second warm-up");
            assert_eq!(built(&warm), warmed);
            let (w, h) = (128, 72);
            let a = warm
                .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
                .expect("warm draw");
            assert_eq!(
                built(&warm),
                warmed,
                "{what}: the first picture built a program"
            );
            let b = cold
                .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
                .expect("cold draw");
            assert!(built(&cold) > 0);
            assert!(a == b, "{what}: the warm-up changed the picture");
        }
    }

    fn hq() -> VideoRenderSettings {
        VideoRenderSettings {
            high_quality_scaling: true,
            ..VideoRenderSettings::default()
        }
    }

    #[test]
    fn view_geometry_moves_the_transform_but_not_the_crop() {
        let neutral = dmabuf_geometry_view(
            (1920, 1088),
            (1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &VideoRenderSettings::default(),
        );
        assert_eq!(
            neutral,
            dmabuf_geometry_oriented(
                (1920, 1088),
                (1920, 1080),
                (1, 1),
                0,
                (1920, 1080),
                FitMode::Fit
            )
        );
        let zoomed = dmabuf_geometry_view(
            (1920, 1088),
            (1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &VideoRenderSettings {
                zoom: 2.0,
                pan_x: 1.0,
                pan_y: -1.0,
                ..VideoRenderSettings::default()
            },
        );
        let [sx, sy, ox, oy] = zoomed.transform;
        assert!(close(sx, 0.5) && close(sy, 0.5) && close(ox, 0.5) && close(oy, 0.0));
        assert_eq!(zoomed.crop, neutral.crop, "crop is the visible picture");
        assert_eq!(zoomed.luma_bounds, neutral.luma_bounds);
        assert_eq!(zoomed.chroma_bounds, neutral.chroma_bounds);
        // A 2.39 override letterboxes a 16:9 picture in a 16:9 target.
        let scope = dmabuf_geometry_view(
            (1920, 1088),
            (1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &VideoRenderSettings {
                aspect_override: Some(2.39),
                ..VideoRenderSettings::default()
            },
        );
        let r = 2.39_f32 * 1080.0 / 1920.0;
        assert!(close(scope.transform[0], 1.0) && (scope.transform[1] - r).abs() < 1e-5);
    }

    #[test]
    fn bicubic_keeps_flat_fields_ramps_and_edges() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (128, 64);
        let rows = 8..56;
        let at = |p: &[u8], x| column_mean(p, w, x, rows.clone());

        // Flat field: the same level everywhere (dither aside).
        renderer.set_settings(hq());
        let flat = renderer
            .render_cpu_to_fbo(&grey((32, 16), 126), w, h, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(VideoRenderSettings::default());
        let flat_bl = renderer
            .render_cpu_to_fbo(&grey((32, 16), 126), w, h, FitMode::Stretch)
            .expect("render");
        // Same dither pattern in both: equal luma gives equal pixels.
        for x in 0..w {
            let (a, b) = (at(&flat, x), at(&flat_bl, x));
            assert!((a - b).abs() <= 0.5, "flat at {x}: {a} vs {b}");
        }

        // Linear ramp: bicubic matches bilinear in the interior, monotonic.
        let ramp = cpu_nv12((32, 16), (32, 32), |x, _| [16 + x as u16 * 7, 128, 128]);
        let bl = renderer
            .render_cpu_to_fbo(&ramp, w, h, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(hq());
        let cubic = renderer
            .render_cpu_to_fbo(&ramp, w, h, FitMode::Stretch)
            .expect("render");
        for x in 8..w - 8 {
            assert!(
                at(&cubic, x) >= at(&cubic, x - 1) - 0.6,
                "ramp monotonic at {x}"
            );
            assert!((at(&cubic, x) - at(&bl, x)).abs() <= 1.5, "ramp at {x}");
        }

        // Hard step: sharper than bilinear; outer columns keep their level.
        let step = cpu_nv12((16, 16), (16, 16), |x, _| {
            [if x < 8 { 16 } else { 235 }, 128, 128]
        });
        let cubic = renderer
            .render_cpu_to_fbo(&step, w, h, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(VideoRenderSettings::default());
        let bl = renderer
            .render_cpu_to_fbo(&step, w, h, FitMode::Stretch)
            .expect("render");
        let max_diff = (0..w)
            .map(|x| (at(&cubic, x) - at(&bl, x)).abs())
            .fold(0.0, f64::max);
        assert!(max_diff > 3.0, "bicubic changes the edge: {max_diff}");
        assert!(at(&cubic, 0) <= 1.0 && at(&cubic, w - 1) >= 254.0);

        // 1:1 stays bit-exact bilinear even with high quality on.
        renderer.set_settings(VideoRenderSettings::default());
        let native_bl = renderer
            .render_cpu_to_fbo(&step, 16, 16, FitMode::Stretch)
            .expect("render");
        renderer.set_settings(hq());
        let native_hq = renderer
            .render_cpu_to_fbo(&step, 16, 16, FitMode::Stretch)
            .expect("render");
        assert_eq!(native_bl, native_hq);
    }

    #[test]
    fn bicubic_rgba_keeps_flat_colour_and_stays_inside_the_picture() {
        let Some(mut renderer) = headless() else {
            return;
        };
        renderer.set_settings(hq());
        let (fw, fh) = (16, 8);
        let frame = VideoFrame {
            width: fw,
            height: fh,
            pts_secs: 0.0,
            format: PixelFormat::Rgba8,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            y_plane: [200u8, 100, 50, 255].repeat((fw * fh) as usize),
            y_stride: fw * 4,
            uv_plane: Vec::new(),
            uv_stride: 0,
            color_range: crate::ColorRange::Full,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        };
        // 2:1 picture in a 4:1 target: bars left and right.
        let (w, h) = (128, 32);
        let p = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Fit)
            .expect("render");
        for x in [32, 33, 64, 94, 95] {
            for y in [0, 16, 31] {
                assert_px(&p, w, x, y, [200, 100, 50], 0, "flat RGBA, edges included");
            }
        }
        assert_px(&p, w, 31, 16, [0, 0, 0], 0, "left bar");
        assert_px(&p, w, 96, 16, [0, 0, 0], 0, "right bar");
    }

    /// Zero copy with high quality on: the bicubic footprint near the last
    /// visible row must not reach the coded padding rows (green if read).
    #[test]
    fn bicubic_zero_copy_keeps_vaapi_padding_out() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (1920, 1080);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API DMA-BUF export: {e}")),
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, quadrants(display)))
            .unwrap_or(false);
        if !painted {
            return skip("dma-buf is not CPU-mappable");
        }
        let frame = zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        renderer.set_settings(hq());
        let (uw, uh) = (960, 1440);
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, uw, uh, FitMode::Stretch)
            .expect("upscaled render");
        for y in [uh - 1, uh - 2, uh - 3] {
            assert_px(&pixels, uw, 10, y, [255, 255, 255], 4, "no padding (white)");
            assert_px(&pixels, uw, uw - 10, y, [0, 0, 0], 4, "no padding (black)");
        }
        assert_px(&pixels, uw, 10, 10, [255, 0, 0], 4, "red");
        // Zoomed into the bottom-right corner: still black, no padding.
        renderer.set_settings(VideoRenderSettings {
            zoom: 4.0,
            pan_x: 1.0,
            pan_y: 1.0,
            ..hq()
        });
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, 480, 270, FitMode::Fit)
            .expect("zoomed render");
        for (x, y) in [(10, 10), (470, 260), (479, 269), (240, 269)] {
            assert_px(&pixels, 480, x, y, [0, 0, 0], 4, "zoomed corner black");
        }
        assert_eq!(renderer.live_egl_images(), 0);
    }

    #[test]
    fn zoom_pan_and_aspect_override_on_cpu_frames() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (64, 32);
        let halves = cpu_nv12((w, h), (w, w), |x, _| {
            [if x < w / 2 { 16 } else { 235 }, 128, 128]
        });
        for (pan_x, want) in [(1.0, [255, 255, 255]), (-1.0, [0, 0, 0])] {
            renderer.set_settings(VideoRenderSettings {
                zoom: 2.0,
                pan_x,
                ..VideoRenderSettings::default()
            });
            let p = renderer
                .render_cpu_to_fbo(&halves, w, h, FitMode::Stretch)
                .expect("render");
            for x in [1, 32, 62] {
                assert_px(&p, w, x, 16, want, 1, "panned half");
            }
        }
        // Square aspect forced on the 2:1 picture: pillarbox to 32 px.
        renderer.set_settings(VideoRenderSettings {
            aspect_override: Some(1.0),
            ..VideoRenderSettings::default()
        });
        let p = renderer
            .render_cpu_to_fbo(&grey((w, h), 126), w, h, FitMode::Fit)
            .expect("render");
        assert_px(&p, w, 4, 16, [0, 0, 0], 0, "left bar");
        assert_px(&p, w, 60, 16, [0, 0, 0], 0, "right bar");
        assert!(px(&p, w, 32, 16)[0] > 100, "picture in the middle");
    }

    #[test]
    fn render_engine_frame_to_rgba_captures_cpu_frames() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (160, 90);
        let mut frame = cpu_nv12(display, (display.0, display.0), quadrants(display));
        // Zero size: the natural display size, no bars.
        let shot = renderer
            .render_engine_frame_to_rgba(&EngineFrame::Cpu(frame.clone()), 0, 0)
            .expect("screenshot");
        assert_eq!(shot.len(), (160 * 90 * 4) as usize);
        assert_quadrants(&shot, display, "native screenshot");
        // Explicit size: scaled to it.
        let shot = renderer
            .render_engine_frame_to_rgba(&EngineFrame::Cpu(frame.clone()), 320, 180)
            .expect("screenshot");
        assert_eq!(shot.len(), (320 * 180 * 4) as usize);
        assert_quadrants(&shot, (320, 180), "scaled screenshot");
        // Settings apply: brightness lifts the black quadrant.
        renderer.set_settings(VideoRenderSettings {
            brightness: 0.2,
            ..VideoRenderSettings::default()
        });
        let shot = renderer
            .render_engine_frame_to_rgba(&EngineFrame::Cpu(frame.clone()), 0, 0)
            .expect("screenshot");
        assert!(px(&shot, 160, 120, 70)[0] > 40, "brightness applied");
        renderer.set_settings(VideoRenderSettings::default());
        // SAR and rotation shape the natural size.
        frame.sar = (2, 1);
        let shot = renderer
            .render_engine_frame_to_rgba(&EngineFrame::Cpu(frame.clone()), 0, 0)
            .expect("anamorphic");
        assert_eq!(shot.len(), (320 * 90 * 4) as usize);
        frame.sar = (1, 1);
        frame.rotation_deg = 90;
        let shot = renderer
            .render_engine_frame_to_rgba(&EngineFrame::Cpu(frame), 0, 0)
            .expect("rotated");
        assert_eq!(shot.len(), (90 * 160 * 4) as usize);
        // Clockwise: the picture's bottom-left (white) is now top-left.
        assert_px(&shot, 90, 20, 30, [255, 255, 255], 4, "rotated white");
    }

    #[test]
    fn render_engine_frame_to_rgba_captures_zero_copy_frames() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (1280, 720);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API DMA-BUF export: {e}")),
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, quadrants(display)))
            .unwrap_or(false);
        let frame = EngineFrame::ZeroCopy(zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        ));
        let shot = renderer
            .render_engine_frame_to_rgba(&frame, 0, 0)
            .expect("zero-copy screenshot");
        assert_eq!(shot.len(), (1280 * 720 * 4) as usize);
        assert_eq!(renderer.live_egl_images(), 0);
        if painted {
            assert_quadrants(&shot, display, "zero-copy screenshot");
            // The padded coded rows never reach the last picture row.
            assert_px(&shot, 1280, 10, 719, [255, 255, 255], 4, "bottom row");
        }
    }

    // -- spline, Display P3, Oklab, dynamic peak, contrast recovery ----------

    /// Limited-range 10-bit BT.2020 PQ codes of linear BT.2020 `nits`.
    fn pq_codes(nits: [f64; 3]) -> [u16; 3] {
        super::super::rgb_to_ycbcr_2020_10bit(nits.map(super::super::nits_to_pq_signal))
            .map(|c| c.round() as u16)
    }

    /// Code of a neutral PQ grey at `nits`.
    fn pq_grey(nits: f64) -> [u16; 3] {
        pq_codes([nits; 3])
    }

    /// Linear BT.2020 nits the shader decodes from limited-range `codes`.
    fn decoded_nits(codes: [u16; 3]) -> [f64; 3] {
        let [y, cb, cr] = codes.map(f64::from);
        let (y, cb, cr) = (
            (y - 64.0) / 876.0,
            (cb - 512.0) / 896.0,
            (cr - 512.0) / 896.0,
        );
        let r = y + 1.4746 * cr;
        let b = y + 1.8814 * cb;
        let g = (y - 0.2627 * r - 0.0593 * b) / 0.6780;
        [r, g, b].map(|c| super::super::hdr_reference::pq_to_nits(c.clamp(0.0, 1.0)))
    }

    /// Mean RGB of the `size` x `size` block centred on (x, y): the GLES
    /// output is dithered.
    fn mean_px(pixels: &[u8], width: u32, (x, y): (u32, u32), size: u32) -> [f64; 3] {
        let mut sum = [0.0; 3];
        for dy in 0..size {
            for dx in 0..size {
                let p = px(pixels, width, x + dx - size / 2, y + dy - size / 2);
                for c in 0..3 {
                    sum[c] += f64::from(p[c]);
                }
            }
        }
        sum.map(|v| v / f64::from(size * size))
    }

    /// No dynamic peak, no contrast recovery: the static curve alone.
    fn static_hdr() -> VideoRenderSettings {
        VideoRenderSettings {
            dynamic_peak: false,
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        }
    }

    #[test]
    fn spline_brightens_midtones_and_stays_ordered() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (360, 200);
        let frame = super::super::generate_test_p010_hdr10_frame(w, h, 0);
        let bars = super::super::HDR10_TEST_LUMINANCE_NITS.len() as u32;
        renderer.set_hdr_peak_nits(Some(10000.0));
        let mut by_mode = Vec::new();
        for mode in [HdrToneMapMode::Bt2390, HdrToneMapMode::Spline] {
            renderer.set_settings(VideoRenderSettings {
                hdr_tone_map: mode,
                ..static_hdr()
            });
            let pixels = renderer
                .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
                .expect("HDR render");
            let levels: Vec<f64> = (0..bars)
                .map(|i| mean_px(&pixels, w, ((2 * i + 1) * w / (2 * bars), h * 5 / 8), 5)[1])
                .collect();
            eprintln!("{mode:?}: {levels:?}");
            by_mode.push(levels);
        }
        let (eetf, spline) = (&by_mode[0], &by_mode[1]);
        assert!(spline[0] <= 2.0);
        assert!(spline.windows(2).all(|p| p[1] > p[0]), "ordered {spline:?}");
        assert!(spline[5] < 254.0, "4000 nits rolls off under white");
        assert!(
            spline[1] > eetf[1] + 2.0 && spline[2] > eetf[2] + 2.0,
            "{spline:?} vs {eetf:?}"
        );
        // The f64 mirror agrees.
        use super::super::hdr_reference as hr;
        for (i, nits) in super::super::HDR10_TEST_LUMINANCE_NITS
            .iter()
            .enumerate()
            .skip(1)
        {
            let n = decoded_nits(pq_grey(*nits))[1];
            let want = hr::srgb_oetf(hr::tone_luma(n, 10000.0, 203.0, true)) * 255.0;
            assert!(
                (spline[i] - want).abs() <= 3.0,
                "{nits} nits: {} vs {want:.1}",
                spline[i]
            );
        }
    }

    #[test]
    fn display_p3_keeps_white_and_sdr_colour() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (160, 90);
        let frame = cpu_nv12(display, (display.0, display.0), quadrants(display));
        let (w, h) = display;
        renderer.set_settings(VideoRenderSettings {
            output_gamut: OutputGamut::DisplayP3,
            ..VideoRenderSettings::default()
        });
        let pixels = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("P3 render");
        assert_px(
            &pixels,
            w,
            w / 4,
            h * 3 / 4,
            [255, 255, 255],
            1,
            "D65 white",
        );
        assert_px(&pixels, w, w * 3 / 4, h * 3 / 4, [0, 0, 0], 1, "black");
        // BT.709 red, re-expressed in P3 primaries (not the P3 primary).
        let want = super::super::gamut::BT709_TO_DISPLAY_P3
            .map(|row| (row[0].powf(1.0 / 2.4) * 255.0).round() as u8);
        assert_px(&pixels, w, w / 4, h / 4, want, 4, "red in P3");
        let grey = grey(display, 126);
        let p3_grey = renderer
            .render_cpu_to_fbo(&grey, w, h, FitMode::Stretch)
            .unwrap();
        renderer.set_settings(VideoRenderSettings::default());
        let plain = renderer
            .render_cpu_to_fbo(&grey, w, h, FitMode::Stretch)
            .unwrap();
        let (a, b) = (px(&p3_grey, w, w / 2, h / 2), px(&plain, w, w / 2, h / 2));
        assert!(
            a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1),
            "grey {a:?} vs {b:?}"
        );

        // HDR neutral greys stay neutral on P3.
        let hdr = super::super::generate_test_p010_hdr10_frame(360, 200, 0);
        renderer.set_settings(VideoRenderSettings {
            output_gamut: OutputGamut::DisplayP3,
            ..static_hdr()
        });
        let pixels = renderer
            .render_cpu_to_fbo(&hdr, 360, 200, FitMode::Stretch)
            .unwrap();
        for i in 0..6 {
            let p = mean_px(&pixels, 360, ((2 * i + 1) * 30, 125), 5);
            assert!(
                p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) <= 2.0,
                "neutral {p:?}"
            );
        }
    }

    #[test]
    fn oklab_gamut_mapping_keeps_hue() {
        use super::super::gamut;
        use super::super::hdr_reference as hr;
        let Some(mut renderer) = headless() else {
            return;
        };
        let colours = [
            ("red", [150.0, 0.0, 0.0]),
            ("green", [0.0, 150.0, 0.0]),
            ("blue", [0.0, 0.0, 200.0]),
            ("orange", [150.0, 60.0, 0.0]),
        ];
        let codes: Vec<[u16; 3]> = colours.iter().map(|(_, n)| pq_codes(*n)).collect();
        let size = (160, 40);
        let frame = cpu_p010(size, (size.0 * 2, size.0 * 2), |x, _| {
            codes[(x * 4 / size.0) as usize]
        });
        for (output_gamut, p3) in [(OutputGamut::Bt709, false), (OutputGamut::DisplayP3, true)] {
            let to_target = if p3 {
                gamut::BT2020_TO_DISPLAY_P3
            } else {
                gamut::BT2020_TO_BT709
            };
            for perceptual in [true, false] {
                renderer.set_settings(VideoRenderSettings {
                    output_gamut,
                    perceptual_gamut: perceptual,
                    ..static_hdr()
                });
                let pixels = renderer
                    .render_cpu_to_fbo(&frame, size.0, size.1, FitMode::Stretch)
                    .expect("render");
                for (i, (name, _)) in colours.iter().enumerate() {
                    let got = mean_px(&pixels, size.0, (20 + 40 * i as u32, 20), 7);
                    let lin = gamut::apply(&to_target, decoded_nits(codes[i]));
                    let want = hr::hue_deg(hr::oklab(lin, p3));
                    let dh = hr::hue_diff(hr::output_hue(got, p3), want);
                    eprintln!("GLES {output_gamut:?} perceptual={perceptual} {name}: {got:?}, hue error {dh:.2}");
                    assert!(got.iter().all(|c| c.is_finite()));
                    if perceptual {
                        assert!(dh < 3.0, "{output_gamut:?} {name}: hue moved {dh} deg");
                    } else if *name == "blue" {
                        assert!(dh > 6.0, "the legacy clip shifts blue: {dh}");
                    }
                }
            }
        }
    }

    /// A PQ frame: left half a 100-nit grey, right half a `highlight`-nit grey.
    fn split_scene(size: (u32, u32), highlight: f64) -> VideoFrame {
        let (mid, hi) = (pq_grey(100.0), pq_grey(highlight));
        cpu_p010(size, (size.0 * 2, size.0 * 2), move |x, _| {
            if x < size.0 / 2 {
                mid
            } else {
                hi
            }
        })
    }

    #[test]
    fn dynamic_peak_follows_the_scene() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (192, 108);
        let (w, h) = size;
        let render = |r: &mut EglDmaBufRenderer, highlight: f64| {
            let pixels = r
                .render_cpu_to_fbo(&split_scene(size, highlight), w, h, FitMode::Stretch)
                .expect("HDR render");
            (
                mean_px(&pixels, w, (w / 4, h / 2), 9)[1],
                r.dynamic_peak_nits(),
            )
        };
        renderer.set_settings(VideoRenderSettings {
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        });
        assert_eq!(renderer.dynamic_peak_nits(), None, "nothing measured yet");
        let (mid_dim, peak_dim) = render(&mut renderer, 250.0);
        let (mid_bright, peak_bright) = render(&mut renderer, 4000.0);
        let (peak_dim, peak_bright) = (peak_dim.expect("measured"), peak_bright.expect("measured"));
        eprintln!("250-nit scene: peak {peak_dim}, 100 nits -> {mid_dim}; 4000-nit scene: peak {peak_bright}, 100 nits -> {mid_bright}");
        assert!((240.0..=275.0).contains(&peak_dim), "dim peak {peak_dim}");
        assert!(
            (3700.0..=4300.0).contains(&peak_bright),
            "a 2x brighter peak snaps: {peak_bright}"
        );
        assert!(peak_dim < peak_bright);
        assert!(
            mid_dim > mid_bright + 10.0,
            "the dim scene shows its midtones brighter"
        );
        // Without a measure and without metadata the film counts as one of
        // the usual masters, not as one of 10000 nits: midtones nearly as
        // bright as the measured dim scene's.
        renderer.set_settings(static_hdr());
        let (mid_static, none) = render(&mut renderer, 250.0);
        assert_eq!(none, None, "dynamic peak off reports nothing");
        assert!(
            mid_static > mid_bright + 10.0 && mid_static <= mid_dim,
            "{mid_static} between {mid_bright} and {mid_dim}"
        );
        // Against the whole range of PQ the dim scene gains a lot.
        renderer.set_hdr_peak_nits(Some(10000.0));
        let (mid_whole, _) = render(&mut renderer, 250.0);
        renderer.set_hdr_peak_nits(None);
        assert!(
            mid_dim > mid_whole + 10.0,
            "{mid_dim} vs {mid_whole} at 10000 nits"
        );

        // Similar frames: the peak ramps smoothly (faster up than down).
        renderer.set_settings(VideoRenderSettings {
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        });
        renderer.reset_dynamic_peak();
        let (_, start) = render(&mut renderer, 1000.0);
        let start = start.unwrap();
        let mut peaks = vec![start];
        for _ in 0..40 {
            peaks.push(render(&mut renderer, 1300.0).1.unwrap());
        }
        eprintln!("ramp 1000 -> 1300 nits: {:?}", &peaks[..6]);
        assert!(
            peaks[1] > start && peaks[1] < start + 0.5 * (1300.0 - start),
            "{peaks:?}"
        );
        assert!(
            peaks.windows(2).all(|p| p[1] >= p[0]),
            "monotonic ramp {peaks:?}"
        );
        let settled = *peaks.last().unwrap();
        assert!(
            (1250.0..=1400.0).contains(&settled),
            "settles at the new peak: {settled}"
        );
        let (_, down) = render(&mut renderer, 1000.0);
        let fall = settled - down.unwrap();
        assert!(
            fall > 0.0 && fall < peaks[1] - start,
            "falls slower than it rose: {fall}"
        );

        // Scene cuts snap: a 2x brighter peak, then a big mean drop.
        let (_, cut_up) = render(&mut renderer, 4000.0);
        assert!(cut_up.unwrap() > 3700.0, "{cut_up:?}");
        let (_, cut_down) = render(&mut renderer, 250.0);
        assert!(
            cut_down.unwrap() < 275.0,
            "a mean-brightness cut snaps down: {cut_down:?}"
        );

        // SDR frames and stops reset it.
        let mut sdr = split_scene(size, 250.0);
        sdr.transfer = TransferFunction::Sdr;
        renderer
            .render_cpu_to_fbo(&sdr, w, h, FitMode::Stretch)
            .unwrap();
        assert_eq!(renderer.dynamic_peak_nits(), None, "SDR has no scene peak");
        render(&mut renderer, 1000.0);
        assert!(renderer.dynamic_peak_nits().is_some());
        renderer.clear_current_fb(0, 0);
        assert_eq!(
            renderer.dynamic_peak_nits(),
            None,
            "a stop forgets the scene"
        );
        // Passthrough skips the analysis.
        renderer.set_settings(VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            ..VideoRenderSettings::default()
        });
        assert_eq!(render(&mut renderer, 1000.0).1, None);
        // The metadata peak caps it.
        renderer.set_settings(VideoRenderSettings::default());
        let mut capped = split_scene(size, 4000.0);
        capped.hdr_metadata.max_cll = Some(1000);
        renderer
            .render_cpu_to_fbo(&capped, w, h, FitMode::Stretch)
            .unwrap();
        assert!(renderer.dynamic_peak_nits().unwrap() <= 1000.0);
    }

    #[test]
    fn live_frames_read_the_peak_back_without_waiting() {
        let Some(mut renderer) = headless() else {
            return;
        };
        // The grid comes with the first analysis program.
        {
            let _current = renderer.bind_owned().expect("current");
            if matches!(renderer.variant(ShaderKey::analysis(false)), Ok(Some(_))) {
                renderer.ensure_luma_grid();
            }
        }
        if renderer.luma.fbo == 0 || renderer.readback.slots.is_empty() {
            return skip("no luminance grid or readback buffers");
        }
        let size = (192, 108);
        let gl = renderer.gl;
        let guard = renderer.bind_owned().expect("current");
        let finish: unsafe extern "C" fn() =
            unsafe { renderer.gl.lookup_fn("glFinish") }.expect("glFinish");
        renderer.ensure_target(size.0, size.1).expect("target");
        unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, renderer.target.fbo) };
        renderer.set_settings(VideoRenderSettings {
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        });
        let draw = |r: &mut EglDmaBufRenderer, highlight: f64| {
            r.render_cpu_to_current_fb(
                &split_scene(size, highlight),
                size.0,
                size.1,
                FitMode::Stretch,
            )
            .expect("live HDR frame");
            r.dynamic_peak_nits()
        };
        let live = |r: &mut EglDmaBufRenderer, highlight: f64| draw(r, highlight).expect("peak");
        // The first frame of a stream does not wait for its own grid: it is
        // tone-mapped to the static peak (no metadata: the usual master's)
        // while the grid is read back behind it.
        assert_eq!(draw(&mut renderer, 250.0), None, "frame 0 never waits");
        assert!(renderer.dynamic_peak_pending());
        let static_peak = unmeasured_peak_nits(
            TransferFunction::Pq,
            &split_scene(size, 250.0).hdr_metadata,
            None,
        )
        .max(renderer.settings().hdr_target_nits);
        assert_eq!(renderer.draw_info().source_peak_nits, static_peak);
        // Its grid comes back with the next frame once the GPU is done.
        unsafe { finish() };
        let first = live(&mut renderer, 250.0);
        assert!((240.0..=275.0).contains(&first), "{first}");
        assert!(!renderer.dynamic_peak_pending());
        // Later frames queue their grid and use those of earlier frames: a
        // brighter frame shows up one frame late, once the GPU is done.
        let same = live(&mut renderer, 4000.0);
        assert!((240.0..=275.0).contains(&same), "not waited for: {same}");
        unsafe { finish() };
        let snapped = live(&mut renderer, 4000.0);
        assert!(snapped > 3700.0, "the 4000-nit frame arrives: {snapped}");
        // Nothing queued is lost or reread while the GPU keeps up.
        for _ in 0..10 {
            unsafe { finish() };
            let peak = live(&mut renderer, 4000.0);
            assert!((3700.0..=4300.0).contains(&peak), "{peak}");
        }
        // A stop forgets the queue: the next stream starts over, again
        // without waiting, and never sees the old stream's grids.
        renderer.clear_current_fb(0, 0);
        assert!(!renderer.dynamic_peak_pending());
        assert_eq!(draw(&mut renderer, 250.0), None, "restart never waits");
        unsafe { finish() };
        let restart = live(&mut renderer, 250.0);
        assert!((240.0..=275.0).contains(&restart), "{restart}");
        assert!(gl.check("live readback").is_ok());
        // Regression: a picture drawn again and again (the controls fade over it) moved the
        // brightness on with each draw, though nothing in it had changed.
        let dimmer = split_scene(size, 1500.0);
        let mut again = || {
            renderer
                .render_cpu_to_current_fb(&dimmer, size.0, size.1, FitMode::Stretch)
                .expect("the same picture");
            unsafe { finish() };
            renderer.dynamic_peak_nits().expect("peak")
        };
        again();
        let settled = again();
        for _ in 0..30 {
            assert_eq!(again(), settled);
        }
        // Offscreen captures stay synchronous and exact.
        drop(guard);
        renderer
            .render_cpu_to_fbo(&split_scene(size, 4000.0), size.0, size.1, FitMode::Stretch)
            .expect("capture");
        let captured = renderer.dynamic_peak_nits().unwrap();
        assert!(captured > 3700.0, "{captured}");
    }

    #[test]
    fn contrast_recovery_restores_highlight_detail() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (192, 108);
        let (w, h) = size;
        let (lo, hi, flat) = (pq_grey(1200.0), pq_grey(3000.0), pq_grey(2000.0));
        let bright_cell = |x: u32, y: u32| (x / 2 + y / 2).is_multiple_of(2);
        let textured = cpu_p010(size, (w * 2, w * 2), move |x, y| {
            if bright_cell(x, y) {
                hi
            } else {
                lo
            }
        });
        let plain = cpu_p010(size, (w * 2, w * 2), move |_, _| flat);
        // Mean output of the bright cells minus the dark cells, centre area.
        let amplitude = |pixels: &[u8]| {
            let (mut b, mut d, mut nb, mut nd) = (0.0, 0.0, 0.0, 0.0);
            for y in h / 4..h * 3 / 4 {
                for x in w / 4..w * 3 / 4 {
                    let v = f64::from(px(pixels, w, x, y)[1]);
                    if bright_cell(x, y) {
                        b += v;
                        nb += 1.0;
                    } else {
                        d += v;
                        nd += 1.0;
                    }
                }
            }
            b / nb - d / nd
        };
        let mut amps = Vec::new();
        let mut flats = Vec::new();
        for strength in [0.0, 0.3, 1.0] {
            renderer.set_settings(VideoRenderSettings {
                contrast_recovery: strength,
                dynamic_peak: false,
                ..VideoRenderSettings::default()
            });
            let t = renderer
                .render_cpu_to_fbo(&textured, w, h, FitMode::Stretch)
                .unwrap();
            amps.push(amplitude(&t));
            flats.push(
                renderer
                    .render_cpu_to_fbo(&plain, w, h, FitMode::Stretch)
                    .unwrap(),
            );
        }
        eprintln!("highlight texture amplitude at recovery 0, 0.3, 1: {amps:?}");
        assert!(amps[1] > amps[0] + 1.0, "{amps:?}");
        assert!(amps[2] > amps[1] + 2.0, "{amps:?}");
        // A flat field has no detail to recover: unchanged.
        for (i, f) in flats.iter().enumerate().skip(1) {
            let worst = f
                .iter()
                .zip(&flats[0])
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(worst <= 1, "flat field changed by {worst} at strength {i}");
        }
        // Works with the dynamic peak too (the default).
        renderer.set_settings(VideoRenderSettings::default());
        let t = renderer
            .render_cpu_to_fbo(&textured, w, h, FitMode::Stretch)
            .unwrap();
        renderer.set_settings(VideoRenderSettings {
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        });
        let t0 = renderer
            .render_cpu_to_fbo(&textured, w, h, FitMode::Stretch)
            .unwrap();
        assert!(
            amplitude(&t) > amplitude(&t0),
            "{} vs {}",
            amplitude(&t),
            amplitude(&t0)
        );
    }

    // -- 4K P010 HDR10 benchmark ------------------------------------------------

    /// A 3840x2160 P010 DMA-BUF painted with an HDR10 scene: a real
    /// VA-API decoder surface when there is one, else a linear GBM buffer
    /// (one `R16` buffer of 3240 rows: luma, then interleaved chroma at the
    /// same pitch, the layout a decoder exports).
    fn p010_4k(stress: bool) -> Option<(ZeroCopyFrame, Option<GbmDevice>, &'static str)> {
        let (w, h) = (3840u32, 2160u32);
        let (export, gbm, source) = match probe_vaapi_dmabuf_with(PixelFormat::P010, w, h) {
            Ok(export) => (export, None, "VA-API surface"),
            Err(_) => {
                let (export, gbm) = gbm_p010_export(w, h)?;
                (export, Some(gbm), "GBM linear buffer")
            }
        };
        // `stress`: a bright graded HDR10 scene, low-saturation colour from
        // 1 to 600 nits (much of it tone-mapped near white, so out of the
        // gamut-mapping fast path), a band of saturated BT.2020 colour (out
        // of BT.709 gamut) and 1000-4000-nit speculars. Otherwise a typical
        // film frame: the same colour from 1 to 250 nits, mostly dim
        // (average about 70 nits), with the speculars.
        let scene = move |x: u32, y: u32| -> [u16; 3] {
            let (u, v) = (f64::from(x) / f64::from(w), f64::from(y) / f64::from(h));
            let level = 0.5 + 0.5 * (u * 9.0).sin().abs();
            let nits = if stress {
                1.0 + 600.0 * (1.0 - v) * level
            } else {
                1.0 + 250.0 * (1.0 - v) * (1.0 - v) * level
            };
            let hue = u * std::f64::consts::TAU;
            let sat = if stress && v > 0.75 { 0.95 } else { 0.25 };
            let mut rgb = [0.0, 2.0, 4.0].map(|o| {
                nits * (1.0 + sat * (hue + o * std::f64::consts::FRAC_PI_3).cos()).max(0.0)
            });
            if (x / 64 + y / 64).is_multiple_of(23) {
                rgb = rgb.map(|c| c * 6.0 + 800.0);
            }
            pq_codes(rgb.map(|c| c.min(10000.0)))
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 2, scene))
            .unwrap_or(false);
        if !painted {
            return None;
        }
        let mut frame = zero_copy_frame(
            export,
            (w, h),
            PixelFormat::P010,
            ColorSpace::Bt2020,
            TransferFunction::Pq,
        );
        frame.hdr_metadata.max_cll = Some(4000);
        Some((frame, gbm, source))
    }

    fn gbm_p010_export(w: u32, h: u32) -> Option<(DmaBufExport, GbmDevice)> {
        type BoCreate = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void;
        let gbm = GbmDevice::open()?;
        let lib = unsafe { Library::new("libgbm.so.1") }.ok()?;
        let create: BoCreate = unsafe { lib_fn(&lib, "gbm_bo_create")? };
        let get_fd: unsafe extern "C" fn(*mut c_void) -> c_int =
            unsafe { lib_fn(&lib, "gbm_bo_get_fd")? };
        let get_stride: unsafe extern "C" fn(*mut c_void) -> u32 =
            unsafe { lib_fn(&lib, "gbm_bo_get_stride")? };
        let destroy: unsafe extern "C" fn(*mut c_void) = unsafe { lib_fn(&lib, "gbm_bo_destroy")? };
        const R16: u32 = u32::from_le_bytes(*b"R16 ");
        const USE_RENDERING: u32 = 1 << 2;
        const USE_LINEAR: u32 = 1 << 4;
        let bo = unsafe { create(gbm.device, w, h + h / 2, R16, USE_LINEAR | USE_RENDERING) };
        if bo.is_null() {
            return None;
        }
        let fd = unsafe { get_fd(bo) };
        let pitch = unsafe { get_stride(bo) };
        // The DMA-BUF fd keeps the memory alive.
        unsafe { destroy(bo) };
        if fd < 0 {
            return None;
        }
        let export = DmaBufExport {
            width: w,
            height: h,
            fourcc: DRM_FORMAT_P010,
            modifier: 0,
            fd: unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) },
            second: None,
            planes: vec![
                crate::DmaBufPlane {
                    offset: 0,
                    pitch,
                    object: 0,
                },
                crate::DmaBufPlane {
                    offset: pitch * h,
                    pitch,
                    object: 0,
                },
            ],
        };
        Some((export, gbm))
    }

    /// `cargo test --release --lib render::dmabuf_egl::tests::bench_4k_p010_hdr10 -- --ignored --nocapture`
    ///
    /// A 4K P010 HDR10 DMA-BUF drawn into a 2560x1600 framebuffer (a Retina
    /// window) with the Flutter player's settings, like live playback
    /// (`render_dmabuf_to_current_fb`), plus ablations.
    #[test]
    #[ignore = "benchmark"]
    fn bench_4k_p010_hdr10() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let Some((graded, _gbm, source)) = p010_4k(true) else {
            return skip("no 4K P010 DMA-BUF");
        };
        let Some((natural, _gbm2, _)) = p010_4k(false) else {
            return skip("no 4K P010 DMA-BUF");
        };
        eprintln!(
            "BENCH 4K P010 HDR10 {source} (modifier {:#x}) -> {}x{}",
            graded.dmabuf.modifier, 2560, 1600
        );
        let (vw, vh) = (2560u32, 1600u32);
        let flutter = VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Spline,
            high_quality_scaling: true,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            perceptual_gamut: true,
            output_gamut: OutputGamut::Bt709,
            ..VideoRenderSettings::default()
        };
        let gl = renderer.gl;
        let guard = renderer.bind_owned().expect("current");
        let finish: unsafe extern "C" fn() =
            unsafe { renderer.gl.lookup_fn("glFinish") }.expect("glFinish");
        renderer.ensure_target(vw, vh).expect("target");
        unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, renderer.target.fbo) };
        let iterations: u32 = std::env::var("VEYLO_BENCH_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(240);
        let cases = [
            ("flutter defaults, bright", flutter, &graded),
            ("flutter defaults, film", flutter, &natural),
            (
                "  film, no perc. gamut",
                VideoRenderSettings {
                    perceptual_gamut: false,
                    ..flutter
                },
                &natural,
            ),
            (
                "  no perceptual gamut",
                VideoRenderSettings {
                    perceptual_gamut: false,
                    ..flutter
                },
                &graded,
            ),
            (
                "  bilinear (hq off)",
                VideoRenderSettings {
                    high_quality_scaling: false,
                    ..flutter
                },
                &graded,
            ),
            (
                "  no analysis",
                VideoRenderSettings {
                    dynamic_peak: false,
                    contrast_recovery: 0.0,
                    ..flutter
                },
                &graded,
            ),
            (
                "  no dynamic peak",
                VideoRenderSettings {
                    dynamic_peak: false,
                    ..flutter
                },
                &graded,
            ),
        ];
        for (name, settings, frame) in cases {
            renderer.set_settings(settings);
            renderer.reset_dynamic_peak();
            for _ in 0..20 {
                renderer
                    .render_dmabuf_to_current_fb(frame, vw, vh, FitMode::Fit)
                    .expect("warm-up");
            }
            unsafe { finish() };
            // Pipelined, like a compositor-driven loop: throughput.
            let mut call = std::time::Duration::ZERO;
            let start = std::time::Instant::now();
            for _ in 0..iterations {
                let t = std::time::Instant::now();
                renderer
                    .render_dmabuf_to_current_fb(frame, vw, vh, FitMode::Fit)
                    .expect("render");
                call += t.elapsed();
            }
            unsafe { finish() };
            let total = start.elapsed().as_secs_f64() * 1e3 / f64::from(iterations);
            let call = call.as_secs_f64() * 1e3 / f64::from(iterations);
            // Serialised: one frame's full latency (call + GPU done).
            let mut lat = std::time::Duration::ZERO;
            for _ in 0..iterations / 4 {
                let t = std::time::Instant::now();
                renderer
                    .render_dmabuf_to_current_fb(frame, vw, vh, FitMode::Fit)
                    .expect("render");
                unsafe { finish() };
                lat += t.elapsed();
            }
            let lat = lat.as_secs_f64() * 1e3 / f64::from(iterations / 4);
            // Paced at 60 Hz like vsync-driven playback: how long the
            // render call blocks the (UI / raster) thread.
            let period = std::time::Duration::from_micros(16_667);
            let mut paced = Vec::new();
            for _ in 0..iterations / 4 {
                let t = std::time::Instant::now();
                renderer
                    .render_dmabuf_to_current_fb(frame, vw, vh, FitMode::Fit)
                    .expect("render");
                let spent = t.elapsed();
                paced.push(spent.as_secs_f64() * 1e3);
                std::thread::sleep(period.saturating_sub(spent));
            }
            paced.sort_by(f64::total_cmp);
            let blocked = paced[paced.len() / 2];
            eprintln!(
                "BENCH {name:<24} {total:7.3} ms/frame ({:6.1} fps)  latency {lat:7.3} ms  call @60Hz {blocked:6.3} ms (burst {call:6.3})  peak {:?}",
                1e3 / total,
                renderer.dynamic_peak_nits()
            );
        }
        drop(guard);
    }

    // -----------------------------------------------------------------------
    // Dolby Vision Profile 5 (IPT-PQ-c2)
    // -----------------------------------------------------------------------

    #[test]
    fn dolby_vision_ipt_never_takes_external_oes() {
        use DmaBufImportPath::{ExternalOes, TwoPlaneTexture2D};
        let dv = ColorSpace::DolbyVisionIpt;
        // Even with ExternalOes cached (an earlier HDR10 stream) and offered.
        assert_eq!(
            import_order(Some(ExternalOes), true, true, dv),
            vec![TwoPlaneTexture2D]
        );
        assert_eq!(import_order(None, true, true, dv), vec![TwoPlaneTexture2D]);
        // No norm16 textures: no import at all rather than wrong colour.
        assert!(import_order(Some(ExternalOes), false, true, dv).is_empty());
        // Other colour spaces keep the cached path first and the fallback.
        for cs in [ColorSpace::Bt709, ColorSpace::Bt601, ColorSpace::Bt2020] {
            let order = import_order(Some(ExternalOes), true, true, cs);
            assert_eq!(order.first(), Some(&ExternalOes), "{cs:?}");
            assert!(order.contains(&TwoPlaneTexture2D), "{cs:?}");
            assert_eq!(import_order(None, false, true, cs), vec![ExternalOes]);
        }
        assert_eq!(color_space_mode(dv), 3);
        assert!(FRAGMENT_BODY.contains("const int CS_DV_IPT = 3;"));
        assert_eq!(
            effective_transfer(dv, TransferFunction::Sdr),
            TransferFunction::Pq
        );
    }

    /// Full-range P010 Dolby Vision IPT-PQ-c2 picture: `pick` gives the
    /// normalised (I, P, T) of a pixel, P and T centred on 0.
    fn dv_ipt_frame(size: (u32, u32), pick: impl Fn(u32, u32) -> [f64; 3]) -> VideoFrame {
        let mut frame = cpu_p010(size, (size.0 * 2, size.0 * 2), move |x, y| {
            let [i, p, t] = pick(x, y);
            let chroma = |v: f64| (512.0 + (v * 1023.0).round()).clamp(0.0, 1023.0) as u16;
            [
                (i * 1023.0).round().clamp(0.0, 1023.0) as u16,
                chroma(p),
                chroma(t),
            ]
        });
        frame.color_space = ColorSpace::DolbyVisionIpt;
        frame.transfer = TransferFunction::Pq;
        frame.color_range = crate::ColorRange::Full;
        frame
    }

    /// Base layer codes of the Dolby Vision reshaping test's patches.
    const DV_BL_PATCHES: [[u16; 3]; 6] = [
        [250, 512, 512],
        // Off the test RPU's luma pivots (400, 800): a sample right on one
        // takes either piece, as the GPU's division rounds.
        [410, 560, 480],
        [520, 450, 600],
        [450, 530, 500],
        [600, 512, 430],
        [350, 470, 540],
    ];

    #[test]
    fn dolby_vision_rpu_reshaping_matches_the_cpu_reshaping() {
        let Some(mut renderer) = headless() else {
            return;
        };
        renderer.set_settings(static_hdr());
        let rpu = crate::bitstream::dovi_rpu::RpuParser::new()
            .parse(&crate::bitstream::dovi_rpu::tests::p5_reshaping_nal())
            .expect("RPU");
        let reshape = std::sync::Arc::new(rpu.reshape());
        let patch_w = 40;
        let (w, h) = (patch_w * DV_BL_PATCHES.len() as u32, 40);
        let patch = move |x: u32| DV_BL_PATCHES[(x / patch_w) as usize];
        let base = |x: u32, _| patch(x);
        let mut with_rpu = cpu_p010((w, h), (w * 2, w * 2), base);
        with_rpu.color_space = ColorSpace::DolbyVisionIpt;
        with_rpu.transfer = TransferFunction::Pq;
        with_rpu.color_range = ColorRange::Full;
        // The frames without an RPU get the peak the RPU's L1 gives, so
        // all three take the same tone curve.
        with_rpu.hdr_metadata = super::super::tone_mapping_metadata(
            ColorSpace::DolbyVisionIpt,
            &HdrMetadata::default(),
            Some(&reshape),
        );
        assert!(with_rpu.hdr_metadata.max_cll.is_some());
        let without = with_rpu.clone();
        with_rpu.hdr_metadata = HdrMetadata::default();
        with_rpu.dovi = Some(std::sync::Arc::clone(&reshape));
        // The same picture reshaped on the CPU (DoviReshape::apply), drawn
        // without an RPU: the plain IPT path reads I = code / 1023 and
        // P, T = (code - 512) / 1023.
        let cpu = {
            let reshape = std::sync::Arc::clone(&reshape);
            move |x: u32, _| {
                let [i, p, t] = reshape.apply(patch(x).map(|c| f32::from(c) / 1023.0));
                let o = reshape.nonlinear_offset;
                let code =
                    |v: f32, zero: f32| (v * 1023.0 + zero).round().clamp(0.0, 1023.0) as u16;
                [
                    code(i - o[0], 0.0),
                    code(p - o[1], 512.0),
                    code(t - o[2], 512.0),
                ]
            }
        };
        let mut reshaped = cpu_p010((w, h), (w * 2, w * 2), cpu);
        reshaped.hdr_metadata = without.hdr_metadata;
        reshaped.color_space = ColorSpace::DolbyVisionIpt;
        reshaped.transfer = TransferFunction::Pq;
        reshaped.color_range = ColorRange::Full;
        let norm16 = renderer.cpu_p010_is_16bit();
        for path in [norm16, false] {
            renderer.cpu_p010_norm16 = path;
            let got = renderer
                .render_cpu_to_fbo(&with_rpu, w, h, FitMode::Stretch)
                .expect("DV render");
            let want = renderer
                .render_cpu_to_fbo(&reshaped, w, h, FitMode::Stretch)
                .expect("CPU-reshaped render");
            let plain = renderer
                .render_cpu_to_fbo(&without, w, h, FitMode::Stretch)
                .expect("DV render without RPU");
            let mut moved = 0.0f64;
            for k in 0..DV_BL_PATCHES.len() as u32 {
                let at = (k * patch_w + patch_w / 2, h / 2);
                let (g, r, p) = (
                    mean_px(&got, w, at, 9),
                    mean_px(&want, w, at, 9),
                    mean_px(&plain, w, at, 9),
                );
                eprintln!("patch {k}: RPU {g:?}, CPU-reshaped {r:?}, no RPU {p:?}");
                for c in 0..3 {
                    // Up to half a 10-bit code of rounding in the CPU twin.
                    assert!((g[c] - r[c]).abs() <= 2.0, "patch {k}: {g:?} vs {r:?}");
                    moved = moved.max((g[c] - p[c]).abs());
                }
            }
            assert!(moved >= 4.0, "the RPU changes the picture ({moved})");
        }
        // A frame without an RPU after one with it is drawn plainly again.
        let again = renderer
            .render_cpu_to_fbo(&without, w, h, FitMode::Stretch)
            .expect("DV render without RPU");
        let first = renderer
            .render_cpu_to_fbo(&without, w, h, FitMode::Stretch)
            .expect("DV render without RPU");
        assert_eq!(again, first);
    }

    /// I = 0.1 ..= 0.9 in nine vertical bars, P = T = 0.
    const DV_GREY_BARS: u32 = 9;

    fn dv_grey_level(bar: u32) -> f64 {
        f64::from(bar + 1) / 10.0
    }

    #[test]
    fn cpu_dolby_vision_ipt_greys_stay_neutral() {
        let Some(mut renderer) = headless() else {
            return;
        };
        renderer.set_settings(static_hdr());
        renderer.set_hdr_peak_nits(Some(10000.0));
        let (w, h) = (360, 40);
        let bar_w = w / DV_GREY_BARS;
        let dv = dv_ipt_frame((w, h), |x, _| [dv_grey_level((x / bar_w).min(8)), 0.0, 0.0]);
        // The HDR10 grey of the same PQ signal carries the same light.
        let hdr10 = cpu_p010((w, h), (w * 2, w * 2), |x, _| {
            let i = dv_grey_level((x / bar_w).min(8));
            [(64.0 + 876.0 * i).round() as u16, 512, 512]
        });
        let norm16 = renderer.cpu_p010_is_16bit();
        for path in [norm16, false] {
            renderer.cpu_p010_norm16 = path;
            let got = renderer
                .render_cpu_to_fbo(&dv, w, h, FitMode::Stretch)
                .expect("DV render");
            let reference = renderer
                .render_cpu_to_fbo(&hdr10, w, h, FitMode::Stretch)
                .expect("HDR10 render");
            let mut last = -1.0;
            for bar in 0..DV_GREY_BARS {
                let at = (bar * bar_w + bar_w / 2, h / 2);
                let p = mean_px(&got, w, at, 9);
                let want = mean_px(&reference, w, at, 9);
                eprintln!(
                    "DV I = {:.1} ({}-bit): {p:?}, HDR10 {want:?}",
                    dv_grey_level(bar),
                    if path { 16 } else { 8 }
                );
                assert!(
                    (p[0] - p[1]).abs() <= 1.0 && (p[1] - p[2]).abs() <= 1.0,
                    "I = {:.1} is tinted: {p:?}",
                    dv_grey_level(bar)
                );
                for c in 0..3 {
                    assert!(
                        (p[c] - want[c]).abs() <= 3.0,
                        "I = {:.1}: {p:?} vs HDR10 {want:?}",
                        dv_grey_level(bar)
                    );
                }
                assert!(p[1] > last, "brighter I is brighter");
                last = p[1];
            }
        }
    }

    #[test]
    fn cpu_dolby_vision_ipt_hues_hold() {
        let Some(mut renderer) = headless() else {
            return;
        };
        renderer.set_settings(static_hdr());
        let r = |ipt: [f64; 3]| {
            let nits = super::super::hdr_reference::dv_ipt_to_bt2020_nits(ipt);
            let lin = super::super::gamut::apply(&super::super::gamut::BT2020_TO_BT709, nits);
            let hr = super::super::hdr_reference::hue_deg(super::super::hdr_reference::oklab(
                lin.map(|v| v / 100.0),
                false,
            ));
            (lin, hr)
        };
        // (I, P, T), and the channel that must lead / trail.
        let patches: [([f64; 3], &str); 4] = [
            ([0.5, 0.08, 0.0], "+P red"),
            ([0.5, -0.08, 0.0], "-P green-cyan"),
            ([0.5, 0.0, 0.08], "+T yellow"),
            ([0.5, 0.0, -0.08], "-T blue"),
        ];
        let (w, h) = (160, 40);
        let frame = dv_ipt_frame((w, h), |x, _| patches[(x / 40).min(3) as usize].0);
        let pixels = renderer
            .render_cpu_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("DV render");
        for (k, (ipt, what)) in patches.iter().enumerate() {
            let p = mean_px(&pixels, w, (k as u32 * 40 + 20, h / 2), 9);
            let (lin, want_hue) = r(*ipt);
            let got_hue = super::super::hdr_reference::output_hue(p, false);
            eprintln!("DV {what}: {p:?} hue {got_hue:.0} (reference {want_hue:.0}, {lin:?})");
            let max = |c: [f64; 3]| (0..3).max_by(|&a, &b| c[a].total_cmp(&c[b])).unwrap();
            let min = |c: [f64; 3]| (0..3).min_by(|&a, &b| c[a].total_cmp(&c[b])).unwrap();
            match k {
                0 => assert_eq!(max(p), 0, "{what}: {p:?}"),
                1 => assert_eq!(min(p), 0, "{what}: {p:?}"),
                2 => assert_eq!(min(p), 2, "{what}: {p:?}"),
                _ => assert_eq!(max(p), 2, "{what}: {p:?}"),
            }
            assert_eq!(
                (max(p), min(p)),
                (max(lin), min(lin)),
                "{what}: {p:?} vs {lin:?}"
            );
            assert!(
                super::super::hdr_reference::hue_diff(got_hue, want_hue) < 12.0,
                "{what}: hue {got_hue} vs {want_hue}"
            );
        }
    }

    #[test]
    fn dolby_vision_ipt_dynamic_peak_reads_the_scene() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let size = (192, 108);
        let (w, h) = size;
        let pq = super::super::hdr_reference::nits_to_pq;
        let scene = |highlight: f64| {
            dv_ipt_frame(size, move |x, _| {
                [if x < w / 2 { pq(100.0) } else { pq(highlight) }, 0.0, 0.0]
            })
        };
        renderer.set_settings(VideoRenderSettings {
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        });
        for highlight in [250.0, 4000.0] {
            renderer.reset_dynamic_peak();
            let dv = renderer
                .render_cpu_to_fbo(&scene(highlight), w, h, FitMode::Stretch)
                .expect("DV render");
            let peak = renderer
                .dynamic_peak_nits()
                .expect("DV frames are analysed");
            renderer.reset_dynamic_peak();
            let hdr10 = renderer
                .render_cpu_to_fbo(&split_scene(size, highlight), w, h, FitMode::Stretch)
                .expect("HDR10 render");
            let hdr10_peak = renderer.dynamic_peak_nits().expect("measured");
            eprintln!("DV {highlight}-nit scene: peak {peak} (HDR10 {hdr10_peak})");
            assert!(
                (peak - hdr10_peak).abs() <= hdr10_peak * 0.03,
                "DV peak {peak} vs HDR10 {hdr10_peak}"
            );
            let (a, b) = (
                mean_px(&dv, w, (w / 4, h / 2), 9),
                mean_px(&hdr10, w, (w / 4, h / 2), 9),
            );
            assert!(
                (a[1] - b[1]).abs() <= 3.0,
                "100 nits: DV {a:?} vs HDR10 {b:?}"
            );
        }
        // Contrast recovery runs on the analysed grid too and keeps greys.
        renderer.set_settings(VideoRenderSettings::default());
        let pixels = renderer
            .render_cpu_to_fbo(&scene(4000.0), w, h, FitMode::Stretch)
            .expect("DV render with contrast recovery");
        let p = mean_px(&pixels, w, (w * 3 / 4, h / 2), 9);
        assert!(
            (p[0] - p[1]).abs() <= 1.0 && (p[1] - p[2]).abs() <= 1.0,
            "{p:?}"
        );
    }

    /// Zero-copy Dolby Vision: imported two-plane even when ExternalOes is
    /// the cached P010 path, and a neutral IPT grey stays neutral.
    #[test]
    fn dolby_vision_ipt_dmabuf_bypasses_external_oes() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (640, 360);
        let export = match probe_vaapi_dmabuf_with(PixelFormat::P010, display.0, display.1) {
            Ok(e) => e,
            Err(e) => return skip(&format!("no VA-API P010 DMA-BUF export: {e}")),
        };
        let grey = [512, 512, 512];
        let painted = Mapping::new(&export)
            .map(|mut map| {
                paint(&mut map, &export, 2, |_, y| {
                    if y >= display.1 {
                        PADDING
                    } else {
                        grey
                    }
                })
            })
            .unwrap_or(false);
        let mut frame = zero_copy_frame(
            export,
            display,
            PixelFormat::P010,
            ColorSpace::DolbyVisionIpt,
            TransferFunction::Pq,
        );
        frame.color_range = crate::ColorRange::Full;
        renderer.p010_path = Some(DmaBufImportPath::ExternalOes);
        let (w, h) = (320, 180);
        let result = renderer.render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch);
        if !renderer.info().has_r16_norm {
            assert!(
                result.is_err(),
                "no two-plane P010: refused, not drawn via OES"
            );
            return skip("no GL_EXT_texture_norm16");
        }
        let pixels = result.expect("DV zero-copy render");
        assert_eq!(
            renderer.import_path(PixelFormat::P010),
            Some(DmaBufImportPath::TwoPlaneTexture2D)
        );
        assert_eq!(renderer.live_egl_images(), 0);
        if painted {
            let p = mean_px(&pixels, w, (w / 2, h / 2), 9);
            eprintln!("DV zero-copy I = 0.5 grey: {p:?}");
            assert!(p[1] > 40.0, "{p:?}");
            assert!(
                (p[0] - p[1]).abs() <= 1.0 && (p[1] - p[2]).abs() <= 1.0,
                "{p:?}"
            );
        }
    }

    // Out-of-domain shader math: on the PowerVR TV, 4K HDR10 showed
    // full-scale red / green / white dots along hard edges and highlights.

    /// Integer hash for the worst-case pictures' noise.
    fn hash3(x: u32, y: u32, salt: u32) -> u32 {
        let mut h = x.wrapping_mul(0x9E37_79B1)
            ^ y.wrapping_mul(0x85EB_CA77)
            ^ salt.wrapping_mul(0xC2B2_AE3D);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        h = h.wrapping_mul(0x297A_2D39);
        h ^ (h >> 15)
    }

    /// Worst-case HDR10 picture of `size` as 10-bit [Y', Cb, Cr] codes, in
    /// four vertical bands: (0) random codes over all of 0..=1023 between
    /// flat full-scale blocks; (1) hard 0 / 1023 luma edges 1 to 8 pixels
    /// apart, under neutral chroma (top half: a coloured dot there is an
    /// outlier) and opposite full-scale chroma (bottom half); (2) 24-pixel
    /// blocks of the codes limited range leaves out (below 64, above
    /// 940 / 960) next to legal ones; (3) 10000-nit text on black above
    /// saturated BT.2020 colour up to 4000 nits.
    fn worst_case_codes(size: (u32, u32)) -> impl Fn(u32, u32) -> [u16; 3] {
        const Y: [u16; 9] = [0, 8, 63, 64, 512, 940, 941, 1000, 1023];
        const C: [u16; 9] = [0, 32, 63, 64, 512, 960, 961, 1000, 1023];
        let (w, h) = size;
        let white = pq_grey(10000.0);
        let black = [64, 512, 512];
        move |x, y| {
            let pick =
                |list: &[u16; 9], salt: u32| list[(hash3(x / 24, y / 24, salt) % 9) as usize];
            match x * 4 / w {
                0 if (x / 64 + y / 64) % 3 == 0 => {
                    let i = (x / 64 + 3 * (y / 64)) as usize;
                    [
                        [0, 1023][i % 2],
                        [0, 512, 1023][i % 3],
                        [1023, 0, 512][(i / 2) % 3],
                    ]
                }
                0 => [0, 1, 2].map(|salt| (hash3(x, y, salt) % 1024) as u16),
                1 => {
                    let run = 1 + (y / 32) % 8;
                    let on = if (y / 16) % 2 == 0 {
                        (x / run) % 2 == 0
                    } else {
                        (y / run) % 2 == 0
                    };
                    let luma = if on { 1023 } else { 0 };
                    if y < h / 2 {
                        [luma, 512, 512]
                    } else {
                        [
                            luma,
                            [0, 1023][(x / 8 % 2) as usize],
                            [1023, 0][(y / 8 % 2) as usize],
                        ]
                    }
                }
                2 => [pick(&Y, 3), pick(&C, 4), pick(&C, 5)],
                _ if y < h / 2 => {
                    let glyph = (x / 3) % 5 < 3 && (y / 4) % 6 < 4 && (y / 48) % 2 == 0;
                    if glyph {
                        white
                    } else {
                        black
                    }
                }
                _ => {
                    // 4x4 blocks (pq_codes is slow in debug builds).
                    let (x, y) = (x & !3, y & !3);
                    let t = f64::from(x % (w / 4)) / f64::from(w / 4);
                    let nits = 4000.0 * f64::from(y.saturating_sub(h / 2)) / f64::from(h / 2);
                    let primary = (x / 16) % 3;
                    let mut rgb = [nits * 0.002; 3];
                    rgb[primary as usize] = nits * (0.5 + 0.5 * t);
                    pq_codes(rgb)
                }
            }
        }
    }

    /// A `size` colour texture of `internal` format bound as the draw
    /// framebuffer: (fbo, texture), or None when GL cannot render to it.
    fn color_target(
        renderer: &EglDmaBufRenderer,
        (w, h): (u32, u32),
        internal: GLint,
        ty: GLenum,
    ) -> Option<(GLuint, GLuint)> {
        let gl = renderer.gl;
        let (mut fbo, mut tex) = (0, 0);
        unsafe {
            (gl.gen_textures)(1, &mut tex);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                internal,
                w as GLsizei,
                h as GLsizei,
                0,
                GL_RGBA,
                ty,
                std::ptr::null(),
            );
            (gl.gen_framebuffers)(1, &mut fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                tex,
                0,
            );
            let complete = (gl.check_framebuffer_status)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
            if gl.check("colour target").is_err() || !complete {
                (gl.delete_framebuffers)(1, &fbo);
                (gl.delete_textures)(1, &tex);
                return None;
            }
        }
        Some((fbo, tex))
    }

    /// Reads `fbo` back as `n` values of `T` (`format` / `ty` as for
    /// glReadPixels; row 0 = picture bottom).
    fn read_back<T: Copy + Default>(
        renderer: &EglDmaBufRenderer,
        fbo: GLuint,
        (w, h): (u32, u32),
        n: usize,
        ty: GLenum,
    ) -> Vec<T> {
        let gl = renderer.gl;
        let mut out = vec![T::default(); n];
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.pixel_storei)(GL_PACK_ALIGNMENT, 4);
            (gl.read_pixels)(
                0,
                0,
                w as GLsizei,
                h as GLsizei,
                GL_RGBA,
                ty,
                out.as_mut_ptr().cast(),
            );
        }
        gl.check("readback").expect("readback");
        out
    }

    const GL_RGBA32F: GLint = 0x8814;
    const GL_RGB10_A2: GLint = 0x8059;
    const GL_UNSIGNED_INT_2_10_10_10_REV: GLenum = 0x8368;

    /// GLSL that swaps pow, sqrt and tanh for the naive forms GLSL allows
    /// a driver to use (exp2(y * log2(x)), x * inversesqrt(x), the
    /// exponential formula with no overflow guard), as on PowerVR: Mesa's
    /// own builtins forgive what these do not.
    const NAIVE_BUILTINS: &str = "#define pow(x, y) exp2((y) * log2(x))\n\
        #define sqrt(x) ((x) * inversesqrt(x))\n\
        #define tanh(x) ((exp(2.0 * (x)) - 1.0) / (exp(2.0 * (x)) + 1.0))\n";

    /// Programs this thread builds while `f` runs get `prelude` between
    /// their header and the shader body.
    fn with_prelude<R>(prelude: &str, f: impl FnOnce() -> R) -> R {
        TEST_FRAGMENT_PRELUDE.with(|p| *p.borrow_mut() = prelude.to_owned());
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        TEST_FRAGMENT_PRELUDE.with(|p| p.borrow_mut().clear());
        out.unwrap_or_else(|e| std::panic::resume_unwind(e))
    }

    /// The worst-case picture as every kind of frame the shader decodes.
    fn worst_case_frames(size: (u32, u32)) -> Vec<(&'static str, VideoFrame)> {
        let (w, h) = size;
        let codes = worst_case_codes(size);
        let pq = cpu_p010(size, (w * 2, w * 2), &codes);
        let mut full_pq = pq.clone();
        full_pq.color_range = crate::ColorRange::Full;
        let mut hlg = pq.clone();
        hlg.transfer = TransferFunction::Hlg;
        let mut sdr2020 = pq.clone();
        sdr2020.transfer = TransferFunction::Sdr;
        let mut sdr709 = sdr2020.clone();
        sdr709.color_space = ColorSpace::Bt709;
        let dv = dv_ipt_frame(size, |x, y| {
            let [i, p, t] = codes(x, y).map(f64::from);
            [i / 1023.0, (p - 512.0) / 1023.0, (t - 512.0) / 1023.0]
        });
        let nv12 = cpu_nv12(size, (w, w), |x, y| codes(x, y).map(|c| c >> 2));
        let mut nv12_full = nv12.clone();
        nv12_full.color_range = crate::ColorRange::Full;
        let mut rgba_plane = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let [a, b, c] = codes(x, y).map(|v| (v >> 2) as u8);
                rgba_plane.extend_from_slice(&[a, b, c, 255]);
            }
        }
        let rgba = VideoFrame {
            format: PixelFormat::Rgba8,
            dovi: None,
            y_plane: rgba_plane,
            y_stride: w * 4,
            uv_plane: Vec::new(),
            uv_stride: 0,
            ..nv12.clone()
        };
        vec![
            ("PQ", pq),
            ("PQ full range", full_pq),
            ("HLG", hlg),
            ("SDR BT.2020", sdr2020),
            ("SDR BT.709 10-bit", sdr709),
            ("DV IPT", dv),
            ("NV12", nv12),
            ("NV12 full range", nv12_full),
            ("RGBA", rgba),
        ]
    }

    /// Settings that reach every stage: each tone curve, both gamut
    /// mappings and targets, contrast recovery, bicubic, sharpening and
    /// debanding at full strength, extreme picture controls. Static peak:
    /// the dynamic one steps in 1 / 255 PQ, too coarse for comparing
    /// builtin implementations.
    fn worst_case_settings() -> Vec<(&'static str, VideoRenderSettings)> {
        let base = VideoRenderSettings {
            sharpness: 1.0,
            deband: 1.0,
            high_quality_scaling: true,
            dynamic_peak: false,
            contrast_recovery: 0.0,
            ..VideoRenderSettings::default()
        };
        vec![
            (
                "passthrough",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Passthrough,
                    ..base
                },
            ),
            (
                "spline oklab",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Spline,
                    perceptual_gamut: true,
                    contrast_recovery: 1.0,
                    ..base
                },
            ),
            (
                "bt2390 p3",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Bt2390,
                    output_gamut: OutputGamut::DisplayP3,
                    hdr_target_nits: 80.0,
                    ..base
                },
            ),
            (
                "hable clip",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Hable,
                    perceptual_gamut: false,
                    contrast_recovery: 1.0,
                    ..base
                },
            ),
            (
                "reinhard, controls up",
                VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Reinhard,
                    brightness: 0.5,
                    contrast: 2.0,
                    saturation: 2.0,
                    gamma: 0.5,
                    ..base
                },
            ),
            (
                "controls down",
                VideoRenderSettings {
                    brightness: -0.5,
                    contrast: 0.2,
                    saturation: 0.0,
                    gamma: 2.0,
                    output_gamut: OutputGamut::DisplayP3,
                    ..base
                },
            ),
        ]
    }

    /// Draws each worst-case frame with each setting, upscaled (bicubic)
    /// and downscaled, into an RGBA32F target with no dither: the values
    /// the shader wrote, unquantised. Returns them per draw, or None
    /// without float render targets.
    fn worst_case_float_draws(
        src: (u32, u32),
        sizes: &[(u32, u32)],
    ) -> Option<Vec<(String, Vec<f32>)>> {
        let mut renderer = headless()?;
        renderer.set_output_depth(16);
        let gl = renderer.gl;
        let _current = renderer.bind_owned().expect("current");
        let mut draws = Vec::new();
        for &size in sizes {
            let Some((fbo, tex)) = color_target(&renderer, size, GL_RGBA32F, GL_FLOAT) else {
                skip("no RGBA32F render target");
                return None;
            };
            for (frame_name, frame) in worst_case_frames(src) {
                for (settings_name, s) in worst_case_settings() {
                    renderer.set_settings(s);
                    renderer.reset_dynamic_peak();
                    unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
                    renderer
                        .render_cpu_to_current_fb(&frame, size.0, size.1, FitMode::Stretch)
                        .expect("float target draw");
                    let n = (size.0 * size.1 * 4) as usize;
                    let what = format!("{frame_name} / {settings_name} at {}x{}", size.0, size.1);
                    draws.push((what, read_back::<f32>(&renderer, fbo, size, n, GL_FLOAT)));
                }
            }
            unsafe {
                (gl.delete_framebuffers)(1, &fbo);
                (gl.delete_textures)(1, &tex);
            }
        }
        Some(draws)
    }

    #[track_caller]
    fn assert_finite_unit(what: &str, values: &[f32]) {
        for (i, px) in values.chunks_exact(4).enumerate() {
            assert!(
                px[..3]
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && px[3] == 1.0,
                "{what}: pixel {i} is {px:?}"
            );
        }
    }

    /// The worst-case picture through every frame kind, shader stage and
    /// scaling direction writes only finite colour in [0, 1] (a float
    /// target keeps what the shader wrote), with the GL's own builtins
    /// and with the naive ones some GPUs use, which also draw the same
    /// picture: the guards hold where the driver does not forgive.
    #[test]
    fn worst_case_pictures_stay_finite_with_any_builtins() {
        let src = (480, 270);
        let sizes = [(640, 360), (240, 136)];
        let Some(own) = worst_case_float_draws(src, &sizes) else {
            return;
        };
        let naive = with_prelude(NAIVE_BUILTINS, || worst_case_float_draws(src, &sizes))
            .expect("the naive-builtin programs build");
        assert_eq!(own.len(), naive.len());
        let mut worst_seen = 0.0f32;
        for ((what, a), (_, b)) in own.iter().zip(&naive) {
            assert_finite_unit(what, a);
            assert_finite_unit(&format!("{what} (naive builtins)"), b);
            let (worst, at) = a
                .iter()
                .zip(b)
                .enumerate()
                .map(|(i, (x, y))| ((x - y).abs(), i))
                .fold((0.0f32, 0), |m, d| if d.0 > m.0 { d } else { m });
            assert!(
                worst <= 0.02,
                "{what}: naive builtins move value {at} ({} vs {}) by {worst}",
                a[at],
                b[at]
            );
            worst_seen = worst_seen.max(worst);
        }
        eprintln!(
            "{} draws finite; naive builtins differ by at most {worst_seen}",
            own.len()
        );
    }

    /// A NaN anywhere in the colour pipeline reaches the surface as black,
    /// never as whatever the GPU makes of a NaN (every pow returns NaN
    /// here): the scrub is not folded away by the compiler.
    #[test]
    fn nan_in_the_pipeline_is_scrubbed_to_black() {
        let src = (480, 270);
        let sizes = [(320, 180)];
        let Some(draws) = with_prelude(
            "#define pow(x, y) ((x) * uintBitsToFloat(0x7fc00000u))\n",
            || worst_case_float_draws(src, &sizes),
        ) else {
            return;
        };
        for (what, values) in &draws {
            assert_finite_unit(what, values);
            // PQ and HLG tone mapping take pow on every pixel.
            if (what.starts_with("PQ /") || what.starts_with("HLG /"))
                && !what.contains("passthrough")
            {
                let lit = values
                    .chunks_exact(4)
                    .filter(|p| p[..3].iter().any(|&v| v > 0.0))
                    .count();
                assert_eq!(lit, 0, "{what}: {lit} pixels kept colour from NaN");
            }
        }
    }

    /// Min / max of `plane` (`pw` x `ph`, row-major) over the texels a
    /// bilinear tap of each pixel of a `w` x `h` stretched draw can reach
    /// (one spare texel each way), rows from the picture top. `shift_x`:
    /// the tap's offset in texels (4:2:0 chroma siting).
    fn footprint_bounds(
        plane: &[u16],
        (pw, ph): (u32, u32),
        (w, h): (u32, u32),
        shift_x: f64,
    ) -> Vec<(u16, u16)> {
        let span = |o: u32, n: u32, size: u32, shift: f64| {
            let p = (f64::from(o) + 0.5) / f64::from(n) * f64::from(size) + shift - 0.5;
            let f = p.floor() as i64;
            let last = i64::from(size) - 1;
            (
                (f - 1).clamp(0, last) as usize,
                (f + 2).clamp(0, last) as usize,
            )
        };
        let (pw_, w_) = (pw as usize, w as usize);
        let cols: Vec<(usize, usize)> = (0..w).map(|ox| span(ox, w, pw, shift_x)).collect();
        let mut rows = vec![(u16::MAX, 0u16); ph as usize * w_];
        for r in 0..ph as usize {
            let row = &plane[r * pw_..(r + 1) * pw_];
            for (ox, &(a, b)) in cols.iter().enumerate() {
                let (mut lo, mut hi) = (u16::MAX, 0);
                for &v in &row[a..=b] {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                rows[r * w_ + ox] = (lo, hi);
            }
        }
        let mut out = vec![(u16::MAX, 0u16); w_ * h as usize];
        for oy in 0..h {
            let (a, b) = span(oy, h, ph, 0.0);
            let dst = &mut out[oy as usize * w_..(oy as usize + 1) * w_];
            for r in a..=b {
                for (d, &(l, u)) in dst.iter_mut().zip(&rows[r * w_..(r + 1) * w_]) {
                    *d = (d.0.min(l), d.1.max(u));
                }
            }
        }
        out
    }

    /// Per output pixel of a stretched draw of a limited-range BT.2020
    /// picture: the Y', Cb and Cr code bounds of its bilinear footprints.
    struct FootprintBounds {
        out: (u32, u32),
        y: Vec<(u16, u16)>,
        cb: Vec<(u16, u16)>,
        cr: Vec<(u16, u16)>,
    }

    impl FootprintBounds {
        /// `codes`: the picture's [Y', Cb, Cr], `src` wide and high, row-major.
        fn new(codes: &[[u16; 3]], src: (u32, u32), out: (u32, u32)) -> Self {
            let (sw, sh) = src;
            let (cw, ch) = (sw / 2, sh / 2);
            let luma: Vec<u16> = codes.iter().map(|c| c[0]).collect();
            let chroma = |i: usize| -> Vec<u16> {
                (0..ch)
                    .flat_map(|y| (0..cw).map(move |x| (y * 2 * sw + x * 2) as usize))
                    .map(|at| codes[at][i])
                    .collect()
            };
            Self {
                out,
                y: footprint_bounds(&luma, src, out, 0.0),
                cb: footprint_bounds(&chroma(1), (cw, ch), out, 0.25),
                cr: footprint_bounds(&chroma(2), (cw, ch), out, 0.25),
            }
        }
    }

    /// Worst excess (in 10-bit codes) of a passthrough render (10-bit
    /// R'G'B' per pixel, row 0 = picture bottom) over the clamped interval
    /// reference: per pixel, the Y', Cb and Cr bounds of its bilinear
    /// footprints give each channel's interval, clamped to [0, 1], and the
    /// intervals of R' - G' and B' - G' (zero over neutral chroma, so a
    /// coloured dot on a grey edge stands out); the output must lie
    /// inside. Checks output `rows` (from the picture top); returns (worst
    /// excess, values over `tol`, where).
    fn passthrough_outliers(
        rendered: &[[i32; 3]],
        bounds: &FootprintBounds,
        rows: std::ops::Range<u32>,
        tol: f64,
    ) -> (f64, usize, String) {
        let (yb, cbb, crb) = (&bounds.y, &bounds.cb, &bounds.cr);
        let (w, h) = bounds.out;
        let (mut worst, mut count, mut at) = (0.0f64, 0usize, String::new());
        for oy in rows {
            for ox in 0..w {
                let i = (oy * w + ox) as usize;
                let y = (
                    (f64::from(yb[i].0) - 64.0) / 876.0,
                    (f64::from(yb[i].1) - 64.0) / 876.0,
                );
                let cb = (
                    (f64::from(cbb[i].0) - 512.0) / 896.0,
                    (f64::from(cbb[i].1) - 512.0) / 896.0,
                );
                let cr = (
                    (f64::from(crb[i].0) - 512.0) / 896.0,
                    (f64::from(crb[i].1) - 512.0) / 896.0,
                );
                let r = (y.0 + 1.4746 * cr.0, y.1 + 1.4746 * cr.1);
                let g = (
                    y.0 - 0.164553 * cb.1 - 0.571353 * cr.1,
                    y.1 - 0.164553 * cb.0 - 0.571353 * cr.0,
                );
                let b = (y.0 + 1.8814 * cb.0, y.1 + 1.8814 * cb.1);
                let rg = (
                    0.164553 * cb.0 + 2.045953 * cr.0,
                    0.164553 * cb.1 + 2.045953 * cr.1,
                );
                let bg = (
                    2.045953 * cb.0 + 0.571353 * cr.0,
                    2.045953 * cb.1 + 0.571353 * cr.1,
                );
                let unit = |(lo, hi): (f64, f64)| {
                    (lo.clamp(0.0, 1.0) * 1023.0, hi.clamp(0.0, 1.0) * 1023.0)
                };
                let diff = |(lo, hi): (f64, f64)| (lo.min(0.0) * 1023.0, hi.max(0.0) * 1023.0);
                let px = rendered[((h - 1 - oy) * w + ox) as usize].map(f64::from);
                let checks = [
                    ("R", px[0], unit(r)),
                    ("G", px[1], unit(g)),
                    ("B", px[2], unit(b)),
                    ("R-G", px[0] - px[1], diff(rg)),
                    ("B-G", px[2] - px[1], diff(bg)),
                ];
                for (name, v, (lo, hi)) in checks {
                    let excess = (lo - v).max(v - hi);
                    if excess > tol {
                        count += 1;
                    }
                    if excess > worst {
                        worst = excess;
                        at = format!(
                            "{name} {v} outside [{lo:.1}, {hi:.1}] at ({ox}, {oy}), output {px:?}"
                        );
                    }
                }
            }
        }
        (worst, count, at)
    }

    /// The owner's TV case: a 4K worst-case HDR10 picture drawn into a
    /// 1080p RGB10_A2 target in PQ passthrough (HDR output) with bicubic
    /// scaling on, through every path this GL has (CPU R16 and byte-split
    /// planes, zero-copy two-plane DMA-BUF): no pixel leaves the clamped
    /// interval reference of its footprint, so no speckle at any edge.
    #[test]
    fn pq_passthrough_4k_has_no_outliers() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let src = (3840u32, 2160u32);
        let out = (1920u32, 1080u32);
        let table: Vec<[u16; 3]> = {
            let codes = worst_case_codes(src);
            (0..src.1)
                .flat_map(|y| (0..src.0).map(move |x| (x, y)))
                .map(|(x, y)| codes(x, y))
                .collect()
        };
        let codes = |x: u32, y: u32| table[(y * src.0 + x) as usize];
        let frame = cpu_p010(src, (src.0 * 2, src.0 * 2), codes);
        let bounds = FootprintBounds::new(&table, src, out);
        renderer.set_settings(VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            high_quality_scaling: true,
            ..VideoRenderSettings::default()
        });
        let gl = renderer.gl;
        let _current = renderer.bind_owned().expect("current");
        let Some((fbo, tex)) =
            color_target(&renderer, out, GL_RGB10_A2, GL_UNSIGNED_INT_2_10_10_10_REV)
        else {
            return skip("no RGB10_A2 render target");
        };
        let n = (out.0 * out.1) as usize;
        let read = |r: &EglDmaBufRenderer| -> Vec<[i32; 3]> {
            read_back::<u32>(r, fbo, out, n, GL_UNSIGNED_INT_2_10_10_10_REV)
                .iter()
                .map(|v| [0, 10, 20].map(|shift| ((v >> shift) & 0x3ff) as i32))
                .collect()
        };
        let has_norm16 = renderer.cpu_p010_is_16bit();
        // Byte-split planes are filtered in the shader on joined 16-bit
        // texels (VEYLO_BYTE_SPLIT): no more slack than R16.
        let mut paths = vec![(false, 3.0)];
        if has_norm16 {
            paths.insert(0, (true, 3.0));
        }
        for (norm16, tol) in paths {
            renderer.cpu_p010_norm16 = norm16;
            renderer.last_upload = None;
            unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
            renderer
                .render_cpu_to_current_fb(&frame, out.0, out.1, FitMode::Stretch)
                .expect("10-bit draw");
            assert_eq!(renderer.output_depth(), 10);
            let rendered = read(&renderer);
            let (worst, count, at) = passthrough_outliers(&rendered, &bounds, 0..out.1, tol);
            let what = if norm16 {
                "R16 planes"
            } else {
                "byte-split planes"
            };
            // The check sees a speckle: a red dot on a grey edge (band 1,
            // top half), as the TV showed.
            let mut speckled = rendered;
            speckled[((out.1 - 1 - 100) * out.0 + out.0 * 3 / 8) as usize] = [1023, 0, 0];
            assert!(
                passthrough_outliers(&speckled, &bounds, 100..101, tol).1 > 0,
                "{what}: planted speckle missed"
            );
            eprintln!("{what}: worst excess {worst:.2} codes");
            assert_eq!(
                count, 0,
                "{what}: {count} outliers, worst {worst:.1} codes: {at}"
            );
        }
        renderer.cpu_p010_norm16 = has_norm16;
        if let Some((export, _gbm)) = gbm_p010_export(src.0, src.1) {
            let painted = Mapping::new(&export)
                .map(|mut map| paint(&mut map, &export, 2, codes))
                .unwrap_or(false);
            if painted {
                let zero_copy = zero_copy_frame(
                    export,
                    src,
                    PixelFormat::P010,
                    ColorSpace::Bt2020,
                    TransferFunction::Pq,
                );
                unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
                match renderer.render_dmabuf_to_current_fb(
                    &zero_copy,
                    out.0,
                    out.1,
                    FitMode::Stretch,
                ) {
                    Ok(())
                        if renderer.import_path(PixelFormat::P010)
                            != Some(DmaBufImportPath::ExternalOes) =>
                    {
                        let (worst, count, at) =
                            passthrough_outliers(&read(&renderer), &bounds, 0..out.1, 3.0);
                        eprintln!("zero-copy planes: worst excess {worst:.2} codes");
                        assert_eq!(
                            count, 0,
                            "zero-copy: {count} outliers, worst {worst:.1} codes: {at}"
                        );
                    }
                    Ok(()) => {
                        eprintln!("zero-copy drew through the driver's conversion: not checked")
                    }
                    Err(e) => eprintln!("zero-copy P010 import failed: {e}"),
                }
            }
        }
        unsafe {
            (gl.delete_framebuffers)(1, &fbo);
            (gl.delete_textures)(1, &tex);
        }
    }

    /// Exact PQ-passthrough output (10-bit R'G'B' codes, rows from the
    /// picture top) of a stretched `out` draw of a limited-range BT.2020
    /// P010 picture (`table`: [Y', Cb, Cr] codes, `src` row-major), sampled
    /// as the planes path does in f64: bilinear (Catmull-Rom luma when
    /// `bicubic`), clamp to edge, chroma a quarter chroma texel right.
    fn passthrough_reference(
        table: &[[u16; 3]],
        src: (u32, u32),
        out: (u32, u32),
        bicubic: bool,
    ) -> Vec<[f64; 3]> {
        let (sw, sh) = (src.0 as usize, src.1 as usize);
        let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
        let luma = |x: i64, y: i64| {
            let (x, y) = (
                x.clamp(0, sw as i64 - 1) as usize,
                y.clamp(0, sh as i64 - 1) as usize,
            );
            f64::from(table[y * sw + x][0])
        };
        let chroma = |x: i64, y: i64, i: usize| {
            let (x, y) = (
                x.clamp(0, cw as i64 - 1) as usize,
                y.clamp(0, ch as i64 - 1) as usize,
            );
            f64::from(table[2 * y * sw + 2 * x][i])
        };
        // Texel index and fraction of a tap at `uv` on a `size` axis.
        let cell = |uv: f64, size: usize| {
            let pos = uv * size as f64 - 0.5;
            (pos.floor() as i64, pos - pos.floor())
        };
        let cubic = |f: f64| {
            [
                f * (-0.5 + f * (1.0 - 0.5 * f)),
                1.0 + f * f * (-2.5 + 1.5 * f),
                f * (0.5 + f * (2.0 - 1.5 * f)),
                f * f * (-0.5 + 0.5 * f),
            ]
        };
        let mut rgb = Vec::with_capacity((out.0 * out.1) as usize);
        for oy in 0..out.1 {
            let v = (f64::from(oy) + 0.5) / f64::from(out.1);
            for ox in 0..out.0 {
                let u = (f64::from(ox) + 0.5) / f64::from(out.0);
                let ((lx, fx), (ly, fy)) = (cell(u, sw), cell(v, sh));
                let y = if bicubic {
                    let (wx, wy) = (cubic(fx), cubic(fy));
                    let mut sum = 0.0;
                    for (j, wj) in wy.iter().enumerate() {
                        for (i, wi) in wx.iter().enumerate() {
                            sum += wi * wj * luma(lx - 1 + i as i64, ly - 1 + j as i64);
                        }
                    }
                    sum
                } else {
                    let row = |y| luma(lx, y) * (1.0 - fx) + luma(lx + 1, y) * fx;
                    row(ly) * (1.0 - fy) + row(ly + 1) * fy
                };
                let cu = (u + 0.25 / cw as f64).clamp(0.5 / cw as f64, 1.0 - 0.5 / cw as f64);
                let ((cx, gx), (cy, gy)) = (cell(cu, cw), cell(v, ch));
                let c = |i| {
                    let row = |y| chroma(cx, y, i) * (1.0 - gx) + chroma(cx + 1, y, i) * gx;
                    (row(cy) * (1.0 - gy) + row(cy + 1) * gy - 512.0) / 896.0
                };
                let (cb, cr) = (c(1), c(2));
                let y = (y.clamp(0.0, 65535.0 / 64.0) - 64.0) / 876.0;
                let unit = |v: f64| v.clamp(0.0, 1.0) * 1023.0;
                rgb.push([
                    unit(y + 1.4746 * cr),
                    unit(y - 0.164553 * cb - 0.571353 * cr),
                    unit(y + 1.8814 * cb),
                ]);
            }
        }
        rgb
    }

    /// Byte-split P010 (no `GL_EXT_texture_norm16`, e.g. PowerVR) filters
    /// in the shader on joined 16-bit texels, so the hardware's filtering
    /// precision no longer matters: the worst-case picture (hard
    /// 0 <-> 1023 edges, random codes, saturated chroma) in PQ passthrough
    /// into a float target, 4K -> 1080p, 1:1, enlarged and shrunk by odd
    /// ratios, bilinear and bicubic, stays within one 10-bit code of the
    /// exact result, and of the R16 / RG16 draw wherever the hardware
    /// filters R16 exactly.
    #[test]
    fn byte_split_matches_norm16_on_worst_case_pictures() {
        let Some(mut renderer) = headless() else {
            return;
        };
        if !renderer.cpu_p010_is_16bit() {
            return skip("no 16-bit textures to compare the byte-split P010 with");
        }
        renderer.set_output_depth(16);
        let gl = renderer.gl;
        let _current = renderer.bind_owned().expect("current");
        let cases = [
            ((3840, 2160), (1920, 1080)),
            ((480, 270), (480, 270)),
            ((480, 270), (1280, 720)),
            ((480, 270), (1111, 625)),
            ((480, 270), (331, 187)),
        ];
        for (src, out) in cases {
            // Every bilinear weight of these is a multiple of 1/16, which
            // the hardware filters R16 with exactly (odd ratios and the
            // 9-tap bicubic's shared taps it rounds to its subtexel grid:
            // several codes at a 0 <-> 1023 edge).
            let dyadic = matches!(
                (src, out),
                ((3840, 2160), _) | (_, (480, 270)) | (_, (1280, 720))
            );
            let table: Vec<[u16; 3]> = {
                let codes = worst_case_codes(src);
                (0..src.1)
                    .flat_map(|y| (0..src.0).map(move |x| (x, y)))
                    .map(|(x, y)| codes(x, y))
                    .collect()
            };
            let frame = cpu_p010(src, (src.0 * 2, src.0 * 2), |x, y| {
                table[(y * src.0 + x) as usize]
            });
            let Some((fbo, tex)) = color_target(&renderer, out, GL_RGBA32F, GL_FLOAT) else {
                return skip("no RGBA32F render target");
            };
            let n = (out.0 * out.1 * 4) as usize;
            let enlarged = out.0 > src.0 || out.1 > src.1;
            for hq in [false, true] {
                renderer.set_settings(VideoRenderSettings {
                    hdr_tone_map: HdrToneMapMode::Passthrough,
                    high_quality_scaling: hq,
                    ..VideoRenderSettings::default()
                });
                let exact = passthrough_reference(&table, src, out, hq && enlarged);
                let mut draws = Vec::new();
                for norm16 in [true, false] {
                    renderer.cpu_p010_norm16 = norm16;
                    unsafe { (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
                    renderer
                        .render_cpu_to_current_fb(&frame, out.0, out.1, FitMode::Stretch)
                        .expect("P010 draw");
                    assert_eq!(renderer.cpu_p010_is_16bit(), norm16, "no fallback");
                    let values = read_back::<f32>(&renderer, fbo, out, n, GL_FLOAT);
                    // Rows from the picture top, as the reference.
                    let rows: Vec<[f64; 3]> = (0..out.1)
                        .flat_map(|oy| {
                            (0..out.0).map(move |ox| ((out.1 - 1 - oy) * out.0 + ox) as usize)
                        })
                        .map(|i| [0, 1, 2].map(|c| f64::from(values[i * 4 + c]) * 1023.0))
                        .collect();
                    draws.push(rows);
                }
                // Worst channel difference (codes), where, and how many over 1.
                let compare = |a: &[[f64; 3]], b: &[[f64; 3]]| {
                    let (mut worst, mut at, mut over) = (0.0f64, 0usize, 0usize);
                    for (i, (p, q)) in a.iter().zip(b).enumerate() {
                        for c in 0..3 {
                            let d = (p[c] - q[c]).abs();
                            over += usize::from(d > 1.0);
                            if d > worst {
                                (worst, at) = (d, i);
                            }
                        }
                    }
                    (worst, (at as u32 % out.0, at as u32 / out.0), over)
                };
                let what = format!(
                    "{}x{} -> {}x{}, high quality {hq}",
                    src.0, src.1, out.0, out.1
                );
                let r16 = compare(&draws[0], &exact);
                let split = compare(&draws[1], &exact);
                let between = compare(&draws[0], &draws[1]);
                eprintln!(
                    "{what}: vs exact R16 {:.3} ({} over 1), byte-split {:.3} ({} over 1); byte-split vs R16 {:.3} ({} over 1)",
                    r16.0, r16.2, split.0, split.2, between.0, between.2
                );
                assert!(
                    split.0 <= 1.0,
                    "{what}: byte-split off the exact result by {:.3} codes at {:?}",
                    split.0,
                    split.1
                );
                if dyadic && !(hq && enlarged) {
                    assert!(
                        between.0 <= 1.0,
                        "{what}: byte-split off R16 by {:.3} codes at {:?}",
                        between.0,
                        between.1
                    );
                }
            }
            unsafe {
                (gl.delete_framebuffers)(1, &fbo);
                (gl.delete_textures)(1, &tex);
            }
        }
        renderer.cpu_p010_norm16 = true;
    }

    /// Byte-split P010 never reaches the hardware filter (PowerVR filters
    /// UNORM8 with too little precision for the joined bytes: saturated
    /// speckles at every edge): its planes are `GL_NEAREST`, the draw goes
    /// through a byte-split program, and forcing `GL_LINEAR` on the planes
    /// changes no output bit, bilinear, bicubic, tone-mapped with the
    /// luminance analysis, sharpening and debanding alike, at an odd ratio.
    /// The other plane layouts keep `GL_LINEAR`.
    #[test]
    fn byte_split_draws_ignore_the_hardware_filter() {
        let Some(mut renderer) = headless() else {
            return;
        };
        type PfnGetTexParameteriv = unsafe extern "C" fn(GLenum, GLenum, *mut GLint);
        let get_tex_parameteriv: PfnGetTexParameteriv =
            unsafe { renderer.gl.lookup_fn("glGetTexParameteriv") }.expect("glGetTexParameteriv");
        let filters = |r: &EglDmaBufRenderer| -> Vec<GLint> {
            let gl = r.gl;
            let _current = r.bind_owned().expect("current");
            let mut out = Vec::new();
            for id in [r.cpu_y.id, r.cpu_uv.id] {
                unsafe {
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, id);
                    for pname in [GL_TEXTURE_MIN_FILTER, GL_TEXTURE_MAG_FILTER] {
                        let mut v = 0;
                        get_tex_parameteriv(GL_TEXTURE_2D, pname, &mut v);
                        out.push(v);
                    }
                }
            }
            out
        };
        let force_linear = |r: &EglDmaBufRenderer| {
            let gl = r.gl;
            let _current = r.bind_owned().expect("current");
            for id in [r.cpu_y.id, r.cpu_uv.id] {
                unsafe {
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, id);
                    (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                    (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                }
            }
        };
        let src = (480, 270);
        let codes = worst_case_codes(src);
        let frame = cpu_p010(src, (src.0 * 2, src.0 * 2), &codes);
        let passthrough = VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            ..VideoRenderSettings::default()
        };
        let all_stages = VideoRenderSettings {
            sharpness: 0.7,
            deband: 0.7,
            high_quality_scaling: true,
            perceptual_gamut: true,
            dynamic_peak: false,
            contrast_recovery: 1.0,
            ..VideoRenderSettings::default()
        };
        let bicubic = VideoRenderSettings {
            high_quality_scaling: true,
            ..passthrough
        };
        let draws = [
            ((1111, 625), passthrough),
            ((331, 187), passthrough),
            ((1111, 625), bicubic),
            ((1111, 625), all_stages),
            ((331, 187), all_stages),
        ];
        for (out, settings) in draws {
            renderer.set_settings(settings);
            renderer.reset_dynamic_peak();
            renderer.cpu_p010_norm16 = false;
            // A fresh upload, which sets the planes' filter.
            renderer.last_upload = None;
            renderer.cpu_y.filter = 0;
            renderer.cpu_uv.filter = 0;
            let nearest = renderer
                .render_cpu_to_fbo(&frame, out.0, out.1, FitMode::Stretch)
                .expect("byte-split draw");
            assert!(!renderer.cpu_p010_is_16bit());
            assert_eq!(
                filters(&renderer),
                [GL_NEAREST; 4],
                "byte-split planes are GL_NEAREST"
            );
            assert!(
                renderer
                    .variants
                    .iter()
                    .any(|(k, p)| k.byte_split && p.is_some()),
                "drawn with a byte-split program"
            );
            let uploads = renderer.cpu_uploads;
            force_linear(&renderer);
            let linear = renderer
                .render_cpu_to_fbo(&frame, out.0, out.1, FitMode::Stretch)
                .expect("byte-split redraw");
            assert_eq!(
                renderer.cpu_uploads, uploads,
                "redrawn from the same planes"
            );
            assert_eq!(filters(&renderer), [GL_LINEAR; 4]);
            let differ = nearest.iter().zip(&linear).filter(|(a, b)| a != b).count();
            assert_eq!(
                differ, 0,
                "{out:?} {settings:?}: the hardware filter moved {differ} values"
            );
        }
        // 16-bit P010 and NV12 planes are filtered by the hardware.
        renderer.set_settings(VideoRenderSettings::default());
        let mut paths = vec![cpu_nv12(src, (src.0, src.0), |x, y| {
            codes(x, y).map(|c| c >> 2)
        })];
        if renderer.info.has_r16_norm {
            renderer.cpu_p010_norm16 = true;
            paths.push(frame.clone());
        }
        for other in paths {
            renderer
                .render_cpu_to_fbo(&other, 331, 187, FitMode::Stretch)
                .expect("filtered draw");
            assert_eq!(filters(&renderer), [GL_LINEAR; 4], "{:?}", other.format);
        }
    }

    /// A VA-API NV12 surface of (at least) `coded` size exported as a
    /// DMA-BUF and painted through `sample`; `None` (test skipped) without
    /// VA-API export or a CPU-mappable buffer.
    fn painted_nv12(
        coded: (u32, u32),
        sample: impl Fn(u32, u32) -> [u16; 3],
    ) -> Option<DmaBufExport> {
        let export = match probe_vaapi_dmabuf_with(PixelFormat::Nv12, coded.0, coded.1) {
            Ok(e) => e,
            Err(e) => {
                skip(&format!("no VA-API DMA-BUF export: {e}"));
                return None;
            }
        };
        let painted = Mapping::new(&export)
            .map(|mut map| paint(&mut map, &export, 1, sample))
            .unwrap_or(false);
        if !painted {
            skip("dma-buf is not CPU-mappable here");
            return None;
        }
        Some(export)
    }

    /// A conformance window that does not start at the surface origin:
    /// `crop_origin` moves the sampled window, so the picture shows whole
    /// and none of the (green) surround leaks in.
    #[test]
    fn crop_origin_selects_the_visible_window() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (left, top, w, h) = (16u32, 8u32, 32u32, 24u32);
        let inner = quadrants((w, h));
        let Some(export) = painted_nv12((64, 48), |x, y| {
            if (left..left + w).contains(&x) && (top..top + h).contains(&y) {
                inner(x - left, y - top)
            } else {
                PADDING
            }
        }) else {
            return;
        };
        let mut frame = zero_copy_frame(
            export,
            (w, h),
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        frame.crop_origin = (left, top);
        let pixels = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("cropped render");
        for (x, y, want, what) in [
            (1, 1, [255, 0, 0], "red corner"),
            (w - 2, 1, [0, 0, 255], "blue corner"),
            (1, h - 2, [255, 255, 255], "white corner"),
            (w - 2, h - 2, [0, 0, 0], "black corner"),
            (w / 4, h / 4, [255, 0, 0], "red"),
            (w * 3 / 4, h * 3 / 4, [0, 0, 0], "black"),
        ] {
            assert_px(&pixels, w, x, y, want, 8, what);
        }
    }

    /// The chroma location moves where chroma is sampled: on a hard Cb
    /// edge, the luma column a type-0 (left) sample sits on gets that
    /// sample alone, while centred siting blends in its neighbour; type 2
    /// (top-left) does the same vertically.
    #[test]
    fn chroma_location_moves_the_chroma_lookup() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (64u32, 32u32);
        // Cb high left of luma column 16 / above luma row 16, low past it.
        let Some(export) = painted_nv12((w, h), |x, y| {
            let cb = if x < 16 || y < 16 { 220 } else { 36 };
            [126, cb, 128]
        }) else {
            return;
        };
        let mut frame = zero_copy_frame(
            export,
            (w, h),
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        let mut draw = |frame: &ZeroCopyFrame| {
            renderer
                .render_dmabuf_to_fbo(frame, w, h, FitMode::Stretch)
                .expect("siting render")
        };
        let blue = |pixels: &[u8], x: u32, y: u32| i32::from(px(pixels, w, x, y)[2]);
        // Deep in the low-Cb corner: the reference.
        let left = draw(&frame);
        let low = blue(&left, 48, 28);
        // Type 0: luma column 16 is chroma sample 8's own column.
        assert!(
            (blue(&left, 16, 28) - low).abs() <= 3,
            "left siting at its sample"
        );
        frame.chroma_location = ChromaLocation::Center;
        let centre = draw(&frame);
        assert!((blue(&centre, 48, 28) - low).abs() <= 3);
        assert!(
            blue(&centre, 16, 28) - low > 20,
            "centred siting blends the edge"
        );
        // Vertically: type 0 sits between rows, type 2 on the even row.
        assert!(blue(&left, 48, 16) - low > 20, "type 0 blends rows 15 / 16");
        frame.chroma_location = ChromaLocation::TopLeft;
        let top_left = draw(&frame);
        assert!(
            (blue(&top_left, 48, 16) - low).abs() <= 3,
            "type 2 on row 16"
        );
        assert!((blue(&top_left, 16, 28) - low).abs() <= 3);
    }

    /// GPU field deinterlacing: a frame whose fields differ (even rows
    /// white, odd rows black) shows one field across every row, the first
    /// one first, then the other half a frame period later.
    #[test]
    fn interlaced_frames_draw_one_field_at_a_time() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let (w, h) = (32u32, 16u32);
        let Some(export) = painted_nv12((w, h), |_, y| if y % 2 == 0 { WHITE } else { BLACK })
        else {
            return;
        };
        let mut frame = zero_copy_frame(
            export,
            (w, h),
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        let rows = |pixels: &[u8], want: [u8; 3], what: &str| {
            for y in 0..h {
                assert_px(pixels, w, w / 2, y, want, 6, what);
            }
        };
        // Progressive: the rows alternate.
        let woven = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("woven");
        assert_px(&woven, w, 5, 4, [255, 255, 255], 6, "even row");
        assert_px(&woven, w, 5, 5, [0, 0, 0], 6, "odd row");
        frame.deinterlace = Some(FieldOrder::TopFieldFirst);
        frame.pts_secs = 1.0;
        let top = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("top field");
        rows(&top, [255, 255, 255], "top field");
        // Scaled up the field still never mixes in the other one.
        let tall = renderer
            .render_dmabuf_to_fbo(&frame, w, h * 3, FitMode::Stretch)
            .expect("scaled field");
        for y in (0..h * 3).step_by(5) {
            assert_px(&tall, w, w / 2, y, [255, 255, 255], 6, "scaled top field");
        }
        // Half a period after the frame was first shown: the other field.
        renderer.field_clock = FieldClock {
            pts: Some(1.0),
            shown_at: Some(Instant::now() - std::time::Duration::from_millis(30)),
            period: 0.04,
        };
        let second = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("second field");
        rows(&second, [0, 0, 0], "bottom field second");
        assert_eq!(
            renderer.next_field_redraw(),
            None,
            "second field already shown"
        );
        // Bottom field first on a new frame.
        frame.deinterlace = Some(FieldOrder::BottomFieldFirst);
        frame.pts_secs = 1.04;
        let bottom = renderer
            .render_dmabuf_to_fbo(&frame, w, h, FitMode::Stretch)
            .expect("bottom field");
        rows(&bottom, [0, 0, 0], "bottom field first");
        assert!(
            renderer.next_field_redraw().is_some(),
            "second field pending"
        );
    }

    /// A decoder surface drawn again reuses its EGLImages (no per-frame
    /// import); they are released with the renderer's caches.
    #[test]
    fn dmabuf_images_are_cached_per_buffer() {
        let Some(mut renderer) = headless() else {
            return;
        };
        let display = (64, 32);
        let Some(export) = painted_nv12(display, quadrants(display)) else {
            return;
        };
        let frame = zero_copy_frame(
            export,
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        let first = renderer
            .render_dmabuf_to_fbo(&frame, 64, 32, FitMode::Stretch)
            .expect("first draw");
        let cached = renderer.cached_egl_images();
        assert!(cached > 0, "images kept for the buffer");
        assert_eq!(renderer.live_egl_images(), 0, "nothing else alive");
        // Same buffer under another fd (as the decoder hands it out again).
        let again = zero_copy_frame(
            DmaBufExport {
                width: frame.dmabuf.width,
                height: frame.dmabuf.height,
                fourcc: frame.dmabuf.fourcc,
                modifier: frame.dmabuf.modifier,
                fd: frame.dmabuf.fd.try_clone().expect("dup"),
                second: None,
                planes: frame.dmabuf.planes.clone(),
            },
            display,
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            TransferFunction::Sdr,
        );
        let second = renderer
            .render_dmabuf_to_fbo(&again, 64, 32, FitMode::Stretch)
            .expect("cached draw");
        assert_eq!(renderer.cached_egl_images(), cached, "no new images");
        assert_eq!(renderer.live_images, cached, "no image created");
        assert_eq!(first, second, "same picture from the cached images");
        renderer.release_dmabuf_images();
        assert_eq!((renderer.cached_egl_images(), renderer.live_images), (0, 0));
    }
}
