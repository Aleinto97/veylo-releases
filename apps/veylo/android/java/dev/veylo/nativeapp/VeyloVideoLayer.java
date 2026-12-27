package dev.veylo.nativeapp;

import android.app.Activity;
import android.content.Context;
import android.graphics.PixelFormat;
import android.graphics.Region;
import android.hardware.display.DisplayManager;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.view.Choreographer;
import android.view.Display;
import android.view.Gravity;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.widget.FrameLayout;
import java.lang.ref.WeakReference;
import java.util.Locale;

/**
 * The video layer under the interface (src/video_layer_android.rs drives it).
 *
 * NativeActivity hands the window's own surface to Rust, where egui draws the whole interface
 * with OpenGL ES. This class puts one SurfaceView behind that surface: a SurfaceView's layer sits
 * below its window, so wherever egui leaves the window transparent the layer shows through.
 * MediaCodec decodes straight into the layer's Surface (the player's direct output), which lets
 * the display compose the picture itself as a hardware overlay, in the stream's own colours: HDR10,
 * HLG and (through a video/dolby-vision decoder) Dolby Vision reach the panel as they are. Nothing
 * is drawn here.
 *
 * The window is made translucent once (its pixels then carry alpha; the interface is opaque
 * everywhere but over the picture). The view stays in the hierarchy, GONE while no film plays, so
 * its Surface exists only during playback. Rust places it with {@link #place} (the picture's
 * rectangle in window pixels: fit, zoom and aspect are the rectangle's) and learns about the
 * Surface and the display through the three native callbacks, which Rust registers by hand
 * (RegisterNatives: NativeActivity loads libveylo.so itself, so System.loadLibrary is never
 * called and lookup by name would not find them).
 *
 * Every method that touches views runs on the main thread; the static entry points may be called
 * from any thread.
 */
public final class VeyloVideoLayer implements SurfaceHolder.Callback, DisplayManager.DisplayListener {
    /** Display.HdrCapabilities types as bits for {@link #nativeDisplay}. */
    private static final int HDR10 = 1, HLG = 2, HDR10_PLUS = 4, DOLBY_VISION = 8;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    /** The layer of the running activity (main thread only). */
    private static VeyloVideoLayer current;
    /** The natives are registered: until then nothing is created (a callback would not link). */
    private static volatile boolean linked;

    private final WeakReference<Activity> activity;
    private final LayerView view;
    private final DisplayManager displays;
    private float frameRate;
    /** The film's pictures come to this layer; else the GPU draws them into the interface's window. */
    private boolean onLayer = true;
    private boolean tv;
    /** There is a Surface, and {@link #refresh} runs. */
    private boolean sampling;
    /** The rectangle {@link #place} last asked for, in window pixels (no size: the whole window). */
    private int left, top, width, height;

    /** A SurfaceView that never tells the window to skip drawing over it (see the class note). */
    private static final class LayerView extends SurfaceView {
        LayerView(Context context) {
            super(context);
            // Never takes focus or touches: the remote's keys and taps stay with the interface
            // (NativeActivity reads them from its own input queue).
            setFocusable(false);
            setFocusableInTouchMode(false);
            setClickable(false);
        }

        /**
         * A SurfaceView normally reports its bounds as a region where the window draws nothing,
         * which lets the compositor skip the window there. Here the window draws the controls,
         * the subtitles and the stats over the picture: it must always be composed.
         */
        @Override
        public boolean gatherTransparentRegion(Region region) {
            return true;
        }
    }

    private VeyloVideoLayer(Activity activity) {
        this.activity = new WeakReference<>(activity);
        this.view = new LayerView(activity);
        this.displays = activity.getSystemService(DisplayManager.class);
        this.tv = activity.getPackageManager().hasSystemFeature("android.software.leanback");
    }

    /** Rust registered the native callbacks: the layer may be created from now on. */
    public static void linked() {
        linked = true;
    }

