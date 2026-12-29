//! Software video decoders: the fallback when the hardware is absent, does
//! not support a codec / profile (AV1 on older GPUs, H.264 High 10, ...) or
//! fails mid-stream.
//!
//! H.264 is decoded by our own code ([`h264`]), on every system. The others
//! are system C libraries opened with `libloading` at run time, so the build
//! needs no C headers and the binary does not link them. FFmpeg's libavcodec
//! comes first for HEVC (fastest), with libde265 behind it. VP9 goes through
//! libavcodec's native decoder first (bit-exact with libvpx and faster), with
//! libvpx as the fallback; AV1 goes through dav1d with libavcodec as the
//! fallback. H.264 of a kind no film has (4:2:2, 4:4:4, slice groups) goes to
//! libavcodec too. A library that is not installed only disables its backend
//! ([`probe_software`] lists the codecs left usable).
//!
//! Decoded planar YUV is packed into the same system-memory layouts the
//! VA-API path produces: 8-bit 4:2:0 as [`PixelFormat::Nv12`] and deeper
//! pictures as [`PixelFormat::P010`] (value in the upper bits). Colour
//! signalling comes from the bitstream where the library exposes it, with
//! the container's track description as the fallback.

mod bands;
mod dav1d;
mod de265;
pub(crate) mod h264;
pub(crate) mod hevc;
mod lanes;
mod libavcodec;
mod reel;
mod threads;
mod vpx;

use libloading::Library;

use crate::bitstream::{self, ColorSignal, PictureColor};
use crate::{
    ColorSpace, PixelFormat, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame,
    VideoTrackInfo,
};

pub use dav1d::Dav1dDecoder;
pub use de265::De265Decoder;
pub use h264::H264Decoder;
pub use hevc::HevcDecoder;
pub use libavcodec::LibavcodecDecoder;
pub use vpx::VpxDecoder;

/// Create a software decoder for `track`.
///
/// Dolby Vision Profile 5 is only accepted on HEVC, where its base layer
/// is decoded and tagged [`ColorSpace::DolbyVisionIpt`] / PQ / full range
/// like the VA-API path does.
pub fn open_software(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    crate::hwdec::check_dolby_vision(track)?;
    let backends: &[Opener] = match track.codec {
        VideoCodec::H264 => &[open_h264, open_h264_library],
        #[cfg(target_os = "macos")]
        VideoCodec::Hevc => &[open_libavcodec, open_videotoolbox, open_de265],
        #[cfg(not(target_os = "macos"))]
        VideoCodec::Hevc => &[open_libavcodec, open_de265],
        // FFmpeg's native VP9 decoder (`vp9`) is bit-exact with libvpx
        // (both are conformance decoders) and frame + slice threaded with
        // hand-written SIMD, so it goes first.
        VideoCodec::Vp9 => &[open_libavcodec, open_vpx],
        VideoCodec::Av1 => &[open_dav1d, open_libavcodec],
        VideoCodec::Unknown(_) if libavcodec::supports(&track.codec) => &[open_libavcodec],
        ref other => {
            return Err(PlayerError::UnsupportedCodec(format!(
                "no software decoder for {other:?}"
            )))
        }
    };
    open_first(track, backends)
}

/// Codecs with a software decoder on this machine, out of `"h264"` (ours),
/// `"hevc"`, `"vp9"` and `"av1"` (libraries, where they load).
pub fn probe_software() -> Vec<&'static str> {
    // macOS brings its own (`open_videotoolbox`).
    let system = cfg!(target_os = "macos");
    let mut codecs = vec!["h264"];
    if system || libavcodec::supports(&VideoCodec::Hevc) || de265::available() {
        codecs.push("hevc");
    }
    if vpx::available() || libavcodec::supports(&VideoCodec::Vp9) {
        codecs.push("vp9");
    }
    if dav1d::available() || libavcodec::supports(&VideoCodec::Av1) {
        codecs.push("av1");
    }
    codecs
}

/// The [`probe_software`] codecs that decode 10-bit pictures here too: all of
/// them, as ours, libde265, libvpx, dav1d and libavcodec do.
pub fn probe_software_10bit() -> Vec<&'static str> {
    probe_software()
}

/// Whether the old codecs of these names ([`VideoCodec::Unknown`]) decode
/// here: only libavcodec has them, and some systems leave out a few.
pub fn decodes_all(names: &[&str]) -> bool {
    names
        .iter()
        .all(|id| libavcodec::supports(&VideoCodec::Unknown((*id).into())))
}

type Opener = fn(&VideoTrackInfo) -> Result<Box<dyn VideoDecoder>>;

fn open_libavcodec(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(LibavcodecDecoder::new(track)?))
}

/// macOS's own decoder on the processor, for a film the graphics chip takes
/// and then fails.
#[cfg(target_os = "macos")]
fn open_videotoolbox(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    let decoder = crate::hwdec::videotoolbox::VideoToolboxDecoder::software(track)?;
    Ok(Box::new(decoder))
}

/// Our own.
fn open_h264(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(H264Decoder::new(track)?))
}

/// A library for the H.264 that ours does not decode.
fn open_h264_library(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    #[cfg(target_os = "macos")]
    return open_first(track, &[open_libavcodec, open_videotoolbox]);
    #[cfg(not(target_os = "macos"))]
    open_libavcodec(track)
}

fn open_de265(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(De265Decoder::new(track)?))
}

fn open_vpx(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(VpxDecoder::new(track)?))
}

fn open_dav1d(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(Dav1dDecoder::new(track)?))
}

/// The first backend that opens. When none does, the first real failure
/// (a bad configuration record, a library that would not start) wins
/// over "not installed"; with only missing libraries, every reason is
/// listed.
fn open_first(track: &VideoTrackInfo, backends: &[Opener]) -> Result<Box<dyn VideoDecoder>> {
    let mut missing = Vec::new();
    let mut failed: Option<PlayerError> = None;
    for open in backends {
        match open(track) {
            Ok(dec) => {
                if !missing.is_empty() || failed.is_some() {
                    log::info!(
                        "software {:?}: using {} ({})",
                        track.codec,
                        dec.name(),
                        failed
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| missing.join("; "))
                    );
                }
                return Ok(dec);
            }
            Err(PlayerError::UnsupportedCodec(msg)) => missing.push(msg),
            Err(e) => {
                log::debug!("software {:?} backend failed: {e}", track.codec);
                failed.get_or_insert(e);
            }
        }
    }
    Err(failed.unwrap_or_else(|| PlayerError::UnsupportedCodec(missing.join("; "))))
}

// ---------------------------------------------------------------------------
// Library loading
// ---------------------------------------------------------------------------

/// Directory searched first for codec libraries, set with
/// [`set_library_dir`].
static LIBRARY_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Directory the application ships its codec libraries in (an app bundle's
/// `Frameworks`, a Windows install dir, Android's `nativeLibraryDir`). It
/// is searched before the platform's own locations. Call it before the
/// first decoder or [`probe_software`]: each library is opened once and
/// remembered.
pub fn set_library_dir(dir: std::path::PathBuf) {
    *LIBRARY_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

/// The directory given to [`set_library_dir`], if any.
pub fn library_dir() -> Option<std::path::PathBuf> {
    LIBRARY_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Open the first library of `names` that loads.
fn load_library(names: &[&str]) -> std::result::Result<Library, String> {
    load_shared_library(names)
}

/// Every path to try for one library `name`, best first: the
/// [`set_library_dir`] directory, then the OS's own places (see
/// [`load_shared_library`]).
fn library_candidates(name: &str) -> Vec<std::ffi::OsString> {
    let mut out: Vec<std::ffi::OsString> = Vec::new();
    if let Some(dir) = library_dir() {
        out.push(dir.join(name).into_os_string());
    }
    #[cfg(target_os = "macos")]
    {
        for prefix in [
            "@loader_path/",
            "@executable_path/../Frameworks/",
            "/opt/homebrew/lib/",
            "/usr/local/lib/",
        ] {
            out.push(format!("{prefix}{name}").into());
        }
        out.push(name.into());
    }
    #[cfg(windows)]
    {
        for dir in [windows_paths::module_dir(), windows_paths::exe_dir()]
            .into_iter()
            .flatten()
        {
            let path = dir.join(name).into_os_string();
            if !out.contains(&path) {
                out.push(path);
            }
        }
        // A bare name: System32 only (see `open_one`).
        out.push(name.into());
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    out.push(name.into());
    out
}

/// Open one candidate path.
fn open_one(path: &std::ffi::OsStr) -> std::result::Result<Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::Library as WinLibrary;
        /// The DLL's own directory for its dependencies, then System32;
        /// never the current directory or `PATH` (DLL planting).
        const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
        let absolute = std::path::Path::new(path).is_absolute();
        let flags = if absolute {
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32
        } else {
            LOAD_LIBRARY_SEARCH_SYSTEM32
        };
        // SAFETY: well-known codec libraries whose initialisers have no
        // preconditions.
        unsafe { WinLibrary::load_with_flags(path, flags) }.map(Library::from)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: well-known codec libraries whose initialisers have no
        // preconditions.
        unsafe { Library::new(path) }
    }
}

/// Open the first of `names` (file names, no directories) that loads,
/// trying for each: the [`set_library_dir`] directory; on macOS
/// `@loader_path`, the app bundle's `Frameworks`, Homebrew
/// (`/opt/homebrew/lib`, `/usr/local/lib`) and the dyld default; on
/// Windows this module's and the executable's directories (with
/// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`, never
/// the current directory), then System32; on Linux and Android the bare
/// name (the dynamic linker's search path). Shared with the audio codecs.
pub(crate) fn load_shared_library(names: &[&str]) -> std::result::Result<Library, String> {
    let mut errors = Vec::with_capacity(names.len());
    for name in names {
        for candidate in library_candidates(name) {
            match open_one(&candidate) {
                Ok(lib) => return Ok(lib),
                Err(e) => errors.push(format!("{}: {e}", candidate.to_string_lossy())),
            }
        }
    }
    Err(errors.join("; "))
}

#[cfg(windows)]
mod windows_paths {
    use std::path::PathBuf;

    /// Directory of the executable.
    pub(super) fn exe_dir() -> Option<PathBuf> {
        std::env::current_exe().ok()?.parent().map(PathBuf::from)
    }

    /// Directory of the module (EXE or DLL) this code is linked into.
    pub(super) fn module_dir() -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::System::LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        };
        let mut module = HMODULE::default();
        let anchor = module_dir as *const () as *const u16;
        // SAFETY: `anchor` is an address inside this module; the flags
        // make it a lookup by address without touching the refcount.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(anchor),
                &mut module,
            )
        }
        .ok()?;
        let mut buf = vec![0u16; 32 * 1024];
        // SAFETY: `buf` is a valid, writable UTF-16 buffer.
        let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
        path.parent().map(PathBuf::from)
    }
}

/// Copy a symbol out of `lib`. The caller keeps `lib` alive as long as
/// the pointer is used (every backend stores both in one `static`).
///
/// # Safety
/// `T` must be the symbol's real type.
unsafe fn symbol<T: Copy>(lib: &Library, name: &str) -> std::result::Result<T, String> {
    // SAFETY: forwarded to the caller.
    unsafe { lib.get::<T>(name.as_bytes()) }
        .map(|s| *s)
        .map_err(|e| format!("missing symbol {name}: {e}"))
}

/// The reason a backend library could not be used, as a decoder error.
fn library_error(what: &str, err: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("{what} is not available: {err}"))
}

fn decode_error(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

/// Worker threads for one decoder: every core, but at least 2 and at most 8.
fn decoder_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(2, 8)
}

/// Worker threads for one decoder of a `width` x `height` stream. Every
/// frame thread holds its own picture buffers, so pictures above 1080p
/// cap at 6 (4K 10-bit frame threads cost ~25 MiB each) and smaller ones
/// at 4, where more threads add latency and memory but no needed speed.
/// An unknown size (0) counts as 1080p.
/// Resolution- and frame-rate-aware software decoder thread count. Each
/// frame-threaded worker owns its own decoded picture buffers (~25 MiB at 4K
/// 10-bit), so cinema-rate (<= 35 fps) streams use fewer threads to cut RAM
/// and wakeup overhead while still decoding well above real time.
pub(crate) fn decoder_threads_for_track(width: u32, height: u32, fps: f64) -> usize {
    threads_for_track(
        std::thread::available_parallelism().map_or(2, |n| n.get()),
        width,
        height,
        fps,
    )
}

fn threads_for_track(cores: usize, width: u32, height: u32, fps: f64) -> usize {
    let high_fps = !fps.is_finite() || fps <= 0.0 || fps > 35.0;
    if u64::from(width) * u64::from(height) <= 1920 * 1088 {
        if high_fps {
            cores.clamp(2, 4)
        } else {
            cores.clamp(2, 3)
        }
    } else if high_fps {
        cores.clamp(2, 6)
    } else {
        cores.clamp(2, 4)
    }
}

#[cfg(test)]
fn threads_for_cores(cores: usize, width: u32, height: u32) -> usize {
    threads_for_track(cores, width, height, 60.0)
}

// ---------------------------------------------------------------------------
// Timestamps and the seek floor
// ---------------------------------------------------------------------------

/// Seconds to the integer microseconds the C libraries carry per packet.
fn pts_to_us(pts_secs: f64) -> i64 {
    if pts_secs.is_finite() {
        (pts_secs * 1_000_000.0).round() as i64
    } else {
        0
    }
}

fn us_to_pts(us: i64) -> f64 {
    us as f64 / 1_000_000.0
}

/// Pictures this far before the seek floor only rebuild references and
/// are dropped without being packed.
fn below_seek_floor(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| pts_secs < f - 0.001)
}

// ---------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------

/// SD/HD matrix convention for streams that do not state one.
fn guess_color_space(height: u32) -> ColorSpace {
    if height <= 576 {
        ColorSpace::Bt601
    } else {
        ColorSpace::Bt709
    }
}

