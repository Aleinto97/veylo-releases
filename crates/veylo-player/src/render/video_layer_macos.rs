//! The system video layer under the UI (macOS): an
//! `AVSampleBufferDisplayLayer` that shows decoded `CVPixelBuffer`s as they
//! are. The window server composites the buffer's IOSurface itself, so no
//! pixel is copied or drawn by the app, and the system's colour management
//! turns PQ and HLG pictures into HDR (EDR) output on a screen with
//! headroom, tone-mapping them to whatever headroom there is right now.
//!
//! The layer goes *under* the window's Metal layer (the one wgpu adds to the
//! view's root layer): a black backing layer at the bottom of the root
//! layer, the video layer inside it. The UI above draws over it with alpha,
//! and shows it by leaving the picture's rectangle transparent
//! (`VideoPresenter::under_layer_active` in the app).
//!
//! Objective-C goes through the runtime by hand (`objc_msgSend` cast to each
//! method's C signature): no extra crates. Layer geometry is set on the main
//! thread inside explicit transactions; pictures are enqueued from any
//! thread. What needs no FFI (when the layer is used, what the buffers are
//! tagged with, where the layer sits) is in `hwdec/video_output_macos.rs`.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;

use crate::hwdec::pixel_buffer_macos::PixelBufferImage;
use crate::hwdec::video_output_macos::{LayerRect, ScreenHeadroom};
use crate::hwdec::videotoolbox::ffi::{
    kCFBooleanTrue, CFDictionarySetValue, CFMutableDictionaryRef, CFRelease, CFRetain, CFStringRef,
    CFTypeRef, CMFormatDescriptionRef, CMSampleBufferRef, CMSampleTimingInfo, CVImageBufferRef,
};
use crate::hwdec::videotoolbox::{CMTime, CMTIME_VALID};

type Id = *mut c_void;
type Sel = *mut c_void;
type Bool = i8;

/// `AVQueuedSampleBufferRenderingStatusFailed`.
const STATUS_FAILED: isize = 2;
/// `kCALayerWidthSizable | kCALayerHeightSizable`.
const AUTORESIZE_WIDTH_HEIGHT: u32 = (1 << 1) | (1 << 4);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    #[cfg(target_arch = "x86_64")]
    fn objc_msgSend_stret();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

#[allow(non_upper_case_globals)]
#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVLayerVideoGravityResize: Id;
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[allow(non_upper_case_globals, non_snake_case)]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorBlack: CFStringRef;
    fn CGColorGetConstantColor(name: CFStringRef) -> *mut c_void;
}

#[allow(non_upper_case_globals, non_snake_case)]
#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMSampleAttachmentKey_DisplayImmediately: CFStringRef;
    fn CMVideoFormatDescriptionCreateForImageBuffer(
        allocator: *const c_void,
        image_buffer: CVImageBufferRef,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> i32;
    fn CMVideoFormatDescriptionMatchesImageBuffer(
        description: CMFormatDescriptionRef,
        image_buffer: CVImageBufferRef,
    ) -> u8;
    fn CMSampleBufferCreateReadyWithImageBuffer(
        allocator: *const c_void,
        image_buffer: CVImageBufferRef,
        format_description: CMFormatDescriptionRef,
        sample_timing: *const CMSampleTimingInfo,
        sample_buffer_out: *mut CMSampleBufferRef,
    ) -> i32;
    fn CMSampleBufferGetSampleAttachmentsArray(
        sample_buffer: CMSampleBufferRef,
        create_if_necessary: u8,
    ) -> *const c_void;
}

#[allow(non_snake_case)]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
}