    /**
     * Shows or hides the layer, whichever is right when this runs: what one film's end and the next
     * one's beginning ask for may arrive in either order. Showing creates it on first use (and makes
     * the window translucent); hiding destroys its Surface, after the decoder let go of it.
     */
    public static void update(final Activity activity) {
        MAIN.post(new Runnable() {
            @Override
            public void run() {
                boolean on = linked && nativeWanted();
                VeyloVideoLayer layer = on ? obtain(activity) : existing(activity);
                if (layer == null) {
                    return;
                }
                if (!on) {
                    // The next film may not say how fast it runs: the display must not stay at
                    // the pace of this one.
                    layer.frameRate = 0f;
                    layer.applyFrameRate();
                }
                layer.view.setVisibility(on ? View.VISIBLE : View.GONE);
                if (on) {
                    layer.reportDisplay();
                }
            }
        });
    }

    /**
     * The picture's rectangle in window pixels. It may be larger than the window (zoom): the
     * window clips it. A zero size means the whole window.
     */
    public static void place(final Activity activity, final int left, final int top, final int width, final int height) {
        MAIN.post(new Runnable() {
            @Override
            public void run() {
                VeyloVideoLayer layer = existing(activity);
                if (layer == null) {
                    return;
                }
                layer.left = left;
                layer.top = top;
                layer.width = width;
                layer.height = height;
                layer.arrange();
            }
        });
    }

    /**
     * Puts the view where {@link #place} last asked. Runs again after every layout pass: hiding
     * the system bars moves the content view a moment after the player opened, and a margin
     * worked out from its old corner leaves the picture a status bar too low (its top black,
     * its bottom cut). Changes nothing once the view is in place, so the passes end.
     */
    private void arrange() {
        FrameLayout.LayoutParams p = (FrameLayout.LayoutParams) view.getLayoutParams();
        boolean sized = width > 0 && height > 0;
        int w = sized ? Math.min(width, View.MEASURED_SIZE_MASK) : ViewGroup.LayoutParams.MATCH_PARENT;
        int h = sized ? Math.min(height, View.MEASURED_SIZE_MASK) : ViewGroup.LayoutParams.MATCH_PARENT;
        int l = 0;
        int t = 0;
        if (sized) {
            // Window pixels to the parent's: the content view need not start at the
            // window's corner (a cutout, bars that are not hidden).
            int[] origin = new int[2];
            Object parent = view.getParent();
            if (parent instanceof View) {
                ((View) parent).getLocationInWindow(origin);
            }
            l = left - origin[0];
            t = top - origin[1];
        }
        if (p.width != w || p.height != h || p.leftMargin != l || p.topMargin != t) {
            p.width = w;
            p.height = h;
            p.leftMargin = l;
            p.topMargin = t;
            view.setLayoutParams(p);
        }
    }

    /**
     * How many pictures of the film come in a second (0 clears it), so the display can pick a
     * matching refresh rate; {@code onLayer}: to this layer.
     */
    public static void frameRate(final Activity activity, final float fps, final boolean onLayer) {
        MAIN.post(new Runnable() {
            @Override
            public void run() {
                VeyloVideoLayer layer = existing(activity);
                if (layer != null) {
                    layer.frameRate = fps > 0f && !Float.isNaN(fps) && !Float.isInfinite(fps) ? fps : 0f;
                    layer.onLayer = onLayer;
                    layer.applyFrameRate();
                }
            }
        });
    }

    private static VeyloVideoLayer existing(Activity activity) {
        return current != null && current.activity.get() == activity ? current : null;
    }