/// Colour description from ITU-T H.273 codes (2 = unspecified). The range
/// counts as signalled when the flag is set or a colour description is
/// present (both live in the same VUI / colour config block).
fn signal_from_h273(matrix: u8, transfer: u8, full_range: bool) -> ColorSignal {
    let described = matrix != 2 || transfer != 2;
    ColorSignal {
        color_space: bitstream::color_space_from_matrix(matrix),
        transfer: bitstream::transfer_from_characteristics(transfer),
        color_range: (full_range || described)
            .then(|| bitstream::color_range_from_flag(full_range)),
        ..Default::default()
    }
}

/// Final picture description: bitstream values over the container's, then
/// defaults; Dolby Vision Profile 5 is always full-range IPT-PQ-c2.
fn resolve_color(bitstream: &ColorSignal, track: &VideoTrackInfo, height: u32) -> PictureColor {
    let color = bitstream
        .or(&ColorSignal::from_track(track))
        .resolve(guess_color_space(height));
    if track.dolby_vision_ipt() {
        color.dolby_vision_ipt()
    } else {
        color
    }
}

/// The colour and HDR metadata in force at each packet, by its time: a
/// picture comes out of a library packets later, when the stream may have
/// moved on to another scene's (or another segment's) values.
#[derive(Debug, Default)]
struct SignalLog(std::collections::VecDeque<(i64, ColorSignal)>);

impl SignalLog {
    /// More pictures than a decoder holds back (reordering and threads).
    const MAX: usize = 64;

    fn note(&mut self, pts_us: i64, signal: ColorSignal) {
        if self.0.len() >= Self::MAX {
            self.0.pop_front();
        }
        self.0.push_back((pts_us, signal));
    }

    /// What was in force at the packet of the picture at `pts_us`.
    fn take(&mut self, pts_us: i64) -> Option<ColorSignal> {
        let i = self.0.iter().position(|&(pts, _)| pts == pts_us)?;
        self.0.remove(i).map(|(_, signal)| signal)
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

// ---------------------------------------------------------------------------
// Planar YUV -> NV12 / P010 packing
// ---------------------------------------------------------------------------

/// Chroma layout of a planar picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chroma {
    /// Luma only; chroma is filled with mid-grey.
    Mono,
    I420,
    I422,
    I444,
}

impl Chroma {
    /// (horizontal, vertical) subsampling shifts of the source chroma planes.
    fn shifts(self) -> (u32, u32) {
        match self {
            Chroma::Mono | Chroma::I420 => (1, 1),
            Chroma::I422 => (1, 0),
            Chroma::I444 => (0, 0),
        }
    }
}

/// A decoded planar picture borrowed from a C library. Samples deeper
/// than 8 bits are 16-bit little-endian with the value in the low bits.
/// Strides are in bytes.
pub(crate) struct Planar<'a> {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u32,
    pub chroma: Chroma,
    pub planes: [&'a [u8]; 3],
    pub strides: [usize; 3],
}

impl Planar<'_> {
    /// Rows and visible bytes per row of plane `i`.
    fn plane_extent(
        width: usize,
        height: usize,
        bit_depth: u32,
        chroma: Chroma,
        i: usize,
    ) -> (usize, usize) {
        let bps = if bit_depth > 8 { 2 } else { 1 };
        if i == 0 {
            return (height, width * bps);
        }
        let (sx, sy) = chroma.shifts();
        let w = (width + (1 << sx) - 1) >> sx;
        let h = (height + (1 << sy) - 1) >> sy;
        (h, w * bps)
    }
}

/// Borrow plane `i` of a picture from raw C pointers.
///
/// # Safety
/// `ptr` must point at `rows` rows of `stride` bytes (the last one at
/// least `row_bytes` long), valid for the returned lifetime.
unsafe fn plane_slice<'a>(
    ptr: *const u8,
    stride: isize,
    rows: usize,
    row_bytes: usize,
) -> Option<&'a [u8]> {
    if ptr.is_null() || stride <= 0 || rows == 0 || (stride as usize) < row_bytes {
        return None;
    }
    let len = stride as usize * (rows - 1) + row_bytes;
    // SAFETY: guaranteed by the caller.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Build a [`Planar`] view of a picture from its plane pointers.
///
/// # Safety
/// The pointers and strides must describe a live picture of this size,
/// depth and chroma layout (chroma pointers are ignored for `Mono`).
unsafe fn planar_from_raw<'a>(
    width: usize,
    height: usize,
    bit_depth: u32,
    chroma: Chroma,
    ptrs: [*const u8; 3],
    strides: [isize; 3],
) -> Result<Planar<'a>> {
    let mut planes: [&[u8]; 3] = [&[]; 3];
    let mut out_strides = [0usize; 3];
    let count = if chroma == Chroma::Mono { 1 } else { 3 };
    for i in 0..count {
        let (rows, row_bytes) = Planar::plane_extent(width, height, bit_depth, chroma, i);
        // SAFETY: forwarded to the caller.
        planes[i] = unsafe { plane_slice(ptrs[i], strides[i], rows, row_bytes) }
            .ok_or_else(|| decode_error(format!("decoder returned an unusable plane {i}")))?;
        out_strides[i] = strides[i] as usize;
    }
    Ok(Planar {
        width,
        height,
        bit_depth,
        chroma,
        planes,
        strides: out_strides,
    })
}

/// A picture packed into one of [`VideoFrame`]'s layouts. Planes that are
/// dropped without becoming a [`VideoFrame`] go back to [`crate::pool`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Packed {
    pub format: PixelFormat,
    pub y_plane: Vec<u8>,
    pub y_stride: u32,
    pub uv_plane: Vec<u8>,
    pub uv_stride: u32,
}

impl Packed {
    /// Move the planes out (the struct is left with empty planes).
    pub(crate) fn take_planes(&mut self) -> (Vec<u8>, Vec<u8>) {
        (
            std::mem::take(&mut self.y_plane),
            std::mem::take(&mut self.uv_plane),
        )
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        crate::pool::recycle_plane(std::mem::take(&mut self.y_plane));
        crate::pool::recycle_plane(std::mem::take(&mut self.uv_plane));
    }
}

/// Interleave one row of 8-bit U and V into NV12 `UVUV...` (as many pairs
/// as the shortest of `out / 2`, `u` and `v` holds).
#[inline]
pub(crate) fn interleave_row_8(out: &mut [u8], u: &[u8], v: &[u8]) {
    let n = (out.len() / 2).min(u.len()).min(v.len());
    let done = simd::interleave_8(&mut out[..2 * n], &u[..n], &v[..n]);
    for ((o, &u), &v) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(&u[done..n])
        .zip(&v[done..n])
    {
        o[0] = u;
        o[1] = v;
    }
}

/// Shift one row of 16-bit LE samples into the upper bits.
#[inline]
pub(crate) fn shift_row_16(out: &mut [u8], src: &[u8], shift: u32) {
    let n = (out.len() / 2).min(src.len() / 2);
    let done = if shift < 16 {
        simd::shift_16(&mut out[..2 * n], &src[..2 * n], shift)
    } else {
        0
    };
    for (o, s) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(src[2 * done..2 * n].chunks_exact(2))
    {
        let v = u16::from_le_bytes([s[0], s[1]]) << shift;
        o.copy_from_slice(&v.to_le_bytes());
    }
}

/// Interleave one row of 16-bit LE U and V into P010 pairs, shifted up.
#[inline]
pub(crate) fn interleave_row_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) {
    let n = (out.len() / 4).min(u.len() / 2).min(v.len() / 2);
    let done = if shift < 16 {
        simd::interleave_16(&mut out[..4 * n], &u[..2 * n], &v[..2 * n], shift)
    } else {
        0
    };
    for ((o, u), v) in out[4 * done..4 * n]
        .chunks_exact_mut(4)
        .zip(u[2 * done..2 * n].chunks_exact(2))
        .zip(v[2 * done..2 * n].chunks_exact(2))
    {
        let u = u16::from_le_bytes([u[0], u[1]]) << shift;
        let v = u16::from_le_bytes([v[0], v[1]]) << shift;
        o[..2].copy_from_slice(&u.to_le_bytes());
        o[2..].copy_from_slice(&v.to_le_bytes());
    }
}

/// Halve 4:4:4 chroma horizontally into NV12 pairs: pair `k` filters
/// samples `2k - 1, 2k, 2k + 1` with weights 1/4, 1/2, 1/4 (edges
/// repeated), so the result stays co-sited with the even luma column as
/// 4:2:0 "left" siting expects, instead of dropping every other sample.
/// Writes as many pairs as `out / 2` and the rows allow.
#[inline]
pub(crate) fn downsample_interleave_row_8(out: &mut [u8], u: &[u8], v: &[u8]) {
    let n = (out.len() / 2)
        .min(u.len().div_ceil(2))
        .min(v.len().div_ceil(2));
    let tap = |s: &[u8], k: usize| -> u8 {
        let c = 2 * k;
        let l = s[c.saturating_sub(1)] as u16;
        let r = s[(c + 1).min(s.len() - 1)] as u16;
        ((l + 2 * s[c] as u16 + r + 2) >> 2) as u8
    };
    for (k, o) in out[..2 * n].chunks_exact_mut(2).enumerate() {
        o[0] = tap(u, k);
        o[1] = tap(v, k);
    }
}

/// The 16-bit LE form of [`downsample_interleave_row_8`], each filtered
/// sample shifted up by `shift`, as P010 words.
#[inline]
pub(crate) fn downsample_interleave_row_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) {
    let n = (out.len() / 4)
        .min((u.len() / 2).div_ceil(2))
        .min((v.len() / 2).div_ceil(2));
    let tap = |s: &[u8], k: usize| -> u16 {
        let last = s.len() / 2 - 1;
        let at = |i: usize| u32::from(u16::from_le_bytes([s[2 * i], s[2 * i + 1]]));
        let c = 2 * k;
        let f = (at(c.saturating_sub(1)) + 2 * at(c) + at((c + 1).min(last)) + 2) >> 2;
        (f as u16).checked_shl(shift).unwrap_or(0)
    };
    for (k, o) in out[..4 * n].chunks_exact_mut(4).enumerate() {
        o[..2].copy_from_slice(&tap(u, k).to_le_bytes());
        o[2..].copy_from_slice(&tap(v, k).to_le_bytes());
    }
}

/// Average two chroma rows (8-bit samples, or 16-bit LE when `wide`),
/// rounding, into `out`: the vertical half of 4:2:2 / 4:4:4 to 4:2:0,
/// sited between the two rows as 4:2:0 is.
#[inline]
fn average_rows(out: &mut [u8], a: &[u8], b: &[u8], wide: bool) {
    if wide {
        for ((o, a), b) in out
            .chunks_exact_mut(2)
            .zip(a.chunks_exact(2))
            .zip(b.chunks_exact(2))
        {
            let a = u32::from(u16::from_le_bytes([a[0], a[1]]));
            let b = u32::from(u16::from_le_bytes([b[0], b[1]]));
            o.copy_from_slice(&(((a + b + 1) >> 1) as u16).to_le_bytes());
        }
    } else {
        for ((o, &a), &b) in out.iter_mut().zip(a).zip(b) {
            *o = ((u16::from(a) + u16::from(b) + 1) >> 1) as u8;
        }
    }
}

/// Swap the two bytes of every pair: an 8-bit NV21 (`VUVU...`) chroma row
/// to NV12 (`UVUV...`), for as many whole pairs as both slices hold.
// Only MediaCodec (Android) hands out NV21; the tests use it everywhere.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[inline]
pub(crate) fn swap_pairs_row_8(out: &mut [u8], src: &[u8]) {
    let n = out.len().min(src.len()) / 2;
    let done = simd::swap_pairs_8(&mut out[..2 * n], &src[..2 * n]);
    for (o, s) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(src[2 * done..2 * n].chunks_exact(2))
    {
        let w = u16::from_ne_bytes([s[0], s[1]]).swap_bytes();
        o.copy_from_slice(&w.to_ne_bytes());
    }
}

/// Vector bodies of the row packers. Each takes exactly-sized slices,
/// handles whole 16-byte blocks and returns how many samples (pairs for
/// the interleavers) it wrote; the caller finishes the tail in scalar
/// code. Unaligned loads and stores only, so any slice offset is fine.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod simd {
    use std::arch::aarch64::*;

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        for i in 0..blocks {
            // SAFETY: NEON is part of the aarch64 baseline. Block `i`
            // reads u/v[16i..16i + 16] and writes out[32i..32i + 32], all
            // inside the slices (`i < len / 16`).
            unsafe {
                let a = vld1q_u8(u.add(16 * i));
                let b = vld1q_u8(v.add(16 * i));
                vst2q_u8(o.add(32 * i), uint8x16x2_t(a, b));
            }
        }
        blocks * 16
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    pub(super) fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        // SAFETY: NEON is baseline; register-only.
        let by = unsafe { vdupq_n_s16(shift as i16) };
        for i in 0..blocks {
            // SAFETY: block `i` covers bytes 16i..16i + 16 of both slices.
            // Byte loads/stores keep it alignment-free; lanes are LE u16.
            unsafe {
                let x = vreinterpretq_u16_u8(vld1q_u8(s.add(16 * i)));
                vst1q_u8(o.add(16 * i), vreinterpretq_u8_u16(vshlq_u16(x, by)));
            }
        }
        blocks * 8
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    pub(super) fn interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        // SAFETY: NEON is baseline; register-only.
        let by = unsafe { vdupq_n_s16(shift as i16) };
        for i in 0..blocks {
            // SAFETY: block `i` reads u/v[16i..16i + 16] (8 samples) and
            // writes out[32i..32i + 32] (8 pairs), all in bounds.
            unsafe {
                let a = vshlq_u16(vreinterpretq_u16_u8(vld1q_u8(u.add(16 * i))), by);
                let b = vshlq_u16(vreinterpretq_u16_u8(vld1q_u8(v.add(16 * i))), by);
                vst1q_u8(o.add(32 * i), vreinterpretq_u8_u16(vzip1q_u16(a, b)));
                vst1q_u8(o.add(32 * i + 16), vreinterpretq_u8_u16(vzip2q_u16(a, b)));
            }
        }
        blocks * 8
    }

    /// `out.len() == src.len()`, even. Returns the pairs swapped.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(out: &mut [u8], src: &[u8]) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        for i in 0..blocks {
            // SAFETY: NEON is baseline; block `i` covers bytes
            // 16i..16i + 16 of both slices.
            unsafe { vst1q_u8(o.add(16 * i), vrev16q_u8(vld1q_u8(s.add(16 * i)))) };
        }
        blocks * 8
    }
}