/// Send `$sel` to `$obj`: `objc_msgSend` cast to the method's C signature
/// (receiver, selector, then the arguments as typed here).
macro_rules! msg {
    ($ret:ty, $obj:expr, $sel:literal $(, $ty:ty : $arg:expr)*) => {{
        let send: unsafe extern "C" fn(Id, Sel $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send($obj, sel($sel) $(, $arg)*)
    }};
}

unsafe fn sel(name: &CStr) -> Sel {
    sel_registerName(name.as_ptr())
}

unsafe fn class(name: &CStr) -> Id {
    objc_getClass(name.as_ptr())
}

/// `[layer bounds]`: a struct return, which x86-64 sends differently.
unsafe fn bounds(layer: Id) -> CGRect {
    #[cfg(target_arch = "x86_64")]
    let raw = objc_msgSend_stret as unsafe extern "C" fn();
    #[cfg(not(target_arch = "x86_64"))]
    let raw = objc_msgSend as unsafe extern "C" fn();
    let send: unsafe extern "C" fn(Id, Sel) -> CGRect = std::mem::transmute(raw);
    send(layer, sel(c"bounds"))
}

/// Drains the autoreleased objects of its scope (threads without a run
/// loop have no pool of their own).
struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    fn new() -> Self {
        // SAFETY: plain runtime call, paired with the pop in `drop`.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: the pool pushed in `new`, popped on the same thread.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// A layer change without the implicit quarter-second animation.
struct Transaction;

impl Transaction {
    unsafe fn begin() -> Self {
        let ca = class(c"CATransaction");
        msg!((), ca, c"begin");
        msg!((), ca, c"setDisableActions:", Bool: 1);
        Transaction
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // SAFETY: commits the transaction `begin` opened on this thread.
        unsafe { msg!((), class(c"CATransaction"), c"commit") };
    }
}

unsafe fn is_main_thread() -> bool {
    msg!(Bool, class(c"NSThread"), c"isMainThread") != 0
}

/// The system video layer of one window.
#[derive(Debug)]
pub struct VideoLayer {
    /// The window's content view (retained).
    view: Id,
    /// The black backing layer under the UI (retained).
    backing: Id,
    /// The `AVSampleBufferDisplayLayer` inside it (retained).
    layer: Id,
    /// The description of the last picture's format, reused while it fits.
    format: CMFormatDescriptionRef,
    placed: Option<LayerRect>,
    wants_edr: Option<bool>,
}

// SAFETY: the Objective-C objects are retained and reference counted
// thread-safely. Layer properties are changed on the main thread only
// (`place`, `detach`, checked there) inside explicit transactions; enqueuing
// sample buffers and flushing are allowed from any thread, one at a time
// (`&mut self`).
unsafe impl Send for VideoLayer {}

impl VideoLayer {
    /// Put a video layer under the Metal layer of `ns_view`'s root layer.
    /// The window turns opaque again (a transparent UI surface made it
    /// see-through): the backing layer is black, so nothing behind the
    /// window ever shows.
    ///
    /// # Safety
    /// `ns_view` must be a valid `NSView`; call on the main thread.
    pub unsafe fn attach(ns_view: *mut c_void) -> Result<Self, String> {
        if ns_view.is_null() {
            return Err("the window has no view".into());
        }
        if !is_main_thread() {
            return Err("not on the main thread".into());
        }
        let _pool = AutoreleasePool::new();
        let root = msg!(Id, ns_view, c"layer");
        if root.is_null() {
            return Err("the window's view has no layer".into());
        }
        let layer_class = class(c"AVSampleBufferDisplayLayer");
        if layer_class.is_null() || class(c"CALayer").is_null() {
            return Err("AVSampleBufferDisplayLayer is not available".into());
        }
        let backing = msg!(Id, class(c"CALayer"), c"new");
        let layer = msg!(Id, layer_class, c"new");
        if backing.is_null() || layer.is_null() {
            for object in [backing, layer] {
                if !object.is_null() {
                    CFRelease(object as CFTypeRef);
                }
            }
            return Err("could not create the video layer".into());
        }
        {
            let _transaction = Transaction::begin();
            let black = CGColorGetConstantColor(kCGColorBlack);
            msg!((), backing, c"setBackgroundColor:", *mut c_void: black);
            msg!((), backing, c"setOpaque:", Bool: 1);
            msg!((), backing, c"setFrame:", CGRect: bounds(root));
            msg!((), backing, c"setAutoresizingMask:", u32: AUTORESIZE_WIDTH_HEIGHT);
            // We place the picture ourselves (sample aspect ratio, fit
            // mode): the layer only scales it to its frame.
            msg!((), layer, c"setVideoGravity:", Id: AVLayerVideoGravityResize);
            msg!((), layer, c"setHidden:", Bool: 1);
            msg!((), backing, c"addSublayer:", Id: layer);
            // Under the Metal layer wgpu added to the root layer.
            msg!((), root, c"insertSublayer:atIndex:", Id: backing, u32: 0);
        }
        let window = msg!(Id, ns_view, c"window");
        if !window.is_null() {
            let black = msg!(Id, class(c"NSColor"), c"blackColor");
            msg!((), window, c"setBackgroundColor:", Id: black);
            msg!((), window, c"setOpaque:", Bool: 1);
        }
        CFRetain(ns_view as CFTypeRef);
        Ok(Self {
            view: ns_view,
            backing,
            layer,
            format: ptr::null(),
            placed: None,
            wants_edr: None,
        })
    }

    /// Points per pixel of the window's screen (2 on a Retina display).
    /// Main thread.
    pub fn scale(&self) -> f64 {
        // SAFETY: retained objects; a plain property read.
        let scale = unsafe {
            let window = msg!(Id, self.view, c"window");
            msg!(f64, window, c"backingScaleFactor")
        };
        if scale.is_finite() && scale >= 0.5 {
            scale
        } else {
            1.0
        }
    }

    /// Whether the window's Metal layer (the UI over this one) lets what is
    /// under it show. Main thread.
    pub fn ui_is_clear(&self) -> bool {
        // SAFETY: retained view; messages to nil return zero.
        unsafe {
            if !is_main_thread() {
                return false;
            }
            let root = msg!(Id, self.view, c"layer");
            let sublayers = msg!(Id, root, c"sublayers");
            let metal = class(c"CAMetalLayer");
            let count = msg!(usize, sublayers, c"count");
            for index in 0..count.min(64) {
                let layer = msg!(Id, sublayers, c"objectAtIndex:", usize: index);
                if msg!(Bool, layer, c"isKindOfClass:", Id: metal) != 0 {
                    return msg!(Bool, layer, c"isOpaque") == 0;
                }
            }
            false
        }
    }

    /// The HDR headroom of the screen the window is on right now (SDR
    /// without a window or screen). Main thread.
    pub fn screen_headroom(&self) -> ScreenHeadroom {
        // SAFETY: retained view; messages to nil return zero.
        unsafe {
            if !is_main_thread() {
                return ScreenHeadroom::SDR;
            }
            let window = msg!(Id, self.view, c"window");
            let screen = msg!(Id, window, c"screen");
            if screen.is_null() {
                return ScreenHeadroom::SDR;
            }
            ScreenHeadroom::new(
                msg!(
                    f64,
                    screen,
                    c"maximumPotentialExtendedDynamicRangeColorComponentValue"
                ),
                msg!(
                    f64,
                    screen,
                    c"maximumExtendedDynamicRangeColorComponentValue"
                ),
            )
        }
    }

    /// Show the picture at `rect` (the view's points; a centred rectangle
    /// reads the same from the top or the bottom), or hide the layer.
    /// Main thread; elsewhere nothing happens.
    pub fn place(&mut self, rect: Option<LayerRect>) {
        if self.placed == rect {
            return;
        }
        // SAFETY: retained layers, changed on the main thread inside a
        // transaction.
        unsafe {
            if !is_main_thread() {
                return;
            }
            let _transaction = Transaction::begin();
            match rect {
                Some(r) => {
                    let frame = CGRect {
                        x: r.x,
                        y: r.y,
                        width: r.width,
                        height: r.height,
                    };
                    msg!((), self.layer, c"setFrame:", CGRect: frame);
                    msg!((), self.layer, c"setHidden:", Bool: 0);
                }
                None => msg!((), self.layer, c"setHidden:", Bool: 1),
            }
        }
        self.placed = rect;
    }

    /// Where the layer was last placed (`None`: hidden).
    pub fn placed(&self) -> Option<LayerRect> {
        self.placed
    }

    /// Show `image` now, replacing the picture on screen. The layer keeps
    /// the buffer alive for as long as it shows it. `hdr` says the picture
    /// is meant to leave as HDR. Any thread.
    pub fn enqueue(&mut self, image: &PixelBufferImage, hdr: bool) -> Result<(), String> {
        let _pool = AutoreleasePool::new();
        let buffer = image.as_ptr();
        // SAFETY: `buffer` is retained by `image` for the whole call; every
        // CoreMedia object made here is released here; the layer is retained.
        unsafe {
            if msg!(Bool, self.layer, c"requiresFlushToResumeDecoding") != 0 {
                msg!((), self.layer, c"flush");
            }
            if self.format.is_null()
                || CMVideoFormatDescriptionMatchesImageBuffer(self.format, buffer) == 0
            {
                self.release_format();
                let mut format: CMFormatDescriptionRef = ptr::null();
                let status =
                    CMVideoFormatDescriptionCreateForImageBuffer(ptr::null(), buffer, &mut format);
                if status != 0 || format.is_null() {
                    return Err(format!(
                        "no format description for the picture (OSStatus {status})"
                    ));
                }
                self.format = format;
            }
            // The time does not matter: the sample is shown at once.
            let now = CMTime {
                value: 0,
                timescale: 1,
                flags: CMTIME_VALID,
                epoch: 0,
            };
            let timing = CMSampleTimingInfo {
                duration: now,
                presentation_time_stamp: now,
                decode_time_stamp: CMTime::INVALID,
            };
            let mut sample: CMSampleBufferRef = ptr::null_mut();
            let status = CMSampleBufferCreateReadyWithImageBuffer(
                ptr::null(),
                buffer,
                self.format,
                &timing,
                &mut sample,
            );
            if status != 0 || sample.is_null() {
                return Err(format!(
                    "no sample buffer for the picture (OSStatus {status})"
                ));
            }
            let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, 1);
            if !attachments.is_null() && CFArrayGetCount(attachments) > 0 {
                let first = CFArrayGetValueAtIndex(attachments, 0);
                if !first.is_null() {
                    CFDictionarySetValue(
                        first as CFMutableDictionaryRef,
                        kCMSampleAttachmentKey_DisplayImmediately,
                        kCFBooleanTrue,
                    );
                }
            }
            if self.wants_edr != Some(hdr)
                && msg!(
                    Bool,
                    self.layer,
                    c"respondsToSelector:",
                    Sel: sel(c"setWantsExtendedDynamicRangeContent:")
                ) != 0
            {
                let _transaction = Transaction::begin();
                msg!(
                    (),
                    self.layer,
                    c"setWantsExtendedDynamicRangeContent:",
                    Bool: Bool::from(hdr)
                );
            }
            self.wants_edr = Some(hdr);
            msg!((), self.layer, c"enqueueSampleBuffer:", CMSampleBufferRef: sample);
            CFRelease(sample as CFTypeRef);
            if msg!(isize, self.layer, c"status") == STATUS_FAILED {
                let reason = self.error_text();
                // A failed layer takes nothing more until it is flushed.
                msg!((), self.layer, c"flush");
                return Err(format!("the layer refused the picture ({reason})"));
            }
        }
        Ok(())
    }

    /// The layer's error as `domain code` (never its free text).
    unsafe fn error_text(&self) -> String {
        let error = msg!(Id, self.layer, c"error");
        if error.is_null() {
            return "no error given".into();
        }
        let code = msg!(isize, error, c"code");
        let domain = msg!(Id, error, c"domain");
        let utf8 = msg!(*const c_char, domain, c"UTF8String");
        let domain = if utf8.is_null() {
            "error".into()
        } else {
            CStr::from_ptr(utf8).to_string_lossy().into_owned()
        };
        format!("{domain} {code}")
    }

    /// Drop the picture on screen (its buffer goes back to the decoder).
    /// Any thread.
    pub fn flush(&mut self) {
        let _pool = AutoreleasePool::new();
        // SAFETY: retained layer.
        unsafe { msg!((), self.layer, c"flushAndRemoveImage") };
    }

    unsafe fn release_format(&mut self) {
        if !self.format.is_null() {
            CFRelease(self.format);
            self.format = ptr::null();
        }
    }
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        let _pool = AutoreleasePool::new();
        // SAFETY: the objects are retained by this struct and released
        // exactly once; the layers leave the tree on the main thread only
        // (elsewhere the window, which is closing, lets them go).
        unsafe {
            msg!((), self.layer, c"flushAndRemoveImage");
            if is_main_thread() {
                let _transaction = Transaction::begin();
                msg!((), self.backing, c"removeFromSuperlayer");
            }
            self.release_format();
            CFRelease(self.layer as CFTypeRef);
            CFRelease(self.backing as CFTypeRef);
            CFRelease(self.view as CFTypeRef);
        }
    }
}