    /** The layer of {@code activity}, created on first use. Null when it cannot be had. */
    private static VeyloVideoLayer obtain(Activity activity) {
        VeyloVideoLayer layer = existing(activity);
        if (layer != null || !linked || activity == null || activity.isFinishing() || activity.isDestroyed()) {
            return layer;
        }
        try {
            ViewGroup content = activity.findViewById(android.R.id.content);
            if (content == null) {
                return null;
            }
            if (current != null) {
                // An activity started again in the same process: the old layer's views are gone
                // with their window.
                current.displays.unregisterDisplayListener(current);
            }
            layer = new VeyloVideoLayer(activity);
            // NativeActivity asks for an RGB_565 window, which the compositor treats as opaque.
            activity.getWindow().setFormat(PixelFormat.TRANSLUCENT);
            layer.view.setVisibility(View.GONE);
            layer.view.getHolder().addCallback(layer);
            // Index 0: behind NativeActivity's own content view in the hierarchy as well.
            content.addView(layer.view, 0, new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.TOP | Gravity.LEFT));
            final VeyloVideoLayer placed = layer;
            content.getViewTreeObserver().addOnGlobalLayoutListener(new ViewTreeObserver.OnGlobalLayoutListener() {
                @Override
                public void onGlobalLayout() {
                    // While hidden there is nothing to place; showing it lays the window out again.
                    if (current == placed && placed.view.getVisibility() == View.VISIBLE) {
                        placed.arrange();
                    }
                }
            });
            layer.displays.registerDisplayListener(layer, MAIN);
            current = layer;
            return layer;
        } catch (RuntimeException e) {
            // No layer: playback keeps drawing with the GPU.
            return null;
        }
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        // surfaceChanged follows at once with the size.
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        Surface surface = holder.getSurface();
        if (surface == null || !surface.isValid() || width <= 0 || height <= 0) {
            return;
        }
        applyFrameRate();
        if (!sampling) {
            sampling = true;
            Choreographer.getInstance().postFrameCallback(refresh);
        }
        nativeSurface(surface, width, height);
    }

    /** Tells one of the display's refreshes twice a second: pictures are handed over by them. */
    private final Choreographer.FrameCallback refresh = new Choreographer.FrameCallback() {
        @Override
        public void doFrame(long at) {
            if (sampling) {
                nativeRefresh(at);
                Choreographer.getInstance().postFrameCallbackDelayed(this, 500);
            }
        }
    };

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        sampling = false;
        Choreographer.getInstance().removeFrameCallback(refresh);
        // Returns once the decoder has let go of the Surface (bounded on the Rust side).
        nativeSurfaceGone();
    }

    @Override
    public void onDisplayAdded(int displayId) {
    }

    @Override
    public void onDisplayRemoved(int displayId) {
    }

    @Override
    public void onDisplayChanged(int displayId) {
        Display display = display();
        if (display != null && display.getDisplayId() == displayId) {
            reportDisplay();
        }
    }

    private Display display() {
        Activity a = activity.get();
        if (a == null) {
            return null;
        }
        try {
            return displayOf(a);
        } catch (RuntimeException e) {
            return null;
        }
    }

    /**
     * What the activity's display shows by itself, asked before the layer exists (a stream
     * chooses its output with it), packed for one JNI call: HDR type bits << 48, the refresh
     * rate in mHz << 24, the peak in nits; -1 when unknown. Any thread.
     */
    public static long display(Activity activity) {
        if (activity == null) {
            return -1L;
        }
        try {
            float[] d = describe(displayOf(activity));
            if (d == null) {
                return -1L;
            }
            long mhz = Math.max(0L, Math.min(Math.round(d[1] * 1000.0), 0xFFFFFFL));
            long peak = Math.max(0L, Math.min(Math.round((double) d[2]), 0xFFFFFFL));
            return ((long) d[0] << 48) | (mhz << 24) | peak;
        } catch (RuntimeException e) {
            return -1L;
        }
    }

    /**
     * The device's non-secure {@code video/dolby-vision} decoders, one per line: the codec name,
     * then {@code profile:level} pairs ({@link MediaCodecInfo.CodecProfileLevel} constants),
     * space-separated. Empty when there are none. Any thread.
     */
    public static String dolbyVisionDecoders() {
        StringBuilder out = new StringBuilder();
        try {
            for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                String name = info.getName();
                if (info.isEncoder() || name == null || name.endsWith(".secure")) {
                    continue;
                }
                for (String type : info.getSupportedTypes()) {
                    if (!"video/dolby-vision".equalsIgnoreCase(type)) {
                        continue;
                    }
                    MediaCodecInfo.CodecCapabilities caps;
                    try {
                        caps = info.getCapabilitiesForType(type);
                    } catch (RuntimeException e) {
                        continue;
                    }
                    if (caps == null || caps.profileLevels == null) {
                        continue;
                    }
                    out.append(name);
                    for (MediaCodecInfo.CodecProfileLevel pl : caps.profileLevels) {
                        out.append(' ').append(pl.profile).append(':').append(pl.level);
                    }
                    out.append('\n');
                }
            }
        } catch (RuntimeException e) {
            // No list: no Dolby Vision decoding (HDR10 / the GPU instead).
        }
        return out.toString();
    }

    /**
     * The device's video decoders, one per line and type: the codec name, the type, 1 when it is
     * hardware, 1 when it takes 10-bit pictures, and the widest and tallest picture it takes (0
     * when it does not say). Play chooses a source by them. Any thread.
     */
    public static String videoDecoders() {
        StringBuilder out = new StringBuilder();
        try {
            for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                if (info.isEncoder() || info.getName() == null) {
                    continue;
                }
                for (String type : info.getSupportedTypes()) {
                    if (!type.toLowerCase(Locale.ROOT).startsWith("video/")) {
                        continue;
                    }
                    try {
                        MediaCodecInfo.CodecCapabilities caps = info.getCapabilitiesForType(type);
                        MediaCodecInfo.VideoCapabilities video = caps.getVideoCapabilities();
                        int width = video == null ? 0 : video.getSupportedWidths().getUpper();
                        int height = video == null ? 0 : video.getSupportedHeights().getUpper();
                        out.append(info.getName().replace(' ', '_')).append(' ').append(type)
                                .append(isHardware(info) ? " 1" : " 0")
                                .append(takesTenBits(type, caps.profileLevels) ? " 1 " : " 0 ")
                                .append(width).append(' ').append(height).append('\n');
                    } catch (RuntimeException e) {
                        // One that does not answer is left out.
                    }
                }
            }
        } catch (RuntimeException e) {
            // No list: nothing is known, and every source counts as playable.
        }
        return out.toString();
    }

    /** Before Android 10 only a decoder's name tells it (the rule of Android's own ExoPlayer). */
    private static boolean isHardware(MediaCodecInfo info) {
        if (Build.VERSION.SDK_INT >= 29) {
            return info.isHardwareAccelerated() && !info.isSoftwareOnly();
        }
        String name = info.getName().toLowerCase(Locale.ROOT);
        boolean software = name.startsWith("omx.google.")
                || name.startsWith("omx.ffmpeg.")
                || name.startsWith("omx.sec.") && name.contains(".sw.")
                || name.equals("omx.qcom.video.decoder.hevcswvdec")
                || name.startsWith("c2.android.")
                || name.startsWith("c2.google.")
                || !name.startsWith("omx.") && !name.startsWith("c2.") && !name.startsWith("arc.");
        return !software;
    }

    /** Whether one of a decoder's profiles has 10 bits. One that lists none is taken at its best. */
    private static boolean takesTenBits(String type, MediaCodecInfo.CodecProfileLevel[] listed) {
        int[] ten;
        switch (type.toLowerCase(Locale.ROOT)) {
            case "video/hevc":
                ten = new int[] {
                    MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10,
                    MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10,
                    MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus,
                };
                break;
            case "video/x-vnd.on2.vp9":
                ten = new int[] {
                    MediaCodecInfo.CodecProfileLevel.VP9Profile2,
                    MediaCodecInfo.CodecProfileLevel.VP9Profile3,
                    MediaCodecInfo.CodecProfileLevel.VP9Profile2HDR,
                    MediaCodecInfo.CodecProfileLevel.VP9Profile3HDR,
                    MediaCodecInfo.CodecProfileLevel.VP9Profile2HDR10Plus,
                    MediaCodecInfo.CodecProfileLevel.VP9Profile3HDR10Plus,
                };
                break;
            case "video/av01":
                ten = new int[] {
                    MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10,
                    MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10HDR10,
                    MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10HDR10Plus,
                };
                break;
            case "video/avc":
                ten = new int[] {MediaCodecInfo.CodecProfileLevel.AVCProfileHigh10};
                break;
            default:
                return false;
        }
        if (listed == null || listed.length == 0) {
            return !"video/avc".equalsIgnoreCase(type);
        }
        for (MediaCodecInfo.CodecProfileLevel one : listed) {
            for (int profile : ten) {
                if (one.profile == profile) {
                    return true;
                }
            }
        }
        return false;
    }

    @SuppressWarnings("deprecation")
    private static Display displayOf(Activity a) {
        return Build.VERSION.SDK_INT >= 30 ? a.getDisplay() : a.getWindowManager().getDefaultDisplay();
    }

    /**
     * {hdrTypes, refreshHz, peakNits} of {@code display}: its HDR formats with the user's choice
     * applied. HdrCapabilities' list (deprecated in Android 14 for the mode's own list) is the one
     * that leaves out the formats the user turned off; the mode's list is the fallback.
     */
    @SuppressWarnings("deprecation")
    private static float[] describe(Display display) {
        if (display == null) {
            return null;
        }
        int types = 0;
        float peak = 0f;
        Display.HdrCapabilities caps = display.getHdrCapabilities();
        if (caps != null) {
            int[] supported = caps.getSupportedHdrTypes();
            if ((supported == null || supported.length == 0) && Build.VERSION.SDK_INT >= 34) {
                Display.Mode mode = display.getMode();
                supported = mode != null ? mode.getSupportedHdrTypes() : null;
            }
            if (supported != null) {
                for (int type : supported) {
                    switch (type) {
                        case Display.HdrCapabilities.HDR_TYPE_HDR10: types |= HDR10; break;
                        case Display.HdrCapabilities.HDR_TYPE_HLG: types |= HLG; break;
                        case Display.HdrCapabilities.HDR_TYPE_HDR10_PLUS: types |= HDR10_PLUS; break;
                        case Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION: types |= DOLBY_VISION; break;
                        default: break;
                    }
                }
            }
            peak = caps.getDesiredMaxLuminance();
        }
        // A display that lists formats but says it is no HDR display shows none of them.
        if (!display.isHdr()) {
            types = 0;
        }
        return new float[] {types, display.getRefreshRate(), Float.isNaN(peak) || Float.isInfinite(peak) ? 0f : peak};
    }

    private void reportDisplay() {
        float[] d;
        int wide = 0;
        int high = 0;
        try {
            Display display = display();
            d = describe(display);
            Display.Mode mode = display != null ? display.getMode() : null;
            if (mode != null) {
                wide = mode.getPhysicalWidth();
                high = mode.getPhysicalHeight();
            }
        } catch (RuntimeException e) {
            return;
        }
        if (d != null) {
            nativeDisplay((int) d[0], d[1], d[2], wide, high);
        }
    }

    /**
     * Asks the display for the film's frame rate (Android 11+). A television switches modes even
     * when that blanks the screen for a moment, the way players on televisions do (the system's
     * "match content frame rate" setting still decides); a tablet only takes seamless switches.
     */
    private void applyFrameRate() {
        if (Build.VERSION.SDK_INT < 30) {
            return;
        }
        vote(view.getHolder().getSurface(), onLayer ? frameRate : 0f);
        if (tv) {
            // (A tablet's interface keeps the pace of the finger.)
            vote(VeyloActivity.window(), onLayer ? 0f : frameRate);
        }
    }

    private void vote(Surface surface, float frameRate) {
        if (Build.VERSION.SDK_INT < 30 || surface == null || !surface.isValid()) {
            return;
        }
        try {
            if (Build.VERSION.SDK_INT >= 31) {
                surface.setFrameRate(frameRate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                        tv ? Surface.CHANGE_FRAME_RATE_ALWAYS : Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS);
            } else {
                surface.setFrameRate(frameRate, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE);
            }
        } catch (RuntimeException e) {
            // The vote is a hint.
        }
    }

    /** The layer's Surface exists (or changed size): {@code width} x {@code height} window pixels. */
    private static native void nativeSurface(Surface surface, int width, int height);

    /** The layer's Surface is about to go: returns when nothing renders into it any more. */
    private static native void nativeSurfaceGone();

    /** Whether a film wants the layer, or a decoder still renders into it. */
    private static native boolean nativeWanted();

    /** The display refreshed at this time (System.nanoTime's clock). */
    private static native void nativeRefresh(long at);

    /**
     * {@code hdrTypes}: HDR10 | HLG | HDR10_PLUS | DOLBY_VISION; refresh rate in Hz; peak in nits
     * (0 unknown); the panel's own pixels (0 unknown).
     */
    private static native void nativeDisplay(int hdrTypes, float refreshHz, float peakNits, int width, int height);
}