#[cfg(target_arch = "x86_64")]
mod simd {
    use std::arch::x86_64::*;

    /// AVX2 is detected at run time (std caches the answer).
    #[inline]
    fn has_avx2() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::interleave_8(out, u, v) }
        } else {
            0
        };
        done + sse2_interleave_8(&mut out[2 * done..], &u[done..], &v[done..])
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    pub(super) fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::shift_16(out, src, shift) }
        } else {
            0
        };
        done + sse2_shift_16(&mut out[2 * done..], &src[2 * done..], shift)
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    pub(super) fn interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::interleave_16(out, u, v, shift) }
        } else {
            0
        };
        done + sse2_interleave_16(&mut out[4 * done..], &u[2 * done..], &v[2 * done..], shift)
    }

    /// `out.len() == src.len()`, even. Returns the pairs swapped.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(out: &mut [u8], src: &[u8]) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        for i in 0..blocks {
            // SAFETY: SSE2 is baseline; block `i` covers bytes
            // 16i..16i + 16 of both slices, unaligned.
            unsafe {
                let x = _mm_loadu_si128(s.add(16 * i).cast());
                let y = _mm_or_si128(_mm_slli_epi16::<8>(x), _mm_srli_epi16::<8>(x));
                _mm_storeu_si128(o.add(16 * i).cast(), y);
            }
        }
        blocks * 8
    }

    /// 256-bit bodies; `unpack*` work per 128-bit lane, so the two halves
    /// are put back in order with `permute2x128`.
    pub(super) mod avx2 {
        use std::arch::x86_64::*;

        /// See [`super::interleave_8`]. Returns whole 32-pair blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
            let blocks = u.len() / 32;
            let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
            for i in 0..blocks {
                // SAFETY: block `i` reads u/v[32i..32i + 32] and writes
                // out[64i..64i + 64], in bounds; unaligned accesses.
                unsafe {
                    let a = _mm256_loadu_si256(u.add(32 * i).cast());
                    let b = _mm256_loadu_si256(v.add(32 * i).cast());
                    let lo = _mm256_unpacklo_epi8(a, b);
                    let hi = _mm256_unpackhi_epi8(a, b);
                    _mm256_storeu_si256(
                        o.add(64 * i).cast(),
                        _mm256_permute2x128_si256::<0x20>(lo, hi),
                    );
                    _mm256_storeu_si256(
                        o.add(64 * i + 32).cast(),
                        _mm256_permute2x128_si256::<0x31>(lo, hi),
                    );
                }
            }
            blocks * 32
        }

        /// See [`super::shift_16`]. Returns whole 16-sample blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
            let blocks = src.len() / 32;
            let (o, s) = (out.as_mut_ptr(), src.as_ptr());
            let by = _mm_cvtsi32_si128(shift as i32);
            for i in 0..blocks {
                // SAFETY: block `i` covers bytes 32i..32i + 32 of both.
                unsafe {
                    let x = _mm256_loadu_si256(s.add(32 * i).cast());
                    _mm256_storeu_si256(o.add(32 * i).cast(), _mm256_sll_epi16(x, by));
                }
            }
            blocks * 16
        }

        /// See [`super::interleave_16`]. Returns whole 16-pair blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn interleave_16(
            out: &mut [u8],
            u: &[u8],
            v: &[u8],
            shift: u32,
        ) -> usize {
            let blocks = u.len() / 32;
            let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
            let by = _mm_cvtsi32_si128(shift as i32);
            for i in 0..blocks {
                // SAFETY: block `i` reads u/v[32i..32i + 32] (16 samples)
                // and writes 16 pairs to out[64i..64i + 64], in bounds.
                unsafe {
                    let a = _mm256_sll_epi16(_mm256_loadu_si256(u.add(32 * i).cast()), by);
                    let b = _mm256_sll_epi16(_mm256_loadu_si256(v.add(32 * i).cast()), by);
                    let lo = _mm256_unpacklo_epi16(a, b);
                    let hi = _mm256_unpackhi_epi16(a, b);
                    _mm256_storeu_si256(
                        o.add(64 * i).cast(),
                        _mm256_permute2x128_si256::<0x20>(lo, hi),
                    );
                    _mm256_storeu_si256(
                        o.add(64 * i + 32).cast(),
                        _mm256_permute2x128_si256::<0x31>(lo, hi),
                    );
                }
            }
            blocks * 16
        }
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn sse2_interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        for i in 0..blocks {
            // SAFETY: SSE2 is part of the x86_64 baseline. Block `i` reads
            // u/v[16i..16i + 16] and writes out[32i..32i + 32], in bounds;
            // loads and stores are unaligned.
            unsafe {
                let a = _mm_loadu_si128(u.add(16 * i).cast());
                let b = _mm_loadu_si128(v.add(16 * i).cast());
                _mm_storeu_si128(o.add(32 * i).cast(), _mm_unpacklo_epi8(a, b));
                _mm_storeu_si128(o.add(32 * i + 16).cast(), _mm_unpackhi_epi8(a, b));
            }
        }
        blocks * 16
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    pub(super) fn sse2_shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        // SAFETY: SSE2 is baseline; register-only.
        let by = unsafe { _mm_cvtsi32_si128(shift as i32) };
        for i in 0..blocks {
            // SAFETY: block `i` covers bytes 16i..16i + 16 of both slices.
            unsafe {
                let x = _mm_loadu_si128(s.add(16 * i).cast());
                _mm_storeu_si128(o.add(16 * i).cast(), _mm_sll_epi16(x, by));
            }
        }
        blocks * 8
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    pub(super) fn sse2_interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        // SAFETY: SSE2 is baseline; register-only.
        let by = unsafe { _mm_cvtsi32_si128(shift as i32) };
        for i in 0..blocks {
            // SAFETY: block `i` reads u/v[16i..16i + 16] (8 samples) and
            // writes out[32i..32i + 32] (8 pairs), all in bounds.
            unsafe {
                let a = _mm_sll_epi16(_mm_loadu_si128(u.add(16 * i).cast()), by);
                let b = _mm_sll_epi16(_mm_loadu_si128(v.add(16 * i).cast()), by);
                _mm_storeu_si128(o.add(32 * i).cast(), _mm_unpacklo_epi16(a, b));
                _mm_storeu_si128(o.add(32 * i + 16).cast(), _mm_unpackhi_epi16(a, b));
            }
        }
        blocks * 8
    }
}

/// Other targets (32-bit ARM, ...): everything goes through the scalar
/// loops, which the compiler auto-vectorises where it can.
#[cfg(not(any(
    all(target_arch = "aarch64", target_endian = "little"),
    target_arch = "x86_64"
)))]
mod simd {
    #[inline]
    pub(super) fn interleave_8(_: &mut [u8], _: &[u8], _: &[u8]) -> usize {
        0
    }

    #[inline]
    pub(super) fn shift_16(_: &mut [u8], _: &[u8], _: u32) -> usize {
        0
    }

    #[inline]
    pub(super) fn interleave_16(_: &mut [u8], _: &[u8], _: &[u8], _: u32) -> usize {
        0
    }

    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(_: &mut [u8], _: &[u8]) -> usize {
        0
    }
}

/// Planar 8-bit I420 to NV12 with tight strides (`width` and
/// `2 * ceil(width / 2)`).
pub fn i420_to_nv12(
    width: usize,
    height: usize,
    y: (&[u8], usize),
    u: (&[u8], usize),
    v: (&[u8], usize),
) -> (Vec<u8>, Vec<u8>) {
    let p = Planar {
        width,
        height,
        bit_depth: 8,
        chroma: Chroma::I420,
        planes: [y.0, u.0, v.0],
        strides: [y.1, u.1, v.1],
    };
    pack(&p).take_planes()
}

/// Planar I420 with `bit_depth`-bit samples in 16-bit LE words to P010
/// with tight strides (`2 * width` and `4 * ceil(width / 2)` bytes).
pub fn i420_hbd_to_p010(
    width: usize,
    height: usize,
    bit_depth: u32,
    y: (&[u8], usize),
    u: (&[u8], usize),
    v: (&[u8], usize),
) -> (Vec<u8>, Vec<u8>) {
    let p = Planar {
        width,
        height,
        bit_depth: bit_depth.clamp(9, 16),
        chroma: Chroma::I420,
        planes: [y.0, u.0, v.0],
        strides: [y.1, u.1, v.1],
    };
    pack(&p).take_planes()
}

/// Pack a planar picture: 8-bit to NV12, deeper to P010. 4:2:2 and 4:4:4
/// chroma is filtered down to 4:2:0 (rows averaged in pairs, 4:4:4 columns
/// with a 1-2-1 tap); monochrome gets neutral chroma.
pub(crate) fn pack(p: &Planar<'_>) -> Packed {
    let (w, h) = (p.width, p.height);
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let (sx, sy) = p.chroma.shifts();
    let high = p.bit_depth > 8;
    let bps = if high { 2 } else { 1 };
    let shift = if high { 16 - p.bit_depth.min(16) } else { 0 };
    let y_stride = w * bps;
    let uv_stride = cw * 2 * bps;

    // Both planes come from the frame pool (`VideoFrame` hands them back
    // on drop), so a steady stream reuses the same few already-faulted
    // buffers: no zero-fill, no page faults. 8-bit luma rows are plain
    // copies appended to an empty buffer (one memcpy without stride
    // padding); deep samples are shifted straight into a writable one.
    let y_plane = if high {
        let mut y_plane = crate::pool::take_plane_writable(y_stride * h);
        if y_stride > 0 {
            for (r, out) in y_plane.chunks_exact_mut(y_stride).enumerate() {
                shift_row_16(out, &p.planes[0][r * p.strides[0]..][..y_stride], shift);
            }
        }
        y_plane
    } else {
        copy_rows(p.planes[0], p.strides[0], h, y_stride)
    };

    let mut uv_plane = crate::pool::take_plane_writable(uv_stride * ch);
    if p.chroma == Chroma::Mono {
        if high {
            let mid = (1u16 << (p.bit_depth.min(16) - 1)) << shift;
            for o in uv_plane.chunks_exact_mut(2) {
                o.copy_from_slice(&mid.to_le_bytes());
            }
        } else {
            uv_plane.fill(128);
        }
    } else {
        // Source chroma rows for output row r: r for 4:2:0, the average of
        // 2r and 2r + 1 otherwise (the last row repeats for odd heights).
        let src_cw = (w + (1 << sx) - 1) >> sx;
        let src_ch = (h + (1 << sy) - 1) >> sy;
        let row_bytes = src_cw * bps;
        let (mut u_avg, mut v_avg) = if sy == 0 {
            (vec![0u8; row_bytes], vec![0u8; row_bytes])
        } else {
            (Vec::new(), Vec::new())
        };
        for (r, out) in uv_plane.chunks_exact_mut(uv_stride.max(1)).enumerate() {
            let (u_row, v_row) = if sy == 1 {
                (
                    &p.planes[1][r * p.strides[1]..][..row_bytes],
                    &p.planes[2][r * p.strides[2]..][..row_bytes],
                )
            } else {
                let (a, b) = (2 * r, (2 * r + 1).min(src_ch.saturating_sub(1)));
                for (avg, plane, stride) in [
                    (&mut u_avg, p.planes[1], p.strides[1]),
                    (&mut v_avg, p.planes[2], p.strides[2]),
                ] {
                    let top = &plane[a * stride..][..row_bytes];
                    let bottom = &plane[b * stride..][..row_bytes];
                    average_rows(avg, top, bottom, high);
                }
                (&u_avg[..], &v_avg[..])
            };
            match (sx == 1, high) {
                (true, true) => interleave_row_16(out, u_row, v_row, shift),
                (true, false) => interleave_row_8(out, u_row, v_row),
                (false, true) => downsample_interleave_row_16(out, u_row, v_row, shift),
                (false, false) => downsample_interleave_row_8(out, u_row, v_row),
            }
        }
    }

    Packed {
        format: if high {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        y_plane,
        y_stride: y_stride as u32,
        uv_plane,
        uv_stride: uv_stride as u32,
    }
}

/// Copy `rows` rows of `row_bytes` out of a strided plane, without
/// zero-filling the output first.
fn copy_rows(src: &[u8], stride: usize, rows: usize, row_bytes: usize) -> Vec<u8> {
    let mut out = crate::pool::take_plane_empty(rows * row_bytes);
    if stride == row_bytes {
        out.extend_from_slice(&src[..rows * row_bytes]);
        return out;
    }
    for r in 0..rows {
        out.extend_from_slice(&src[r * stride..][..row_bytes]);
    }
    out
}

/// Pack a semi-planar picture (NV12, or P010-style 16-bit words with the
/// value already in the high bits): a straight copy of both planes with
/// tight strides.
///
/// # Safety
/// The pointers and strides must describe a live two-plane picture of
/// this size: `height` luma rows of `width` samples, then `ceil(height /
/// 2)` rows of `ceil(width / 2)` interleaved chroma pairs, 16-bit samples
/// when `high`.
unsafe fn pack_semi_planar_raw(
    width: usize,
    height: usize,
    high: bool,
    ptrs: [*const u8; 2],
    strides: [isize; 2],
) -> Result<Packed> {
    let bps = if high { 2 } else { 1 };
    let y_row = width * bps;
    let uv_row = width.div_ceil(2) * 2 * bps;
    let ch = height.div_ceil(2);
    // SAFETY: forwarded to the caller.
    let y = unsafe { plane_slice(ptrs[0], strides[0], height, y_row) }
        .ok_or_else(|| decode_error("decoder returned an unusable luma plane"))?;
    // SAFETY: forwarded to the caller.
    let uv = unsafe { plane_slice(ptrs[1], strides[1], ch, uv_row) }
        .ok_or_else(|| decode_error("decoder returned an unusable chroma plane"))?;
    Ok(Packed {
        format: if high {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        y_plane: copy_rows(y, strides[0] as usize, height, y_row),
        y_stride: y_row as u32,
        uv_plane: copy_rows(uv, strides[1] as usize, ch, uv_row),
        uv_stride: uv_row as u32,
    })
}

/// Assemble a [`VideoFrame`] from a packed picture.
fn make_frame(
    mut packed: Packed,
    width: u32,
    height: u32,
    pts_secs: f64,
    color: PictureColor,
) -> VideoFrame {
    let (y_plane, uv_plane) = packed.take_planes();
    VideoFrame {
        width,
        height,
        pts_secs,
        format: packed.format,
        color_space: color.color_space,
        transfer: color.transfer,
        color_range: color.color_range,
        hdr_metadata: color.hdr_metadata,
        sar: color.sar,
        rotation_deg: color.rotation_deg,
        y_plane,
        y_stride: packed.y_stride,
        uv_plane,
        uv_stride: packed.uv_stride,
        chroma_location: color.chroma_location,
        dovi: None,
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the packers, plus live tests that encode short clips
    //! with `ffmpeg`, demux them with the crate's own demuxers, decode them
    //! with each library and compare every frame with FFmpeg's decode.
    //! Live tests skip (with a message) when ffmpeg, an encoder or a
    //! library is missing, unless `VEYLO_REQUIRE_SWDEC=1` is set.

    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::{ColorRange, Packet, TrackKind, TransferFunction};

    // ---- packing -------------------------------------------------------

    #[test]
    fn i420_to_nv12_interleaves_and_drops_stride_padding() {
        // 5x3 picture, strides padded to 8 (luma) and 4 (chroma).
        let (w, h) = (5usize, 3usize);
        let y: Vec<u8> = (0..8 * h as u8).collect();
        let u: Vec<u8> = (100..108).collect();
        let v: Vec<u8> = (200..208).collect();
        let (yp, uv) = i420_to_nv12(w, h, (&y, 8), (&u, 4), (&v, 4));
        assert_eq!(
            yp,
            vec![0, 1, 2, 3, 4, 8, 9, 10, 11, 12, 16, 17, 18, 19, 20]
        );
        // ceil(5/2) = 3 chroma columns, ceil(3/2) = 2 rows.
        assert_eq!(
            uv,
            vec![100, 200, 101, 201, 102, 202, 104, 204, 105, 205, 106, 206]
        );
    }

    /// The vector row packers match the plain scalar definitions bit for
    /// bit, at every length (whole blocks plus tails), unaligned offsets,
    /// every P010 shift and with uneven input lengths.
    #[test]
    fn vector_rows_match_scalar_reference() {
        fn ref_8(out: &mut [u8], u: &[u8], v: &[u8]) {
            for ((o, &u), &v) in out.chunks_exact_mut(2).zip(u).zip(v) {
                o[0] = u;
                o[1] = v;
            }
        }
        fn ref_shift(out: &mut [u8], src: &[u8], shift: u32) {
            for (o, s) in out.chunks_exact_mut(2).zip(src.chunks_exact(2)) {
                let v = u16::from_le_bytes([s[0], s[1]]) << shift;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
        fn ref_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) {
            for ((o, u), v) in out
                .chunks_exact_mut(4)
                .zip(u.chunks_exact(2))
                .zip(v.chunks_exact(2))
            {
                let u = u16::from_le_bytes([u[0], u[1]]) << shift;
                let v = u16::from_le_bytes([v[0], v[1]]) << shift;
                o[..2].copy_from_slice(&u.to_le_bytes());
                o[2..].copy_from_slice(&v.to_le_bytes());
            }
        }
        let mut seed = 0x1234_5678u32;
        let src: Vec<u8> = (0..8192)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        for n in (0..80).chain([127, 128, 129, 255, 256, 257, 960, 1921]) {
            for off in [0usize, 1, 3] {
                let u = &src[off..off + n];
                let v = &src[off + 500..off + 500 + n];
                let (mut a, mut b) = (vec![0xaa; 2 * n + off], vec![0xaa; 2 * n + off]);
                interleave_row_8(&mut a[off..], u, v);
                ref_8(&mut b[off..], u, v);
                assert_eq!(a, b, "interleave_row_8 n={n} off={off}");
                // A short V row bounds the output like the zip did.
                let (mut a, mut b) = (vec![0xaa; 2 * n], vec![0xaa; 2 * n]);
                interleave_row_8(&mut a, u, &v[..n / 2]);
                ref_8(&mut b, u, &v[..n / 2]);
                assert_eq!(a, b, "interleave_row_8 short n={n}");
                for shift in [0u32, 4, 6, 7, 15] {
                    let s16 = &src[off..off + 2 * n];
                    let (mut a, mut b) = (vec![0x55; 2 * n + 1], vec![0x55; 2 * n + 1]);
                    shift_row_16(&mut a[1..], s16, shift);
                    ref_shift(&mut b[1..], s16, shift);
                    assert_eq!(a, b, "shift_row_16 n={n} off={off} shift={shift}");
                    let u16s = &src[off..off + 2 * n];
                    let v16s = &src[off + 1000..off + 1000 + 2 * n];
                    let (mut a, mut b) = (vec![0x55; 4 * n + 3], vec![0x55; 4 * n + 3]);
                    interleave_row_16(&mut a[3..], u16s, v16s, shift);
                    ref_16(&mut b[3..], u16s, v16s, shift);
                    assert_eq!(a, b, "interleave_row_16 n={n} off={off} shift={shift}");
                }
            }
        }
    }

    #[test]
    fn downsampled_444_chroma_filters_neighbours() {
        // A flat row stays flat; a lone spike spreads 1/4 to each side.
        let mut out = [0u8; 8];
        downsample_interleave_row_8(&mut out, &[100; 8], &[200; 8]);
        assert_eq!(out, [100, 200, 100, 200, 100, 200, 100, 200]);
        // Pair k centres on sample 2k: u = [0, 0, 0, 80, 0, 0, 0, 0].
        let u = [0, 0, 0, 80, 0, 0, 0, 0];
        downsample_interleave_row_8(&mut out, &u, &[128; 8]);
        assert_eq!(out, [0, 128, 20, 128, 20, 128, 0, 128]);
        // Odd width: the last sample repeats past the edge.
        let mut out = [0u8; 4];
        downsample_interleave_row_8(&mut out, &[10, 20, 30], &[40, 40, 40]);
        assert_eq!(
            out,
            [(10 * 3 + 20 + 2) / 4, 40, (20 + 2 * 30 + 30 + 2) / 4, 40]
        );
        // 16-bit: the same filter, then shifted to P010's top bits.
        let le = |v: &[u16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
        let mut out = [0u8; 8];
        downsample_interleave_row_16(&mut out, &le(&[0, 0, 0, 800]), &le(&[512; 4]), 6);
        assert_eq!(out.to_vec(), le(&[0, 512 << 6, 200 << 6, 512 << 6]));
        // Short outputs bound the pair count.
        let mut out = [0xaau8; 6];
        downsample_interleave_row_8(&mut out[..2], &[1; 300], &[2; 300]);
        assert_eq!(out, [1, 2, 0xaa, 0xaa, 0xaa, 0xaa]);
    }

    #[test]
    fn nv21_pair_swap_matches_scalar() {
        let src: Vec<u8> = (0..5000u32)
            .map(|i| (i.wrapping_mul(2_246_822_519) >> 11) as u8)
            .collect();
        for n in (0..70).chain([127, 128, 129, 1919, 1920, 3840, 4097]) {
            for off in [0usize, 1, 7] {
                let s = &src[off..off + n];
                let (mut a, mut b) = (vec![0xcc; n + 2], vec![0xcc; n + 2]);
                swap_pairs_row_8(&mut a[1..n + 1], s);
                for (o, p) in b[1..n + 1].chunks_exact_mut(2).zip(s.chunks_exact(2)) {
                    o[0] = p[1];
                    o[1] = p[0];
                }
                assert_eq!(a, b, "n={n} off={off}");
            }
        }
    }

    /// On x86_64 the AVX2 bodies (when the CPU has AVX2) must equal the
    /// SSE2 ones they replace, block for block.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_rows_match_sse2() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            eprintln!("skipping: no AVX2");
            return;
        }
        let src: Vec<u8> = (0..16384u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for n in [0usize, 15, 16, 31, 32, 33, 64, 100, 960, 1920, 4096] {
            let (u, v) = (&src[..n], &src[5000..5000 + n]);
            let (mut a, mut b) = (vec![0u8; 2 * n], vec![0u8; 2 * n]);
            let done = unsafe { simd::avx2::interleave_8(&mut a, u, v) };
            simd::sse2_interleave_8(&mut b, u, v);
            assert_eq!(&a[..2 * done], &b[..2 * done], "interleave_8 n={n}");
            for shift in [0u32, 6, 15] {
                let (u, v) = (&src[..2 * n], &src[8000..8000 + 2 * n]);
                let (mut a, mut b) = (vec![0u8; 2 * n], vec![0u8; 2 * n]);
                let done = unsafe { simd::avx2::shift_16(&mut a, u, shift) };
                simd::sse2_shift_16(&mut b, u, shift);
                assert_eq!(&a[..2 * done], &b[..2 * done], "shift_16 n={n}");
                let (mut a, mut b) = (vec![0u8; 4 * n], vec![0u8; 4 * n]);
                let done = unsafe { simd::avx2::interleave_16(&mut a, u, v, shift) };
                simd::sse2_interleave_16(&mut b, u, v, shift);
                assert_eq!(&a[..4 * done], &b[..4 * done], "interleave_16 n={n}");
            }
        }
    }

    #[test]
    fn thread_count_follows_resolution() {
        assert_eq!(threads_for_cores(1, 1920, 1080), 2);
        assert_eq!(threads_for_cores(8, 1920, 1080), 4);
        assert_eq!(threads_for_cores(8, 1920, 1088), 4);
        assert_eq!(threads_for_cores(8, 0, 0), 4);
        assert_eq!(threads_for_cores(3, 3840, 2160), 3);
        assert_eq!(threads_for_cores(16, 3840, 2160), 6);
        assert_eq!(threads_for_cores(16, 2560, 1440), 6);
    }

    /// Pooled planes carry stale bytes from earlier pictures; packing
    /// must overwrite every one of them.
    #[test]
    fn pooled_buffers_are_fully_overwritten() {
        let (w, h) = (640usize, 360usize);
        let le = |n: usize, f: &dyn Fn(usize) -> u16| {
            (0..n).flat_map(|i| f(i).to_le_bytes()).collect::<Vec<u8>>()
        };
        for depth in [8u32, 10] {
            let bps = if depth > 8 { 2 } else { 1 };
            let y = if depth > 8 {
                le(w * h, &|i| (i % 1024) as u16)
            } else {
                (0..w * h).map(|i| (i % 251) as u8).collect()
            };
            let c = if depth > 8 {
                le(w * h / 4, &|i| (i % 1000) as u16)
            } else {
                (0..w * h / 4).map(|i| (i % 241) as u8).collect()
            };
            let p = Planar {
                width: w,
                height: h,
                bit_depth: depth,
                chroma: Chroma::I420,
                planes: [&y, &c, &c],
                strides: [w * bps, w / 2 * bps, w / 2 * bps],
            };
            let first = pack(&p);
            let expect = first.clone();
            // Dirty the buffers, hand them back and pack again.
            let mut dirty = first;
            dirty.y_plane.fill(0xee);
            dirty.uv_plane.fill(0xee);
            drop(dirty);
            for _ in 0..3 {
                assert_eq!(pack(&p), expect, "{depth}-bit");
            }
        }
    }

    #[test]
    fn hbd_to_p010_shifts_into_the_upper_bits() {
        let le = |v: &[u16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let y = le(&[0, 1, 512, 1023]);
        let u = le(&[64, 0]);
        let v = le(&[960, 0]);
        let (yp, uv) = i420_hbd_to_p010(2, 2, 10, (&y, 4), (&u, 2), (&v, 2));
        assert_eq!(yp, le(&[0, 64, 512 << 6, 1023 << 6]));
        assert_eq!(uv, le(&[64 << 6, 960 << 6]));
        // 12-bit shifts by 4.
        let (yp, _) = i420_hbd_to_p010(2, 2, 12, (&le(&[4095, 1, 2, 3]), 4), (&u, 2), (&v, 2));
        assert_eq!(&yp[..2], &(4095u16 << 4).to_le_bytes());
    }

    #[test]
    fn pack_subsamples_422_444_and_fills_mono() {
        let y = [10u8; 16];
        // 4:4:4, 4x4: chroma sample value = 10*row + col.
        let c: Vec<u8> = (0..4)
            .flat_map(|r| (0..4).map(move |c| 10 * r + c))
            .collect();
        let p = Planar {
            width: 4,
            height: 4,
            bit_depth: 8,
            chroma: Chroma::I444,
            planes: [&y, &c, &c],
            strides: [4, 4, 4],
        };
        let out = pack(&p);
        // Rows 2r and 2r + 1 average to 20r + 5 + col; the 1-2-1 column
        // tap keeps a ramp's centre value (column 0 repeats its edge and
        // rounds to the same 5 / 25).
        assert_eq!(out.uv_plane, vec![5, 5, 7, 7, 25, 25, 27, 27]);
        // 4:2:2, 4x4: chroma 2 wide, 4 tall; rows 0+1 and 2+3 average.
        let c: Vec<u8> = (0..4)
            .flat_map(|r| (0..2).map(move |c| 10 * r + c))
            .collect();
        let p = Planar {
            width: 4,
            height: 4,
            bit_depth: 8,
            chroma: Chroma::I422,
            planes: [&y, &c, &c],
            strides: [4, 2, 2],
        };
        assert_eq!(pack(&p).uv_plane, vec![5, 5, 6, 6, 25, 25, 26, 26]);
        let p = Planar {
            width: 4,
            height: 4,
            bit_depth: 8,
            chroma: Chroma::Mono,
            planes: [&y, &[], &[]],
            strides: [4, 0, 0],
        };
        let out = pack(&p);
        assert_eq!(out.format, PixelFormat::Nv12);
        assert!(out.uv_plane.iter().all(|&b| b == 128));
        let y16 = [0u8; 32];
        let p = Planar {
            width: 4,
            height: 4,
            bit_depth: 10,
            chroma: Chroma::Mono,
            planes: [&y16, &[], &[]],
            strides: [8, 0, 0],
        };
        let out = pack(&p);
        assert_eq!(out.format, PixelFormat::P010);
        assert_eq!((out.y_stride, out.uv_stride), (8, 8));
        assert_eq!(&out.uv_plane[..2], &0x8000u16.to_le_bytes());
    }

    /// Packing throughput at 4K (`cargo test --release -- --ignored
    /// pack_4k --nocapture`).
    #[test]
    #[ignore]
    fn pack_4k_throughput() {
        let (w, h) = (3840usize, 2160usize);
        let y: Vec<u8> = (0..w * h * 2)
            .map(|i| (i % 251) as u8 & 0x03 | (i as u8))
            .collect();
        let c: Vec<u8> = (0..w * h / 2).map(|i| (i % 241) as u8).collect();
        for (depth, label) in [(10u32, "10-bit -> P010"), (8, "8-bit -> NV12")] {
            let bps = if depth > 8 { 2 } else { 1 };
            let p = Planar {
                width: w,
                height: h,
                bit_depth: depth,
                chroma: Chroma::I420,
                planes: [
                    &y[..w * h * bps],
                    &c[..w * h / 4 * bps],
                    &c[..w * h / 4 * bps],
                ],
                strides: [w * bps, w / 2 * bps, w / 2 * bps],
            };
            // Min and median of single frames: robust on a busy machine.
            // Each packed frame is dropped (planes back to the pool) like a
            // presented `VideoFrame`.
            let n = 60;
            let mut times = Vec::with_capacity(n);
            let mut sum = 0usize;
            for _ in 0..n {
                let t = std::time::Instant::now();
                let out = pack(&p);
                times.push(t.elapsed().as_secs_f64());
                sum += out.y_plane[w] as usize + out.uv_plane.len();
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "pack 4K {label}: {:.3} ms/frame min, {:.3} ms median ({sum})",
                times[0] * 1e3,
                times[n / 2] * 1e3
            );
        }
    }

    #[test]
    fn planar_from_raw_rejects_bad_planes() {
        let buf = [0u8; 64];
        let ok = unsafe { planar_from_raw(4, 4, 8, Chroma::I420, [buf.as_ptr(); 3], [4, 2, 2]) };
        assert!(ok.is_ok());
        let null = unsafe {
            planar_from_raw(
                4,
                4,
                8,
                Chroma::I420,
                [buf.as_ptr(), std::ptr::null(), buf.as_ptr()],
                [4, 2, 2],
            )
        };
        assert!(null.is_err());
        let narrow =
            unsafe { planar_from_raw(4, 4, 8, Chroma::I420, [buf.as_ptr(); 3], [3, 2, 2]) };
        assert!(narrow.is_err());
    }

    #[test]
    fn seek_floor_and_timestamps() {
        assert!(!below_seek_floor(None, 0.0));
        assert!(below_seek_floor(Some(10.0), 9.99));
        assert!(!below_seek_floor(Some(10.0), 9.9995));
        assert!(!below_seek_floor(Some(10.0), 12.0));
        assert_eq!(pts_to_us(1.234_567_4), 1_234_567);
        assert_eq!(pts_to_us(f64::NAN), 0);
        assert!((us_to_pts(pts_to_us(-0.5)) + 0.5).abs() < 1e-9);
    }

    #[test]
    fn colour_resolution_prefers_bitstream_and_handles_dolby_vision_5() {
        let mut track = test_track(VideoCodec::Hevc);
        track.color_space = Some(ColorSpace::Bt2020);
        track.transfer = Some(TransferFunction::Hlg);
        let s = signal_from_h273(1, 16, false);
        let c = resolve_color(&s, &track, 1080);
        assert_eq!(
            (c.color_space, c.transfer, c.color_range),
            (ColorSpace::Bt709, TransferFunction::Pq, ColorRange::Limited)
        );
        // Unspecified codes fall back to the container, then the SD guess.
        let c = resolve_color(&signal_from_h273(2, 2, false), &track, 480);
        assert_eq!(
            (c.color_space, c.transfer),
            (ColorSpace::Bt2020, TransferFunction::Hlg)
        );
        track.color_space = None;
        assert_eq!(
            resolve_color(&ColorSignal::default(), &track, 480).color_space,
            ColorSpace::Bt601
        );
        track.dolby_vision_profile = Some(5);
        let c = resolve_color(&s, &track, 1080);
        assert_eq!(
            (c.color_space, c.transfer, c.color_range),
            (
                ColorSpace::DolbyVisionIpt,
                TransferFunction::Pq,
                ColorRange::Full
            )
        );
    }

    #[test]
    fn open_software_refuses_unknown_codecs_and_dv5_outside_hevc() {
        assert!(matches!(
            open_software(&test_track(VideoCodec::Unknown("mpeg1".into()))),
            Err(PlayerError::UnsupportedCodec(_))
        ));
        let mut t = test_track(VideoCodec::Av1);
        t.dolby_vision_profile = Some(5);
        assert!(matches!(
            open_software(&t),
            Err(PlayerError::UnsupportedCodec(_))
        ));
    }

    #[test]
    fn probe_lists_only_openable_codecs() {
        let codecs = probe_software();
        eprintln!("software decoders: {codecs:?}");
        for (name, codec) in [
            ("h264", VideoCodec::H264),
            ("hevc", VideoCodec::Hevc),
            ("vp9", VideoCodec::Vp9),
            ("av1", VideoCodec::Av1),
        ] {
            let opened = open_software(&test_track(codec));
            assert_eq!(
                codecs.contains(&name),
                opened.is_ok(),
                "{name}: {:?}",
                opened.err()
            );
        }
    }

    fn test_track(codec: VideoCodec) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 320,
            height: 180,
            fps: 30.0,
            timescale: 1000,
            duration_secs: 1.0,
            extra_data: Vec::new(),
            nal_length_size: 0,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: Default::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
            dolby_vision_base: None,
        }
    }

    // ---- live decoding -------------------------------------------------

    fn require() -> bool {
        std::env::var("VEYLO_REQUIRE_SWDEC").is_ok_and(|v| v == "1")
    }

    fn skip(why: &str) {
        assert!(
            !require(),
            "software decode test required but unavailable: {why}"
        );
        eprintln!("skipping software decode test: {why}");
    }

    fn have_encoder(name: &str) -> bool {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .is_ok_and(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .split_whitespace()
                        .any(|w| w == name)
            })
    }

    struct TempFiles(Vec<PathBuf>);

    impl Drop for TempFiles {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn temp_path(files: &mut TempFiles, ext: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("veylo-swdec-{}-{n}.{ext}", std::process::id()));
        files.0.push(p.clone());
        p
    }

    fn run(cmd: &mut Command) -> bool {
        let Ok(out) = cmd.output() else {
            eprintln!("no ffmpeg here");
            return false;
        };
        if !out.status.success() {
            eprintln!("ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        out.status.success()
    }

    struct Clip {
        packets: Vec<Packet>,
        track: VideoTrackInfo,
        /// FFmpeg's decode: (Y, UV) per frame in display order.
        reference: Vec<(Vec<u8>, Vec<u8>)>,
    }

    /// Encode `secs` of testsrc2 at 320x180 into Matroska with `codec`
    /// and `pix_fmt`, demux it with the crate's demuxer and decode it with
    /// FFmpeg to NV12 / P010 for reference.
    fn make_clip(
        codec_args: &[&str],
        pix_fmt: &str,
        secs: f32,
        files: &mut TempFiles,
    ) -> Option<Clip> {
        let (w, h) = (320usize, 180usize);
        let mkv = temp_path(files, "mkv");
        let raw = temp_path(files, "yuv");
        let ok = run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("testsrc2=size={w}x{h}:rate=30"))
            .args(["-t", &secs.to_string(), "-pix_fmt", pix_fmt])
            .args(codec_args)
            .arg(&mkv));
        // FFmpeg silently falls back to a pixel format the encoder supports
        // (e.g. an 8-bit-only libx265), so check what was really written.
        if !ok || encoded_pix_fmt(&mkv).as_deref() != Some(pix_fmt) {
            return None;
        }
        let high = pix_fmt.contains("10");
        // `unaligned`: a crop on the left to the column, whatever the version.
        assert!(run(Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-flags", "unaligned", "-i"])
            .arg(&mkv)
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                if high { "p010le" } else { "nv12" },
                "-f",
                "rawvideo"
            ])
            .arg(&raw)));
        let bps = if high { 2 } else { 1 };
        let y_size = w * h * bps;
        let uv_size = w.div_ceil(2) * 2 * h.div_ceil(2) * bps;
        let reference = std::fs::read(&raw)
            .unwrap()
            .chunks_exact(y_size + uv_size)
            .map(|c| (c[..y_size].to_vec(), c[y_size..].to_vec()))
            .collect();
        let (packets, track) = demux_video(&mkv);
        Some(Clip {
            packets,
            track,
            reference,
        })
    }

    fn encoded_pix_fmt(path: &Path) -> Option<String> {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=pix_fmt",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(path)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn demux_video(path: &Path) -> (Vec<Packet>, VideoTrackInfo) {
        let mut demuxer = crate::demux::open_file(path).expect("demux clip");
        let track = demuxer.info().video.clone().expect("video track");
        let mut packets = Vec::new();
        while let Some(p) = demuxer.next_packet().expect("read packet") {
            if p.kind == TrackKind::Video && p.track_id == track.track_id {
                packets.push(p);
            }
        }
        (packets, track)
    }

    fn decode_all(dec: &mut dyn VideoDecoder, packets: &[Packet]) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        for p in packets {
            frames.extend(dec.decode(p).expect("decode packet"));
        }
        frames.extend(dec.flush().expect("flush"));
        frames
    }

    fn mean_abs_diff(a: &[u8], b: &[u8], high: bool) -> f64 {
        assert_eq!(a.len(), b.len());
        if a.is_empty() {
            return 0.0;
        }
        if high {
            let s: u64 = a
                .chunks_exact(2)
                .zip(b.chunks_exact(2))
                .map(|(x, y)| {
                    (u16::from_le_bytes([x[0], x[1]]) >> 6)
                        .abs_diff(u16::from_le_bytes([y[0], y[1]]) >> 6) as u64
                })
                .sum();
            s as f64 / (a.len() / 2) as f64
        } else {
            let s: u64 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
            s as f64 / a.len() as f64
        }
    }

    /// Decode the clip and check it against FFmpeg: frame count, size,
    /// format, increasing PTS, pixel match, non-black content; then reset
    /// and decode again (same output), and decode with a seek floor.
    fn check_clip(clip: &Clip, open: Opener, expect_name: &str, expect_format: PixelFormat) {
        let mut dec = open(&clip.track).expect("open software decoder");
        assert_eq!(dec.name(), expect_name);
        let frames = decode_all(dec.as_mut(), &clip.packets);
        assert_eq!(
            frames.len(),
            clip.reference.len(),
            "{expect_name}: frame count vs FFmpeg"
        );
        assert!(frames.len() >= 10, "{expect_name}: too few frames");
        let high = expect_format == PixelFormat::P010;
        for (i, (f, (ry, ruv))) in frames.iter().zip(&clip.reference).enumerate() {
            assert_eq!(
                (f.width, f.height),
                (320, 180),
                "{expect_name} frame {i} size"
            );
            assert_eq!(f.format, expect_format, "{expect_name} frame {i} format");
            assert_eq!(f.y_stride as usize, 320 * if high { 2 } else { 1 });
            let dy = mean_abs_diff(&f.y_plane, ry, high);
            let duv = mean_abs_diff(&f.uv_plane, ruv, high);
            assert!(
                dy < 0.5 && duv < 0.5,
                "{expect_name} frame {i} differs from FFmpeg: Y {dy:.3} UV {duv:.3}"
            );
            let luma_mean = if high {
                f.y_plane
                    .chunks_exact(2)
                    .map(|c| (u16::from_le_bytes([c[0], c[1]]) >> 8) as u64)
                    .sum::<u64>()
                    / (320 * 180)
            } else {
                f.y_plane.iter().map(|&v| v as u64).sum::<u64>() / (320 * 180)
            };
            assert!(
                luma_mean > 30,
                "{expect_name} frame {i} is (nearly) black: mean {luma_mean}"
            );
        }
        for pair in frames.windows(2) {
            assert!(
                pair[1].pts_secs > pair[0].pts_secs,
                "{expect_name}: PTS not increasing: {} then {}",
                pair[0].pts_secs,
                pair[1].pts_secs
            );
        }
        let mut packet_pts: Vec<f64> = clip.packets.iter().map(|p| p.pts_secs).collect();
        packet_pts.sort_by(f64::total_cmp);
        for (f, p) in frames.iter().zip(&packet_pts) {
            assert!(
                (f.pts_secs - p).abs() < 1e-5,
                "{expect_name}: frame PTS {} vs packet PTS {p}",
                f.pts_secs
            );
        }

        // Reset mid-stream, then decode from the start again.
        let half = clip.packets.len() / 2;
        for p in &clip.packets[..half] {
            dec.decode(p).expect("decode before reset");
        }
        dec.reset().expect("reset");
        let again = decode_all(dec.as_mut(), &clip.packets);
        assert_eq!(
            again.len(),
            frames.len(),
            "{expect_name}: frame count after reset"
        );
        assert!(
            again.iter().zip(&frames).all(|(a, b)| a == b),
            "{expect_name}: output after reset differs"
        );

        // Seek floor: pictures before it are dropped, the rest kept.
        dec.reset().expect("reset");
        let floor = packet_pts[packet_pts.len() / 2];
        dec.set_seek_floor(Some(floor));
        let after = decode_all(dec.as_mut(), &clip.packets);
        assert!(!after.is_empty());
        assert!(
            after.iter().all(|f| f.pts_secs >= floor - 0.001),
            "{expect_name}: frame before the seek floor"
        );
        assert_eq!(
            after.len(),
            packet_pts.iter().filter(|&&p| p >= floor - 0.001).count()
        );
    }

    fn live(codec: &str, available: bool, encoder: &str) -> bool {
        if !available {
            skip(&format!("{codec} library not installed"));
            return false;
        }
        if !have_encoder(encoder) {
            skip(&format!("ffmpeg (or its {encoder} encoder) not found"));
            return false;
        }
        true
    }

    #[test]
    fn live_hevc_de265_8bit() {
        if !live("libde265", de265::available(), "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=3:keyint=15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode HEVC");
        assert!(
            !clip.track.extra_data.is_empty(),
            "MKV HEVC should carry hvcC"
        );
        check_clip(&clip, open_de265, "sw-hevc (libde265)", PixelFormat::Nv12);
    }

    #[test]
    fn live_hevc_de265_10bit() {
        if !live("libde265", de265::available(), "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=3:keyint=15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libx265 cannot encode 10-bit");
            return;
        };
        check_clip(&clip, open_de265, "sw-hevc (libde265)", PixelFormat::P010);
    }

    /// A new MaxCLL in mid-stream belongs to the pictures decoded from
    /// there on, not to the earlier ones still waiting to come out.
    #[test]
    fn live_hevc_hdr_metadata_stays_with_its_picture() {
        if !have_encoder("libx265") {
            skip("no libx265");
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=4:b-adapt=0:keyint=60",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode HEVC");
        assert_eq!(clip.track.nal_length_size, 4);
        let mut max_cll_from = |packet: usize, nits: u16| {
            // Prefix SEI, content_light_level_info.
            let mut sei = vec![0x4e, 0x01, 144, 4];
            sei.extend(nits.to_be_bytes());
            sei.extend([0, 100, 0x80]);
            let mut data = (sei.len() as u32).to_be_bytes().to_vec();
            data.extend(sei);
            data.append(&mut clip.packets[packet].data);
            clip.packets[packet].data = data;
        };
        max_cll_from(0, 300);
        max_cll_from(12, 1000);
        let first: Vec<f64> = clip.packets[..12].iter().map(|p| p.pts_secs).collect();

        let mut decoders = Vec::new();
        for (what, there, open) in [
            (
                "libavcodec",
                libavcodec::supports(&VideoCodec::Hevc),
                open_libavcodec as Opener,
            ),
            ("libde265", de265::available(), open_de265),
        ] {
            if there {
                decoders.push(open(&clip.track).expect("open"));
            } else {
                skip(&format!("{what} not installed"));
            }
        }
        #[cfg(target_os = "linux")]
        if let Ok(dec) = crate::hwdec::create_video_decoder(&clip.track) {
            decoders.push(dec);
        }
        for dec in &mut decoders {
            let frames = decode_all(dec.as_mut(), &clip.packets);
            assert_eq!(frames.len(), clip.packets.len(), "{}", dec.name());
            for f in &frames {
                let early = first.iter().any(|t| (t - f.pts_secs).abs() < 1e-4);
                assert_eq!(
                    f.hdr_metadata.max_cll,
                    Some(if early { 300 } else { 1000 }),
                    "{} at {:.3} s",
                    dec.name(),
                    f.pts_secs
                );
            }
        }
    }

    #[test]
    fn live_hevc_dolby_vision_5_is_tagged_ipt() {
        if !live("libde265", de265::available(), "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(
            &["-c:v", "libx265", "-x265-params", "log-level=error"],
            "yuv420p",
            0.4,
            &mut files,
        )
        .expect("encode HEVC");
        clip.track.dolby_vision_profile = Some(5);
        let mut dec = open_de265(&clip.track).expect("open");
        let frames = decode_all(dec.as_mut(), &clip.packets);
        assert!(!frames.is_empty());
        assert!(frames
            .iter()
            .all(|f| f.color_space == ColorSpace::DolbyVisionIpt
                && f.transfer == TransferFunction::Pq
                && f.color_range == ColorRange::Full));
    }

    #[test]
    fn live_vp9_libvpx_8bit() {
        if !live("libvpx", vpx::available(), "libvpx-vp9") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode VP9");
        check_clip(&clip, open_vpx, "sw-vp9 (libvpx)", PixelFormat::Nv12);
    }

    #[test]
    fn live_vp9_libvpx_10bit() {
        if !live("libvpx", vpx::available(), "libvpx-vp9") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                "2",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libvpx cannot encode 10-bit VP9");
            return;
        };
        check_clip(&clip, open_vpx, "sw-vp9 (libvpx)", PixelFormat::P010);
    }

    #[test]
    fn live_av1_dav1d_8bit() {
        if !live("dav1d", dav1d::available(), "libaom-av1") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-usage",
                "realtime",
                "-g",
                "15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode AV1");
        check_clip(&clip, open_dav1d, "sw-av1 (dav1d)", PixelFormat::Nv12);
    }

    #[test]
    fn live_av1_dav1d_10bit() {
        if !live("dav1d", dav1d::available(), "libaom-av1") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-usage",
                "realtime",
                "-g",
                "15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libaom cannot encode 10-bit AV1");
            return;
        };
        check_clip(&clip, open_dav1d, "sw-av1 (dav1d)", PixelFormat::P010);
    }

    // ---- seek pre-roll -------------------------------------------------

    /// Decode a clip in full, then again with a seek floor at frame 75
    /// (2.5 s, mid-GOP): access units nothing depends on are dropped before
    /// the floor (`skipped` counts them), and every picture from the floor
    /// on is bit-identical to the full decode, none missing or added.
    fn check_pre_roll<D: VideoDecoder>(
        label: &str,
        codec_args: &[&str],
        pix_fmt: &str,
        open: impl Fn(&VideoTrackInfo) -> Result<D>,
        skipped: impl Fn(&D) -> u32,
        expect_skips: bool,
    ) {
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(codec_args, pix_fmt, 4.0, &mut files) else {
            skip(&format!("{label}: could not encode the clip"));
            return;
        };
        let mut full_dec = open(&clip.track).expect("open");
        let full = decode_all(&mut full_dec, &clip.packets);
        assert_eq!(full.len(), clip.packets.len(), "{label}: full decode");
        let mut by_pts: Vec<&VideoFrame> = full.iter().collect();
        by_pts.sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
        for k in [75usize, 40, 100] {
            let target = by_pts[k].pts_secs;
            let mut dec = open(&clip.track).expect("open");
            dec.set_seek_floor(Some(target));
            let mut got = Vec::new();
            for p in &clip.packets {
                got.extend(dec.decode(p).expect("decode"));
            }
            let skips = skipped(&dec);
            got.extend(dec.flush().expect("flush"));
            let want: Vec<&VideoFrame> = full
                .iter()
                .filter(|f| !below_seek_floor(Some(target), f.pts_secs))
                .collect();
            eprintln!(
                "{label}: floor {target:.3} s: {skips} access units not decoded, {} pictures out",
                got.len()
            );
            if expect_skips {
                assert!(skips > 0, "{label}: nothing skipped before {target}");
            } else {
                assert_eq!(skips, 0, "{label}: skipped before {target}");
            }
            assert_eq!(got.len(), want.len(), "{label}: pictures from the floor on");
            for (g, w) in got.iter().zip(&want) {
                assert_eq!(g.pts_secs, w.pts_secs, "{label}: output order");
                assert!(
                    g.y_plane == w.y_plane
                        && g.uv_plane == w.uv_plane
                        && (g.format, g.width, g.height, g.y_stride, g.uv_stride)
                            == (w.format, w.width, w.height, w.y_stride, w.uv_stride),
                    "{label}: picture at {:.3} s differs from the full decode",
                    g.pts_secs
                );
            }
        }
    }

    const X264_PYRAMID: &[&str] = &[
        "-c:v",
        "libx264",
        "-x264-params",
        "bframes=3:b-pyramid=normal:ref=4:keyint=60:min-keyint=60:scenecut=0",
    ];
    const X265_PYRAMID: &[&str] = &[
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:bframes=4:b-pyramid=1:ref=4:keyint=60:min-keyint=60:scenecut=0",
    ];
    const X265_TEMPORAL_LAYERS: &[&str] = &[
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:bframes=4:b-pyramid=1:keyint=60:min-keyint=60:scenecut=0:temporal-layers=3",
    ];

    #[test]
    fn live_pre_roll_our_h264() {
        if !live("our H.264", true, "libx264") {
            return;
        }
        let open = |t: &VideoTrackInfo| H264Decoder::new(t);
        // (Of the 120 pictures of the clip.)
        let skipped = |d: &H264Decoder| 120 - d.pictures_made();
        check_pre_roll("ours", X264_PYRAMID, "yuv420p", open, skipped, true);
        let fields = [
            "-c:v",
            "libx264",
            "-x264-params",
            "interlaced=1:bframes=3:b-pyramid=normal:ref=4:keyint=60:min-keyint=60:scenecut=0",
        ];
        check_pre_roll("ours, pairs", &fields, "yuv420p", open, skipped, true);
    }

    #[test]
    fn live_pre_roll_libavcodec_h264() {
        if !lavc(VideoCodec::H264, "libx264") {
            return;
        }
        let open = |t: &VideoTrackInfo| LibavcodecDecoder::new(t);
        let skipped = |d: &LibavcodecDecoder| d.skipped_decodes;
        check_pre_roll("lavc-h264", X264_PYRAMID, "yuv420p", open, skipped, true);
        // Every picture a reference: nothing to drop.
        check_pre_roll(
            "lavc-h264-ip",
            &[
                "-c:v",
                "libx264",
                "-x264-params",
                "bframes=0:keyint=60:min-keyint=60:scenecut=0",
            ],
            "yuv420p",
            open,
            skipped,
            false,
        );
    }

    #[test]
    fn live_pre_roll_libavcodec_hevc() {
        if !lavc(VideoCodec::Hevc, "libx265") {
            return;
        }
        let open = |t: &VideoTrackInfo| LibavcodecDecoder::new(t);
        let skipped = |d: &LibavcodecDecoder| d.skipped_decodes;
        check_pre_roll("lavc-hevc", X265_PYRAMID, "yuv420p", open, skipped, true);
        check_pre_roll(
            "lavc-hevc-tl",
            X265_TEMPORAL_LAYERS,
            "yuv420p",
            open,
            skipped,
            true,
        );
        check_pre_roll(
            "lavc-hevc-10",
            X265_PYRAMID,
            "yuv420p10le",
            open,
            skipped,
            true,
        );
    }

    #[test]
    fn live_pre_roll_de265() {
        if !live("libde265", de265::available(), "libx265") {
            return;
        }
        let open = |t: &VideoTrackInfo| De265Decoder::new(t);
        let skipped = |d: &De265Decoder| d.skipped_decodes;
        check_pre_roll("de265", X265_PYRAMID, "yuv420p", open, skipped, true);
        check_pre_roll(
            "de265-tl",
            X265_TEMPORAL_LAYERS,
            "yuv420p",
            open,
            skipped,
            true,
        );
    }

    /// libaom with alt-refs codes shown frames that refresh no slot.
    const AOM_ARGS: &[&str] = &[
        "-c:v",
        "libaom-av1",
        "-cpu-used",
        "8",
        "-g",
        "60",
        "-lag-in-frames",
        "19",
    ];

    #[test]
    fn live_pre_roll_dav1d() {
        if !live("dav1d", dav1d::available(), "libaom-av1") {
            return;
        }
        let open = |t: &VideoTrackInfo| Dav1dDecoder::new(t);
        let skipped = |d: &Dav1dDecoder| d.skipped_decodes;
        check_pre_roll("dav1d", AOM_ARGS, "yuv420p", open, skipped, true);
    }

    #[test]
    fn live_pre_roll_libavcodec_av1() {
        if !lavc(VideoCodec::Av1, "libaom-av1") {
            return;
        }
        let open = |t: &VideoTrackInfo| LibavcodecDecoder::new(t);
        let skipped = |d: &LibavcodecDecoder| d.skipped_decodes;
        check_pre_roll("lavc-av1", AOM_ARGS, "yuv420p", open, skipped, true);
    }

    /// VP9 is never dropped (later frames use the previous frame's motion
    /// vectors and the frame contexts it updates), so the floor only
    /// withholds output; libavcodec's VP9 matches libvpx bit for bit.
    #[test]
    fn live_vp9_libavcodec_matches_libvpx_bit_for_bit() {
        if !lavc(VideoCodec::Vp9, "libvpx-vp9") || !vpx::available() {
            return;
        }
        for (pix_fmt, profile) in [("yuv420p", "0"), ("yuv420p10le", "2")] {
            let mut files = TempFiles(Vec::new());
            let Some(clip) = make_clip(
                &[
                    "-c:v",
                    "libvpx-vp9",
                    "-profile:v",
                    profile,
                    "-deadline",
                    "realtime",
                    "-cpu-used",
                    "8",
                    "-g",
                    "30",
                    "-auto-alt-ref",
                    "1",
                    "-lag-in-frames",
                    "10",
                ],
                pix_fmt,
                2.0,
                &mut files,
            ) else {
                skip(&format!("VP9 {pix_fmt}: could not encode"));
                continue;
            };
            let mut lavc = open_libavcodec(&clip.track).unwrap();
            let mut vpx = open_vpx(&clip.track).unwrap();
            assert_eq!(
                open_software(&clip.track).unwrap().name(),
                "sw-vp9 (libavcodec)"
            );
            let a = decode_all(lavc.as_mut(), &clip.packets);
            let b = decode_all(vpx.as_mut(), &clip.packets);
            assert_eq!(a.len(), b.len(), "VP9 {pix_fmt}: frame count");
            assert!(!a.is_empty());
            for (x, y) in a.iter().zip(&b) {
                assert_eq!(x.pts_secs, y.pts_secs);
                assert_eq!(x.format, y.format);
                assert!(
                    x.y_plane == y.y_plane && x.uv_plane == y.uv_plane,
                    "VP9 {pix_fmt}: libavcodec and libvpx differ at {:.3} s",
                    x.pts_secs
                );
            }
        }
    }

    // ---- libavcodec ----------------------------------------------------

    fn lavc(codec: VideoCodec, encoder: &str) -> bool {
        live("libavcodec", libavcodec::supports(&codec), encoder)
    }

    fn x264_args() -> Vec<&'static str> {
        vec!["-c:v", "libx264", "-bf", "2", "-g", "15"]
    }

    fn x265_args() -> Vec<&'static str> {
        vec![
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:bframes=3:keyint=15",
        ]
    }

    /// The decoders of H.264, ours and the library behind it, if it is there.
    fn h264_openers() -> Vec<(Opener, &'static str)> {
        let library = libavcodec::supports(&VideoCodec::H264);
        let library = library.then_some((open_libavcodec as Opener, "sw-h264 (libavcodec)"));
        std::iter::once((open_h264 as Opener, "sw-h264 (veylo)"))
            .chain(library)
            .collect()
    }

    #[test]
    fn live_h264_8bit() {
        if !live("H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend(["-profile:v", "high"]);
        let clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        for (open, name) in h264_openers() {
            check_clip(&clip, open, name, PixelFormat::Nv12);
        }
        let first = open_software(&clip.track).unwrap();
        assert_eq!(first.name(), "sw-h264 (veylo)");
    }

    /// Whatever a stream makes use of, our pictures are FFmpeg's to the bit.
    #[test]
    fn live_our_h264_is_exact() {
        if !live("our H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        for (pix_fmt, params) in [
            (
                "yuv420p",
                "8x8dct=1:bframes=3:b-pyramid=normal:ref=4:weightp=2:direct=spatial:partitions=all",
            ),
            (
                "yuv420p",
                "cabac=0:8x8dct=1:bframes=2:ref=3:direct=temporal:partitions=all:slices=3",
            ),
            (
                "yuv420p",
                "bframes=2:constrained-intra=1:cqm=jvt:deblock=-2,3:chroma-qp-offset=5",
            ),
            (
                "yuv420p",
                "interlaced=1:8x8dct=1:bframes=3:b-pyramid=normal:ref=4:direct=temporal:partitions=all",
            ),
            (
                "yuv420p",
                "interlaced=1:cabac=0:bframes=2:ref=2:direct=spatial:constrained-intra=1",
            ),
            ("yuv420p", "keyint=1:qp=2"),
            ("yuv420p", "crf=45:bframes=8"),
            ("yuv420p10le", "8x8dct=1:bframes=3:ref=4:partitions=all"),
            ("yuv420p10le", "interlaced=1:cabac=0:bframes=2:ref=3"),
        ] {
            let args = ["-c:v", "libx264", "-x264-params", params];
            let Some(clip) = make_clip(&args, pix_fmt, 0.5, &mut files) else {
                skip(&format!("this libx264 does not encode {pix_fmt} {params}"));
                continue;
            };
            let high = pix_fmt.contains("10");
            let format = if high {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            };
            check_clip(&clip, open_h264, "sw-h264 (veylo)", format);
            let mut dec = open_h264(&clip.track).unwrap();
            let frames = decode_all(dec.as_mut(), &clip.packets);
            for (i, (frame, (y, uv))) in frames.iter().zip(&clip.reference).enumerate() {
                assert!(
                    *frame.y_plane == y[..] && *frame.uv_plane == uv[..],
                    "{pix_fmt} {params}: picture {i}"
                );
            }
        }
    }

    /// A stream without a whole picture after the first one: each mends a
    /// part of it. A jump into it shows nothing until all of it is mended,
    /// and what is right from then on.
    #[test]
    fn live_our_h264_begins_where_a_picture_is_mended_bit_by_bit() {
        if !live("our H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        // A round is 12 pictures long, of those others are made from.
        for (params, round) in [
            ("intra-refresh=1:keyint=12:bframes=0", 12),
            ("intra-refresh=1:keyint=12:bframes=2", 36),
        ] {
            let args = ["-c:v", "libx264", "-x264-params", params];
            let clip = make_clip(&args, "yuv420p", 2.0, &mut files).expect("encode H.264");
            let mut dec = H264Decoder::new(&clip.track).unwrap();
            let full = decode_all(&mut dec, &clip.packets);
            assert_eq!(full.len(), clip.packets.len());
            let mut shown = 0;
            for from in 1..clip.packets.len() - 2 * round.min(12) {
                dec.reset().unwrap();
                let after = decode_all(&mut dec, &clip.packets[from..]);
                for frame in &after {
                    let whole = full.iter().find(|f| f.pts_secs == frame.pts_secs);
                    assert!(whole == Some(frame), "{params}: {} s", frame.pts_secs);
                }
                // (The next round begins within one of them.)
                let waited = full.len() - from - after.len();
                assert!(waited <= 2 * round, "{params} from {from}: {waited}");
                shown += after.len();
            }
            assert!(shown > 100, "{params}: {shown}");
        }
    }

    /// The test picture inside a larger one whose border the stream hides:
    /// it comes out alone, without the hidden columns on its left that
    /// libavcodec keeps when it is not told otherwise.
    #[test]
    fn live_h264_cropped_on_the_left() {
        if !live("H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend([
            "-vf",
            "pad=336:192:2:4:red",
            "-bsf:v",
            "h264_metadata=crop_left=2:crop_right=14:crop_top=4:crop_bottom=8",
        ]);
        let clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        for (open, name) in h264_openers() {
            check_clip(&clip, open, name, PixelFormat::Nv12);
        }
    }

    /// A stream that does not say how far its pictures are reordered: the
    /// first ones are not lost while the decoder finds out.
    #[test]
    fn live_h264_unsaid_reordering_loses_no_picture() {
        /// A Main profile SPS (progressive, POC type 0) without its VUI.
        fn without_vui(nal: &[u8]) -> Vec<u8> {
            let rbsp = bitstream::rbsp_from_ebsp(&nal[1..]);
            let mut r = bitstream::BitReader::new(&rbsp);
            r.skip_bits(24).unwrap(); // profile, constraints, level
            r.read_ue().unwrap(); // seq_parameter_set_id
            r.read_ue().unwrap(); // log2_max_frame_num_minus4
            assert_eq!(r.read_ue().unwrap(), 0, "pic_order_cnt_type");
            r.read_ue().unwrap(); // log2_max_pic_order_cnt_lsb_minus4
            r.read_ue().unwrap(); // max_num_ref_frames
            r.read_flag().unwrap(); // gaps_in_frame_num_value_allowed_flag
            r.read_ue().unwrap(); // pic_width_in_mbs_minus1
            r.read_ue().unwrap(); // pic_height_in_map_units_minus1
            assert!(r.read_flag().unwrap(), "frame_mbs_only_flag");
            r.read_flag().unwrap(); // direct_8x8_inference_flag
            if r.read_flag().unwrap() {
                for _ in 0..4 {
                    r.read_ue().unwrap(); // frame_crop_*_offset
                }
            }
            let mut w = bitstream::BitWriter::default();
            w.copy(&mut bitstream::BitReader::new(&rbsp), r.position())
                .unwrap();
            assert!(r.read_flag().unwrap(), "x264 writes a VUI");
            w.bit(false); // vui_parameters_present_flag
            w.bit(true); // rbsp_stop_one_bit
            let mut out = vec![nal[0]];
            bitstream::ebsp_from_rbsp(&w.into_bytes(), &mut out);
            out
        }

        if !live("H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        // B pictures that others refer to: two pictures wait at a time.
        let args = [
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
            "-x264-params",
            "keyint=16:bframes=3:b-adapt=0:b-pyramid=normal",
        ];
        let mut clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        let cfg = bitstream::AvccConfig::parse(&clip.track.extra_data).unwrap();
        let mut avcc = clip.track.extra_data[..5].to_vec();
        for (count, nals) in [
            (0xe0, vec![without_vui(&cfg.sps[0])]),
            (0x00, vec![cfg.pps[0].clone()]),
        ] {
            avcc.push(count | nals.len() as u8);
            for nal in nals {
                avcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                avcc.extend_from_slice(&nal);
            }
        }
        clip.track.extra_data = avcc;
        for (open, name) in h264_openers() {
            check_clip(&clip, open, name, PixelFormat::Nv12);
        }
    }

    #[test]
    fn live_h264_10bit() {
        if !live("H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend(["-profile:v", "high10"]);
        let Some(clip) = make_clip(&args, "yuv420p10le", 1.0, &mut files) else {
            skip("this ffmpeg's libx264 cannot encode 10-bit");
            return;
        };
        for (open, name) in h264_openers() {
            check_clip(&clip, open, name, PixelFormat::P010);
        }
    }

    #[test]
    fn live_hevc_libavcodec_8bit() {
        if !lavc(VideoCodec::Hevc, "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(&x265_args(), "yuv420p", 1.0, &mut files).expect("encode HEVC");
        assert!(
            !clip.track.extra_data.is_empty(),
            "MKV HEVC should carry hvcC"
        );
        check_clip(
            &clip,
            open_libavcodec,
            "sw-hevc (libavcodec)",
            PixelFormat::Nv12,
        );
        assert_eq!(
            open_software(&clip.track).unwrap().name(),
            "sw-hevc (libavcodec)"
        );
    }

    #[test]
    fn live_hevc_libavcodec_10bit() {
        if !lavc(VideoCodec::Hevc, "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(&x265_args(), "yuv420p10le", 1.0, &mut files) else {
            skip("this ffmpeg's libx265 cannot encode 10-bit");
            return;
        };
        check_clip(
            &clip,
            open_libavcodec,
            "sw-hevc (libavcodec)",
            PixelFormat::P010,
        );
    }

    /// Raw Annex B packets with no configuration record (an MPEG-TS style
    /// track): parameter sets arrive in-band.
    #[test]
    fn live_hevc_libavcodec_annexb_without_hvcc() {
        if !lavc(VideoCodec::Hevc, "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(&x265_args(), "yuv420p", 1.0, &mut files).expect("encode HEVC");
        let cfg = bitstream::hevc::HvccConfig::parse(&clip.track.extra_data).unwrap();
        let mut ps = Vec::new();
        for nal in cfg.parameter_sets() {
            ps.extend_from_slice(&[0, 0, 0, 1]);
            ps.extend_from_slice(&nal);
        }
        for p in &mut clip.packets {
            let nals = bitstream::split_avcc_nals(&p.data, cfg.nal_length_size).unwrap();
            let mut annexb = if p.is_keyframe {
                ps.clone()
            } else {
                Vec::new()
            };
            for nal in nals {
                annexb.extend_from_slice(&[0, 0, 0, 1]);
                annexb.extend_from_slice(nal);
            }
            p.data = annexb;
        }
        clip.track.extra_data.clear();
        clip.track.nal_length_size = 0;
        check_clip(
            &clip,
            open_libavcodec,
            "sw-hevc (libavcodec)",
            PixelFormat::Nv12,
        );
    }

    /// H.264 of a kind ours has not is told before the film begins where the
    /// container says it, and goes to a library in the middle of it otherwise.
    #[test]
    fn h264_of_another_kind_goes_to_a_library() {
        if !live("our H.264", true, "libx264") {
            return;
        }
        let library = libavcodec::supports(&VideoCodec::H264);
        let mut files = TempFiles(Vec::new());
        for (pix_fmt, ours) in [("yuv420p", true), ("yuv422p", false), ("yuv444p", false)] {
            let args = ["-c:v", "libx264", "-bf", "0"];
            let Some(clip) = make_clip(&args, pix_fmt, 0.5, &mut files) else {
                skip("this libx264 does not encode it");
                continue;
            };
            let opened = open_h264(&clip.track);
            assert_eq!(opened.is_ok(), ours, "{pix_fmt}");
            assert_eq!(
                open_software(&clip.track).is_ok(),
                ours || library,
                "{pix_fmt}"
            );
            // Without a record the first keyframe tells.
            let mut track = clip.track.clone();
            let sets = bitstream::TrackUnits::of(&track).unwrap().annexb(|_| true);
            track.extra_data.clear();
            let mut packets = clip.packets.clone();
            for p in &mut packets {
                p.data = bitstream::avcc_to_annexb(&p.data, 4).unwrap();
            }
            packets[0].data = [sets, packets[0].data.clone()].concat();
            let mut dec = open_h264(&track).unwrap();
            if ours || library {
                let frames = decode_all(dec.as_mut(), &packets);
                assert_eq!(frames.len(), packets.len(), "{pix_fmt}");
                assert_eq!(dec.name() == "sw-h264 (veylo)", ours, "{pix_fmt}");
            } else {
                let refused = dec.decode(&packets[0]);
                assert!(matches!(refused, Err(PlayerError::UnsupportedCodec(_))));
            }
        }
    }

    /// MPEG-2 says its shape in the stream, and a transport stream nowhere
    /// else: 16:9 on 720x576 must not come out thin.
    #[test]
    fn the_shape_of_mpeg2_pictures_comes_with_them() {
        if !lavc(VideoCodec::Unknown("mpeg2".into()), "mpeg2video") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        for (size, aspect, want) in [("720x576", "16:9", (64, 45)), ("720x576", "4:3", (16, 15))] {
            let ts = temp_path(&mut files, "ts");
            assert!(run(Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i"
                ])
                .arg(format!("testsrc=size={size}:rate=25"))
                .args(["-t", "0.4", "-c:v", "mpeg2video", "-aspect", aspect])
                .arg(&ts)));
            let (packets, track) = demux_video(&ts);
            let mut dec = open_software(&track).expect("open MPEG-2");
            let frames = decode_all(dec.as_mut(), &packets);
            assert!(!frames.is_empty());
            assert!(
                frames.iter().all(|f| f.sar == want),
                "{aspect}: {:?}",
                frames[0].sar
            );
        }
    }

    /// The headers of a VC-1 stream, which its decoder wants when it opens.
    const VC1_HEADERS: [u8; 41] = [
        0, 0, 1, 0x0f, 0xdb, 0xfe, 0x3b, 0xf2, 0x1b, 0xca, 0x3b, 0xf8, 0x86, 0xf1, 0x80, 0xca,
        0x02, 0x02, 0x03, 0x09, 0xa5, 0xb8, 0xd7, 0x07, 0xfc, 0, 0, 1, 0x0e, 0x5a, 0xc7, 0xfc,
        0xef, 0xc8, 0x6c, 0x40, 0, 0, 1, 0x0d, 0x11,
    ];

    #[test]
    fn vc1_opens_with_the_headers_of_its_container_or_first_packet() {
        let codec = VideoCodec::Unknown("vc1".into());
        if !libavcodec::supports(&codec) {
            skip("this libavcodec has no VC-1");
            return;
        }
        let headers = &VC1_HEADERS[..36];
        // Matroska (after its reader took the BITMAPINFOHEADER off), MP4
        // (seven bytes of the box before them), a transport stream (none).
        for extra in [
            headers.to_vec(),
            [&[0xc0, 0, 0, 0, 0, 0, 0][..], headers].concat(),
            vec![],
        ] {
            let mut track = test_track(codec.clone());
            track.extra_data = extra;
            let mut dec = open_software(&track).unwrap();
            assert_eq!(dec.name(), "sw-vc1 (libavcodec)");
            assert!(dec.flush().unwrap().is_empty());
            dec.reset().unwrap();
        }
        // Headers no decoder can use are an error when it opens.
        let mut track = test_track(codec);
        track.extra_data = [&[0, 0, 1, 0x0f][..], &[0; 8], &[0, 0, 1, 0x0e, 0]].concat();
        assert!(open_software(&track).is_err());
    }

    /// `VEYLO_VC1_SAMPLES`: a folder with VC-1 streams (FFmpeg's test suite
    /// has some). Each is put into Matroska and a transport stream and must
    /// come out as FFmpeg decodes it.
    #[test]
    #[ignore = "needs VC-1 samples"]
    fn vc1_samples_decode_like_ffmpeg() {
        let folder = std::env::var("VEYLO_VC1_SAMPLES").expect("VEYLO_VC1_SAMPLES");
        for sample in std::fs::read_dir(folder).unwrap().flatten() {
            let mut files = TempFiles(Vec::new());
            let ffmpeg = || {
                let mut c = Command::new("ffmpeg");
                c.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]);
                c
            };
            for container in ["mkv", "ts"] {
                let (film, raw) = (
                    temp_path(&mut files, container),
                    temp_path(&mut files, "yuv"),
                );
                assert!(run(ffmpeg()
                    .arg(sample.path())
                    .args(["-c", "copy"])
                    .arg(&film)));
                assert!(run(ffmpeg()
                    .arg(&film)
                    .args([
                        "-fps_mode",
                        "passthrough",
                        "-pix_fmt",
                        "nv12",
                        "-f",
                        "rawvideo"
                    ])
                    .arg(&raw)));
                let (packets, track) = demux_video(&film);
                assert_eq!(track.codec, VideoCodec::Unknown("vc1".into()));
                let mut dec = open_software(&track).expect("open VC-1");
                let mut frames = Vec::new();
                for p in &packets {
                    frames.extend(dec.decode(p).unwrap_or_default());
                }
                frames.extend(dec.flush().unwrap());
                let (w, h) = (frames[0].width as usize, frames[0].height as usize);
                let reference = std::fs::read(&raw).unwrap();
                let want: Vec<&[u8]> = reference.chunks_exact(w * h * 3 / 2).collect();
                let same = frames
                    .iter()
                    .zip(&want)
                    .filter(|(f, r)| f.y_plane == r[..w * h] && f.uv_plane == r[w * h..])
                    .count();
                eprintln!(
                    "{:?} in {container}: {} pictures of {}, {same} the same",
                    sample.file_name(),
                    frames.len(),
                    want.len()
                );
                assert_eq!((frames.len(), same), (want.len(), want.len()));
            }
        }
    }

    /// Some Matroska files have Annex B parameter sets where the `avcC` or
    /// `hvcC` record belongs, and packets like them.
    #[test]
    fn live_annexb_parameter_sets_in_place_of_the_record() {
        let hevc: [(Opener, &'static str, bool); 2] = [
            (
                open_libavcodec,
                "sw-hevc (libavcodec)",
                libavcodec::supports(&VideoCodec::Hevc),
            ),
            (open_de265, "sw-hevc (libde265)", de265::available()),
        ];
        let hevc = hevc.into_iter().filter(|o| o.2).map(|o| (o.0, o.1));
        for (args, openers) in [
            (x264_args(), h264_openers()),
            (x265_args(), hevc.collect::<Vec<_>>()),
        ] {
            let mut files = TempFiles(Vec::new());
            let Some(mut clip) = make_clip(&args, "yuv420p", 0.5, &mut files) else {
                skip("no encoder");
                continue;
            };
            clip.track.extra_data = bitstream::TrackUnits::of(&clip.track)
                .unwrap()
                .annexb(|_| true);
            clip.track.nal_length_size = 0;
            for p in &mut clip.packets {
                p.data = bitstream::avcc_to_annexb(&p.data, 4).unwrap();
            }
            for (open, name) in openers {
                check_clip(&clip, open, name, PixelFormat::Nv12);
            }
        }
    }

    #[test]
    fn live_hevc_libavcodec_dolby_vision_5_is_tagged_ipt() {
        if !lavc(VideoCodec::Hevc, "libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(&x265_args(), "yuv420p", 0.4, &mut files).expect("encode HEVC");
        clip.track.dolby_vision_profile = Some(5);
        let mut dec = open_libavcodec(&clip.track).expect("open");
        let frames = decode_all(dec.as_mut(), &clip.packets);
        assert!(!frames.is_empty());
        assert!(frames
            .iter()
            .all(|f| f.color_space == ColorSpace::DolbyVisionIpt
                && f.transfer == TransferFunction::Pq
                && f.color_range == ColorRange::Full));
    }

    /// A seek: reset mid-stream, then decode from a later keyframe on.
    #[test]
    fn live_h264_reset_and_resume_at_a_keyframe() {
        if !live("H.264", true, "libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(&x264_args(), "yuv420p", 2.0, &mut files).expect("encode H.264");
        for (open, _) in h264_openers() {
            check_resume(&clip, open(&clip.track).unwrap());
        }
    }

    fn check_resume(clip: &Clip, mut dec: Box<dyn VideoDecoder>) {
        let full = decode_all(dec.as_mut(), &clip.packets);
        let key = clip
            .packets
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, p)| p.is_keyframe)
            .map(|(i, _)| i)
            .expect("a second keyframe");
        for p in &clip.packets[..key + 3] {
            dec.decode(p).unwrap();
        }
        dec.reset().unwrap();
        let resumed = decode_all(dec.as_mut(), &clip.packets[key..]);
        let key_pts = clip.packets[key].pts_secs;
        let expected: Vec<&VideoFrame> = full
            .iter()
            .filter(|f| f.pts_secs >= key_pts - 1e-6)
            .collect();
        assert_eq!(resumed.len(), expected.len(), "frames after the keyframe");
        assert!(resumed.iter().zip(&expected).all(|(a, b)| a == *b));
        assert!(resumed.windows(2).all(|w| w[1].pts_secs > w[0].pts_secs));
    }

    #[test]
    fn live_vp9_libavcodec_10bit() {
        if !lavc(VideoCodec::Vp9, "libvpx-vp9") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                "2",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libvpx cannot encode 10-bit VP9");
            return;
        };
        check_clip(
            &clip,
            open_libavcodec,
            "sw-vp9 (libavcodec)",
            PixelFormat::P010,
        );
    }

    #[test]
    fn live_av1_libavcodec_8bit() {
        if !lavc(VideoCodec::Av1, "libaom-av1") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-usage",
                "realtime",
                "-g",
                "15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode AV1");
        check_clip(
            &clip,
            open_libavcodec,
            "sw-av1 (libavcodec)",
            PixelFormat::Nv12,
        );
    }

    fn encode_and_decode_legacy(
        encoder: &str,
        ext: &str,
        codec_args: &[&str],
        want_codec: &str,
        want_decoder: &str,
    ) {
        if !have_encoder(encoder) {
            skip(&format!("no {encoder}"));
            return;
        }
        let mut files = TempFiles(Vec::new());
        let path = temp_path(&mut files, ext);
        let ok = run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25",
                "-frames:v",
                "8",
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                encoder,
            ])
            .args(codec_args)
            .arg(&path));
        assert!(ok, "ffmpeg failed to encode {encoder} .{ext}");
        let (packets, track) = demux_video(&path);
        assert!(
            !packets.is_empty(),
            "no video packets demuxed from {encoder} .{ext}"
        );
        assert_eq!(track.codec, VideoCodec::Unknown(want_codec.into()));
        let mut dec = match open_software(&track) {
            Ok(dec) => dec,
            Err(PlayerError::UnsupportedCodec(e)) => {
                skip(&e);
                return;
            }
            Err(e) => panic!("open_software failed for {want_codec}: {e}"),
        };
        assert_eq!(dec.name(), want_decoder);
        let frames = decode_all(dec.as_mut(), &packets);
        assert!(
            !frames.is_empty(),
            "decoded 0 frames for {encoder} .{ext} via {want_decoder}"
        );
        assert_eq!((frames[0].width, frames[0].height), (160, 120));
        assert_eq!(frames[0].format, PixelFormat::Nv12);
    }

    #[test]
    fn live_legacy_mpeg2_ts_and_mkv() {
        encode_and_decode_legacy(
            "mpeg2video",
            "ts",
            &["-bf", "0"],
            "mpeg2",
            "sw-mpeg2 (libavcodec)",
        );
        encode_and_decode_legacy(
            "mpeg2video",
            "mkv",
            &["-bf", "0"],
            "mpeg2",
            "sw-mpeg2 (libavcodec)",
        );
    }

    #[test]
    fn live_legacy_mpeg4_mp4() {
        encode_and_decode_legacy(
            "mpeg4",
            "mp4",
            &["-bf", "0"],
            "mpeg4",
            "sw-mpeg4 (libavcodec)",
        );
    }

    #[test]
    fn live_legacy_vp8_webm() {
        encode_and_decode_legacy(
            "libvpx",
            "webm",
            &["-b:v", "200k", "-deadline", "realtime"],
            "vp8",
            "sw-vp8 (libavcodec)",
        );
    }

    /// Decode speed of a synthetic 4K HEVC clip through `open_software`
    /// (`cargo test --release -- --ignored hevc_4k --nocapture`).
    /// `VEYLO_BENCH_BITS=10` encodes 10-bit; `VEYLO_BENCH_SECS` the length.
    #[test]
    #[ignore]
    fn live_hevc_4k_decode_fps() {
        if !have_encoder("libx265") {
            skip("no libx265");
            return;
        }
        let ten = std::env::var("VEYLO_BENCH_BITS").as_deref() == Ok("10");
        let secs: f32 = std::env::var("VEYLO_BENCH_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4.0);
        let mut files = TempFiles(Vec::new());
        let mkv = temp_path(&mut files, "mkv");
        assert!(run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i"
            ])
            // Film-like grain keeps the bitrate realistic (testsrc2 alone
            // is nearly free to decode).
            .arg("testsrc2=size=3840x2160:rate=24,noise=alls=8:allf=t")
            .args(["-t", &secs.to_string()])
            .args(["-pix_fmt", if ten { "yuv420p10le" } else { "yuv420p" }])
            .args([
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-b:v",
                "25M",
                // No WPP: only frame threading can spread the work.
                "-x265-params",
                "log-level=error:keyint=48:bframes=3:wpp=0",
            ])
            .arg(&mkv)));
        let want = if ten { "yuv420p10le" } else { "yuv420p" };
        if encoded_pix_fmt(&mkv).as_deref() != Some(want) {
            skip("this ffmpeg's libx265 cannot encode the requested depth");
            return;
        }
        let (packets, track) = demux_video(&mkv);
        let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
        eprintln!(
            "clip: {} frames, {:.1} Mbit/s",
            packets.len(),
            bytes as f64 * 8.0 / secs as f64 / 1e6
        );
        let mut backends: Vec<(&str, Opener)> = vec![("open_software", open_software)];
        if de265::available() {
            backends.push(("libde265", open_de265));
        }
        for (label, open) in backends {
            let mut dec = open(&track).expect("open");
            let t = std::time::Instant::now();
            let frames = decode_all(dec.as_mut(), &packets);
            let dt = t.elapsed().as_secs_f64();
            assert_eq!(frames.len(), packets.len());
            assert_eq!((frames[0].width, frames[0].height), (3840, 2160));
            eprintln!(
                "4K HEVC {}-bit via {label} [{}]: {} frames in {dt:.2}s = {:.1} fps",
                if ten { 10 } else { 8 },
                dec.name(),
                frames.len(),
                frames.len() as f64 / dt
            );
        }
    }
}
