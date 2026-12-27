// Veylo player presentation shader.
//
// A single fullscreen triangle covers the surface. The vertex stage maps the
// surface position to picture coordinates with the aspect-ratio transform in
// `params`; the fragment stage paints letterbox bars black and otherwise
// samples the picture: limited- or full-range 8-bit NV12 or 10-bit P010 is
// converted to non-linear RGB, then `to_display` keeps SDR BT.709/BT.601
// untouched (fast path), gamut-maps SDR BT.2020 to the output gamut, and
// tone-maps HDR10 (PQ) or HLG to SDR with the BT.2390 EETF (or a PQ-domain
// Hermite spline, Hable or Reinhard, or passes the signal through). The
// output is BT.709 or Display P3 (`output_gamut`); colour outside it is
// brought in with an Oklab soft chroma knee (`perceptual_gamut`, hue and
// lightness kept) or the fast desaturating clip. `rotation` turns the picture in
// quarter turns; brightness / contrast / saturation / gamma run last and are
// skipped when neutral. `high_quality` swaps bilinear luma (or RGBA) for a
// 16-tap Catmull-Rom bicubic; chroma always stays bilinear, sampled at the
// stream's 4:2:0 chroma location (`chroma_shift`).

struct Params {
    // picture_uv = surface_uv * scale + offset
    scale_x: f32,
    scale_y: f32,
    offset_x: f32,
    offset_y: f32,
    // 0 = NV12, 1 = Rgba8, 2 = P010
    format_mode: u32,
    // 0 = BT.709, 1 = BT.601, 2 = BT.2020 (non-constant luminance),
    // 3 = Dolby Vision Profile 5 IPT-PQ-c2 (always PQ)
    color_space: u32,
    // 0 = SDR, 1 = PQ (SMPTE ST 2084), 2 = HLG (ARIB STD-B67)
    transfer: u32,
    // P010 only. 0 = R16Unorm/Rg16Unorm through the filtering sampler,
    // 1 = R16Uint/Rg16Uint texel loads with bilinear filtering done here.
    sample_mode: u32,
    // Nits that map to SDR white (BT.2408 reference white: 203).
    ref_white_nits: f32,
    // Brightest nits the HDR source may hold; the tone curve maps it to SDR white.
    peak_nits: f32,
    // Clockwise display rotation in quarter turns (0..=3).
    rotation: u32,
    // 0 = limited ("TV") range, 1 = full ("PC") range.
    color_range: u32,
    // Picture controls; neutral = 0, 1, 1, 1.
    brightness: f32,
    contrast: f32,
    saturation: f32,
    gamma: f32,
    // 0 = BT.2390, 1 = Hable, 2 = Reinhard, 3 = passthrough, 4 = spline.
    hdr_mode: u32,
    // 1 = Catmull-Rom bicubic luma / RGBA, 0 = bilinear.
    high_quality: u32,
    // 0 = BT.709, 1 = Display P3.
    output_gamut: u32,
    // 1 = Oklab soft gamut mapping, 0 = desaturating clip.
    perceptual_gamut: u32,
    // Chroma lookup offset in chroma texels for the stream's chroma
    // location: (0.25, 0) for type 0 (left), (0, 0) centre, (0.25, 0.25)
    // top-left, ...
    chroma_shift_x: f32,
    chroma_shift_y: f32,
    // 1 = reshape Dolby Vision IPT with the frame's RPU (`dovi`), 0 = take
    // the base layer as IPT-PQ-c2 as it is.
    dovi: u32,
    // Dither amplitude: one step of the surface (1/255 for 8 bits), 0 for a
    // floating-point one.
    dither_lsb: f32,
    // PQ signals of max(peak, white) and of the white: the same for a whole
    // picture, so worked out once and not in every pixel.
    tone_src_pq: f32,
    tone_dst_pq: f32,
    reserved0: u32,
    reserved1: u32,
};

// A frame's Dolby Vision RPU reshaping, DoviReshape::gpu_data: the
// offsets, then per component its bounds, interior pivots, one vec4 of
// coefficients per piece and six of MMR weights per piece (178 =
// DOVI_GPU_VEC4S, 59 = DOVI_COMP_VEC4S).
const DOVI_COMP_VEC4S: u32 = 59u;
const DOVI_MAX_PIECES: u32 = 8u;
struct Dovi {
    data: array<vec4<f32>, 178>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var y_tex: texture_2d<f32>;
@group(0) @binding(2) var uv_tex: texture_2d<f32>;
@group(0) @binding(3) var rgba_tex: texture_2d<f32>;
@group(0) @binding(4) var picture_sampler: sampler;
@group(0) @binding(5) var y_u16: texture_2d<u32>;
@group(0) @binding(6) var uv_u16: texture_2d<u32>;
@group(0) @binding(7) var<uniform> dovi: Dovi;

const FORMAT_RGBA8: u32 = 1u;
const FORMAT_P010: u32 = 2u;
const CS_BT601: u32 = 1u;
const CS_BT2020: u32 = 2u;
const CS_DV_IPT: u32 = 3u;
const TRANSFER_PQ: u32 = 1u;
const TRANSFER_HLG: u32 = 2u;
const RANGE_FULL: u32 = 1u;
const HDR_HABLE: u32 = 1u;
const HDR_REINHARD: u32 = 2u;
const HDR_PASSTHROUGH: u32 = 3u;
const HDR_SPLINE: u32 = 4u;
const GAMUT_P3: u32 = 1u;
// Hable filmic curve exposure bias (same as the GLES shader).
const HABLE_EXPOSURE: f32 = 2.0;

const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const LUMA_601: vec3<f32> = vec3<f32>(0.299, 0.587, 0.114);
const LUMA_2020: vec3<f32> = vec3<f32>(0.2627, 0.6780, 0.0593);
const LUMA_P3: vec3<f32> = vec3<f32>(0.2289746, 0.6917385, 0.0792869);

// Spline tone curve (same as the GLES shader): the knee sits where the
// Hermite roll-off's start slope (1) is SPLINE_KNEE_ALPHA times its secant,
// and the slope at the peak is SPLINE_END_BETA times the secant, a point
// well inside the Fritsch-Carlson monotonicity region.
const SPLINE_KNEE_ALPHA: f32 = 3.6;
const SPLINE_END_BETA: f32 = 1.2;
// Share of the in-gamut chroma left untouched by the soft gamut knee.
const GAMUT_KNEE: f32 = 0.82;

// SMPTE ST 2084.
const PQ_M1: f32 = 0.1593017578125;
const PQ_M2: f32 = 78.84375;
const PQ_C1: f32 = 0.8359375;
const PQ_C2: f32 = 18.8515625;
const PQ_C3: f32 = 18.6875;
const PQ_MAX_NITS: f32 = 10000.0;

// ARIB STD-B67 / BT.2100 HLG.
const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;
const HLG_GAMMA: f32 = 1.2;
const HLG_NOMINAL_PEAK_NITS: f32 = 1000.0;

// Share of the colour taken out of highlights far above reference white.
const HIGHLIGHT_DESAT: f32 = 0.4;
// Keeps pow() away from 0, where WGSL leaves it undefined.
const TINY: f32 = 1e-20;

// tanh as (e^2x - 1) / (e^2x + 1), which Metal and Microsoft's compiler make
// of it, is inf / inf from x = 44 on: NaN, and black spots in the brightest
// colours. tanh(10) is 1 in single precision already.
fn stanh(x: f32) -> f32 {
    return tanh(clamp(x, -10.0, 10.0));
}

// Final colour: NaN to 0, then [0, 1]. The test works on the bits, so no
// fast-math compiler can fold it away.
fn finite01(c: vec3<f32>) -> vec3<f32> {
    let bad = (bitcast<u32>(c.r + c.g + c.b) & 0x7fffffffu) > 0x7f800000u;
    return clamp(select(c, vec3<f32>(0.0), bad), vec3<f32>(0.0), vec3<f32>(1.0));
}

// The picture is drawn at less than half its size: the taps around each
// pixel's middle that read all of it (as in the GLES shader).
var<private> minified: bool = false;
var<private> tap_a: vec2<f32> = vec2<f32>(0.0);
var<private> tap_b: vec2<f32> = vec2<f32>(0.0);

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    // (-1,-1), (3,-1), (-1,3): one triangle that covers the whole clip space.
    let x = f32((vertex_index << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vertex_index & 2u) * 2.0 - 1.0;
    // Surface UV with the origin at the top-left corner.
    let surface_uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);

    var out: VertexOut;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    // Display UV of the rotated picture; the fragment stage rotates it back
    // to the coded picture after the letterbox test.
    out.uv = surface_uv * vec2<f32>(params.scale_x, params.scale_y)
        + vec2<f32>(params.offset_x, params.offset_y);
    return out;
}

// Display UV -> coded picture UV for a clockwise rotation of `rotation`
// quarter turns (mirrors `render::rotate_display_uv`).
fn rotate_uv(uv: vec2<f32>, rotation: u32) -> vec2<f32> {
    switch (rotation % 4u) {
        case 1u: { return vec2<f32>(uv.y, 1.0 - uv.x); }
        case 2u: { return vec2<f32>(1.0 - uv.x, 1.0 - uv.y); }
        case 3u: { return vec2<f32>(1.0 - uv.y, uv.x); }
        default: { return uv; }
    }
}

// ---------------------------------------------------------------------------
// Y'CbCr -> R'G'B'
// ---------------------------------------------------------------------------

// Dolby Vision IPT-PQ-c2 -> PQ-coded L'M'S' (libplacebo pl_ipt_ipt2lms,
// the inverse of the Ebner & Fairchild LMS -> IPT matrix: the first column
// is 1, so I with P = T = 0 is a neutral L' = M' = S' = I).
fn dv_ipt_to_lms_pq(i: f32, p: f32, t: f32) -> vec3<f32> {
    let c = vec3<f32>(i, p, t);
    return vec3<f32>(
        dot(vec3<f32>(1.0, 0.0975689305, 0.2052264332), c),
        dot(vec3<f32>(1.0, -0.1138764855, 0.1332171584), c),
        dot(vec3<f32>(1.0, 0.0326151099, -0.6768871831), c),
    );
}

// Linear Dolby IPT LMS -> linear BT.2020: the inverse of BT.2020 -> HPE
// LMS with the 2% crosstalk of IPT-PQ-c2, normalised so D65 white is LMS
// (1, 1, 1): every row sums to 1, so greys stay grey.
fn dv_lms_to_bt2020(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(vec3<f32>(3.2387314573, -2.3254943749, 0.0867629176), c),
        dot(vec3<f32>(-0.7192911118, 1.8782684789, -0.1589773671), c),
        dot(vec3<f32>(-0.0028079651, -0.0715369729, 1.0743449380), c),
    );
}

// Dolby Vision RPU reshaping (libplacebo pl_shader_dovi_reshape):
// component c of the reshaped signal, from the clamped base layer sample
// `sig` (fractions of full scale).
fn dovi_component(c: u32, sig: vec3<f32>) -> f32 {
    let base = 1u + c * DOVI_COMP_VEC4S;
    let s = sig[c];
    let bounds = dovi.data[base];
    // The piece: one past each interior pivot s reaches (unused pivot
    // slots hold 1e9).
    let piece = u32(dot(step(dovi.data[base + 1u], vec4<f32>(s)), vec4<f32>(1.0))
        + dot(step(dovi.data[base + 2u], vec4<f32>(s)), vec4<f32>(1.0)));
    let k = dovi.data[base + 3u + piece];
    var v: f32;
    if (k.w == 0.0) {
        // Polynomial of the component itself.
        v = (k.z * s + k.y) * s + k.x;
    } else {
        // MMR (k.w = order) of all three components and their products.
        let m = base + 3u + DOVI_MAX_PIECES + 6u * piece;
        let x = vec4<f32>(sig.x * sig.y, sig.x * sig.z, sig.y * sig.z, sig.x * sig.y * sig.z);
        v = k.x + dot(dovi.data[m].xyz, sig) + dot(dovi.data[m + 1u], x);
        if (k.w >= 2.0) {
            v += dot(dovi.data[m + 2u].xyz, sig * sig) + dot(dovi.data[m + 3u], x * x);
            if (k.w >= 3.0) {
                v += dot(dovi.data[m + 4u].xyz, sig * sig * sig) + dot(dovi.data[m + 5u], x * x * x);
            }
        }
    }
    return clamp(v, bounds.x, bounds.y);
}

// A Dolby Vision base layer sample (fractions of full scale) -> reshaped
// I'P'T' less the RPU's offsets -> PQ-coded L'M'S'.
fn dovi_to_lms_pq(sample: vec3<f32>) -> vec3<f32> {
    let sig = clamp(sample, vec3<f32>(0.0), vec3<f32>(1.0));
    let ipt = vec3<f32>(dovi_component(0u, sig), dovi_component(1u, sig), dovi_component(2u, sig))
        - dovi.data[0].xyz;
    return clamp(dv_ipt_to_lms_pq(ipt.x, ipt.y, ipt.z), vec3<f32>(0.0), vec3<f32>(1.0));
}

// Y' in [0, 1], Cb/Cr in [-0.5, 0.5]; returns non-linear RGB in [0, 1]
// (for CS_DV_IPT: I, P, T in -> PQ-coded L'M'S' out).
fn ycbcr_norm_to_rgb(y: f32, cb: f32, cr: f32, color_space: u32) -> vec3<f32> {
    var rgb: vec3<f32>;
    if (color_space == CS_DV_IPT) {
        rgb = dv_ipt_to_lms_pq(y, cb, cr);
    } else if (color_space == CS_BT601) {
        // BT.601: Kr = 0.299, Kb = 0.114
        rgb = vec3<f32>(
            y + 1.402 * cr,
            y - 0.344136 * cb - 0.714136 * cr,
            y + 1.772 * cb,
        );
    } else if (color_space == CS_BT2020) {
        // BT.2020 NCL: Kr = 0.2627, Kb = 0.0593
        rgb = vec3<f32>(
            y + 1.4746 * cr,
            y - 0.164553 * cb - 0.571353 * cr,
            y + 1.8814 * cb,
        );
    } else {
        // BT.709: Kr = 0.2126, Kb = 0.0722
        rgb = vec3<f32>(
            y + 1.5748 * cr,
            y - 0.187324 * cb - 0.468124 * cr,
            y + 1.8556 * cb,
        );
    }
    return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Limited ("TV") range: Y in [16, 235], Cb/Cr in [16, 240] (8-bit codes);
// full ("PC") range: all of [0, 255]. Given as unorm samples.
fn ycbcr_to_rgb(y_code: f32, cb_code: f32, cr_code: f32, color_space: u32) -> vec3<f32> {
    if (color_space == CS_DV_IPT && params.dovi == 1u) {
        return dovi_to_lms_pq(vec3<f32>(y_code, cb_code, cr_code));
    }
    if (params.color_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(y_code, cb_code - 128.0 / 255.0, cr_code - 128.0 / 255.0, color_space);
    }
    let y = (y_code * 255.0 - 16.0) / 219.0;
    let cb = (cb_code * 255.0 - 128.0) / 224.0;
    let cr = (cr_code * 255.0 - 128.0) / 224.0;
    return ycbcr_norm_to_rgb(y, cb, cr, color_space);
}

// Limited range 10-bit: Y in [64, 940], Cb/Cr in [64, 960]; full range: all
// of [0, 1023]. Given as code values.
fn p010_to_rgb(codes: vec3<f32>, color_space: u32) -> vec3<f32> {
    if (color_space == CS_DV_IPT && params.dovi == 1u) {
        return dovi_to_lms_pq(codes / 1023.0);
    }
    if (params.color_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(
            codes.x / 1023.0,
            (codes.y - 512.0) / 1023.0,
            (codes.z - 512.0) / 1023.0,
            color_space,
        );
    }
    let y = (codes.x - 64.0) / 876.0;
    let cb = (codes.y - 512.0) / 896.0;
    let cr = (codes.z - 512.0) / 896.0;
    return ycbcr_norm_to_rgb(y, cb, cr, color_space);
}

// Bilinear filter of a 16-bit integer texture at `uv`, with the same texel
// centres and edge clamping as the filtering sampler.
fn bilinear_u16(t: texture_2d<u32>, uv: vec2<f32>) -> vec2<f32> {
    let size_u = textureDimensions(t);
    let p = uv * vec2<f32>(size_u) - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let hi = vec2<i32>(size_u) - vec2<i32>(1);
    let i0 = clamp(vec2<i32>(base), vec2<i32>(0), hi);
    let i1 = clamp(vec2<i32>(base) + vec2<i32>(1), vec2<i32>(0), hi);
    let a = vec2<f32>(textureLoad(t, vec2<i32>(i0.x, i0.y), 0).rg);
    let b = vec2<f32>(textureLoad(t, vec2<i32>(i1.x, i0.y), 0).rg);
    let c = vec2<f32>(textureLoad(t, vec2<i32>(i0.x, i1.y), 0).rg);
    let d = vec2<f32>(textureLoad(t, vec2<i32>(i1.x, i1.y), 0).rg);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// `bilinear_u16` of the first channel only (the R16Uint luma plane).
fn bilinear_u16_r(t: texture_2d<u32>, uv: vec2<f32>) -> f32 {
    let size_u = textureDimensions(t);
    let p = uv * vec2<f32>(size_u) - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let hi = vec2<i32>(size_u) - vec2<i32>(1);
    let i0 = clamp(vec2<i32>(base), vec2<i32>(0), hi);
    let i1 = clamp(vec2<i32>(base) + vec2<i32>(1), vec2<i32>(0), hi);
    let a = f32(textureLoad(t, vec2<i32>(i0.x, i0.y), 0).r);
    let b = f32(textureLoad(t, vec2<i32>(i1.x, i0.y), 0).r);
    let c = f32(textureLoad(t, vec2<i32>(i0.x, i1.y), 0).r);
    let d = f32(textureLoad(t, vec2<i32>(i1.x, i1.y), 0).r);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// ---------------------------------------------------------------------------
// Catmull-Rom bicubic (high-quality scaling)
// ---------------------------------------------------------------------------

// Catmull-Rom (B = 0, C = 0.5) weights of the 4 taps around a sample at
// fraction `f` past the second tap; they always sum to 1, so flat areas
// stay exact, and at a texel centre (f = 0) the texel comes back unchanged.
fn catmull_rom_weights(f: f32) -> vec4<f32> {
    let f2 = f * f;
    let f3 = f2 * f;
    return vec4<f32>(
        -0.5 * f3 + f2 - 0.5 * f,
        1.5 * f3 - 2.5 * f2 + 1.0,
        -1.5 * f3 + 2.0 * f2 + 0.5 * f,
        0.5 * f3 - 0.5 * f2,
    );
}

// Integer texel of tap `i` (0..=3) around `base`, clamped to the texture:
// the 4x4 footprint never reads past the picture's edge.
fn cr_tap(base: vec2<f32>, i: i32, j: i32, hi: vec2<i32>) -> vec2<i32> {
    return clamp(vec2<i32>(base) + vec2<i32>(i - 1, j - 1), vec2<i32>(0), hi);
}

// 16-tap Catmull-Rom of a float texture (unorm luma or RGBA) at `uv`, with
// the filtering sampler's texel centres.
fn catmull_rom_f32(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = textureDimensions(t);
    let p = uv * vec2<f32>(size) - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let wx = catmull_rom_weights(f.x);
    let wy = catmull_rom_weights(f.y);
    let hi = vec2<i32>(size) - vec2<i32>(1);
    var acc = vec4<f32>(0.0);
    for (var j = 0; j < 4; j = j + 1) {
        var row = vec4<f32>(0.0);
        for (var i = 0; i < 4; i = i + 1) {
            row = row + textureLoad(t, cr_tap(base, i, j, hi), 0) * wx[i];
        }
        acc = acc + row * wy[j];
    }
    // Catmull-Rom overshoots at hard edges: keep it in range.
    return clamp(acc, vec4<f32>(0.0), vec4<f32>(1.0));
}

// 16-tap Catmull-Rom of a 16-bit integer luma texture; returns the raw
// sample value (0..=65535).
fn catmull_rom_u16(t: texture_2d<u32>, uv: vec2<f32>) -> f32 {
    let size = textureDimensions(t);
    let p = uv * vec2<f32>(size) - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let wx = catmull_rom_weights(f.x);
    let wy = catmull_rom_weights(f.y);
    let hi = vec2<i32>(size) - vec2<i32>(1);
    var acc = 0.0;
    for (var j = 0; j < 4; j = j + 1) {
        var row = 0.0;
        for (var i = 0; i < 4; i = i + 1) {
            row = row + f32(textureLoad(t, cr_tap(base, i, j, hi), 0).r) * wx[i];
        }
        acc = acc + row * wy[j];
    }
    return clamp(acc, 0.0, 65535.0);
}

// Luma (unorm) of an NV12 / R16Unorm luma texture at `uv`: bicubic when
// `high_quality`, else bilinear.
fn sample_luma(uv: vec2<f32>) -> f32 {
    if (params.high_quality == 1u) {
        return catmull_rom_f32(y_tex, uv).r;
    }
    if (minified) {
        return 0.25 * (textureSampleLevel(y_tex, picture_sampler, uv + tap_a, 0.0).r
            + textureSampleLevel(y_tex, picture_sampler, uv - tap_a, 0.0).r
            + textureSampleLevel(y_tex, picture_sampler, uv + tap_b, 0.0).r
            + textureSampleLevel(y_tex, picture_sampler, uv - tap_b, 0.0).r);
    }
    return textureSampleLevel(y_tex, picture_sampler, uv, 0.0).r;
}

// 4:2:0 chroma sits where the stream says (H.273 chroma_sample_loc_type):
// type 0, the MPEG-2 / H.264 / HEVC default, is co-sited with the left
// luma column and centred vertically, so its sample for picture position
// `uv` is a quarter chroma texel right of the centred position; top-left
// siting (type 2) is also a quarter texel down. `chroma_shift` carries the
// offset, as the GLES and HLSL shaders apply it.
fn chroma_uv(uv: vec2<f32>, chroma_size: vec2<u32>) -> vec2<f32> {
    let shift = vec2<f32>(params.chroma_shift_x, params.chroma_shift_y);
    return uv + shift / vec2<f32>(max(chroma_size, vec2<u32>(1u)));
}

// P010 keeps each 10-bit code in bits 6..15 of a little-endian u16, so a
// sample v (0..=65535) holds the code v / 64. R16Unorm returns v / 65535.
fn sample_p010_codes(uv: vec2<f32>) -> vec3<f32> {
    if (params.sample_mode == 1u) {
        // One filter per sample: bicubic replaces the bilinear taps
        // instead of running after them.
        var y: f32;
        if (params.high_quality == 1u) {
            y = catmull_rom_u16(y_u16, uv);
        } else if (minified) {
            y = 0.25 * (bilinear_u16_r(y_u16, uv + tap_a) + bilinear_u16_r(y_u16, uv - tap_a)
                + bilinear_u16_r(y_u16, uv + tap_b) + bilinear_u16_r(y_u16, uv - tap_b));
        } else {
            y = bilinear_u16_r(y_u16, uv);
        }
        let c = bilinear_u16(uv_u16, chroma_uv(uv, textureDimensions(uv_u16)));
        return vec3<f32>(y, c.x, c.y) / 64.0;
    }
    let y = sample_luma(uv);
    let c = textureSampleLevel(uv_tex, picture_sampler, chroma_uv(uv, textureDimensions(uv_tex)), 0.0).rg;
    return vec3<f32>(y, c.x, c.y) * (65535.0 / 64.0);
}

// ---------------------------------------------------------------------------
// Transfer functions, gamut and tone mapping
// ---------------------------------------------------------------------------

fn luma_weights(color_space: u32) -> vec3<f32> {
    // Dolby Vision IPT is linear BT.2020 once decoded (dv_lms_to_bt2020).
    if (color_space == CS_BT2020 || color_space == CS_DV_IPT) {
        return LUMA_2020;
    }
    if (color_space == CS_BT601) {
        return LUMA_601;
    }
    return LUMA_709;
}

// ST 2084 EOTF: signal in [0, 1] -> linear light, 1.0 = 10000 nits.
fn pq_eotf(e: f32) -> f32 {
    let p = pow(max(clamp(e, 0.0, 1.0), TINY), 1.0 / PQ_M2);
    let num = max(p - PQ_C1, 0.0);
    let den = PQ_C2 - PQ_C3 * p;
    return pow(max(num / den, TINY), 1.0 / PQ_M1);
}

// ST 2084 inverse EOTF: linear light (1.0 = 10000 nits) -> signal in [0, 1].
fn pq_inverse_eotf(l: f32) -> f32 {
    let p = pow(max(clamp(l, 0.0, 1.0), TINY), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

fn pq_to_nits(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(pq_eotf(rgb.r), pq_eotf(rgb.g), pq_eotf(rgb.b)) * PQ_MAX_NITS;
}

// HLG inverse OETF: signal in [0, 1] -> scene light in [0, 1].
fn hlg_inverse_oetf(e: f32) -> f32 {
    let x = clamp(e, 0.0, 1.0);
    if (x <= 0.5) {
        return x * x / 3.0;
    }
    return (exp((x - HLG_C) / HLG_A) + HLG_B) / 12.0;
}

// HLG signal -> display light in nits through the BT.2100 OOTF on a
// 1000-nit nominal display (system gamma 1.2).
fn hlg_to_nits(rgb: vec3<f32>, color_space: u32) -> vec3<f32> {
    let scene = vec3<f32>(hlg_inverse_oetf(rgb.r), hlg_inverse_oetf(rgb.g), hlg_inverse_oetf(rgb.b));
    let ys = max(dot(luma_weights(color_space), scene), TINY);
    return HLG_NOMINAL_PEAK_NITS * pow(ys, HLG_GAMMA - 1.0) * scene;
}

// ITU-R BT.2087 linear BT.2020 -> linear BT.709 primaries (may leave the
// [0, 1] cube; `gamut_clip` brings it back).
fn bt2020_to_bt709(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(vec3<f32>(1.6604910, -0.5876411, -0.0728499), c),
        dot(vec3<f32>(-0.1245505, 1.1328999, -0.0083494), c),
        dot(vec3<f32>(-0.0181508, -0.1005789, 1.1187297), c),
    );
}

// Exact CIE 1931 D65 linear BT.2020 -> linear Display P3 (rows sum to 1).
fn bt2020_to_display_p3(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(vec3<f32>(1.3435782526, -0.2821796705, -0.0613985821), c),
        dot(vec3<f32>(-0.0652974528, 1.0757879158, -0.0104904631), c),
        dot(vec3<f32>(0.0028217873, -0.0195984945, 1.0167767073), c),
    );
}

// Linear BT.709 -> linear Display P3 (BT.709 lies inside P3).
fn bt709_to_display_p3(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(vec3<f32>(0.8224619687, 0.1775380313, 0.0), c),
        dot(vec3<f32>(0.0331941989, 0.9668058011, 0.0), c),
        dot(vec3<f32>(0.0170826307, 0.0723974407, 0.9105199286), c),
    );
}

// Luminance weights of the output primaries.
fn target_luma() -> vec3<f32> {
    if (params.output_gamut == GAMUT_P3) {
        return LUMA_P3;
    }
    return LUMA_709;
}

// Linear output-gamut RGB -> Oklab LMS.
fn target_to_lms(c: vec3<f32>) -> vec3<f32> {
    if (params.output_gamut == GAMUT_P3) {
        return vec3<f32>(
            dot(vec3<f32>(0.4813798544, 0.4621183697, 0.0565017758), c),
            dot(vec3<f32>(0.2288319449, 0.6532168128, 0.1179512422), c),
            dot(vec3<f32>(0.0839457557, 0.2241652689, 0.6918889754), c),
        );
    }
    return vec3<f32>(
        dot(vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929), c),
        dot(vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566), c),
        dot(vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005), c),
    );
}

// Oklab LMS -> linear output-gamut RGB.
fn lms_to_target(c: vec3<f32>) -> vec3<f32> {
    if (params.output_gamut == GAMUT_P3) {
        return vec3<f32>(
            dot(vec3<f32>(3.1277689867, -2.2571357955, 0.1293668086), c),
            dot(vec3<f32>(-1.0910090474, 2.4133317583, -0.3223227107), c),
            dot(vec3<f32>(-0.0260108132, -0.5080413257, 1.5340521389), c),
        );
    }
    return vec3<f32>(
        dot(vec3<f32>(4.0767416613, -3.3077115904, 0.2309699287), c),
        dot(vec3<f32>(-1.2684380041, 2.6097574007, -0.3413193963), c),
        dot(vec3<f32>(-0.0041960865, -0.7034186145, 1.7076147009), c),
    );
}

// Sign-keeping cube root (out-of-gamut colour has negative LMS).
fn cbrt3(v: vec3<f32>) -> vec3<f32> {
    return sign(v) * pow(max(abs(v), vec3<f32>(TINY)), vec3<f32>(1.0 / 3.0));
}

// Oklab of the cube-root LMS `q`: L, a, b. The inverse matrix's first
// column is all ones, so the colour of the same L and hue at s times the
// chroma has cube-root LMS L + s * (q - L): chroma search works on q alone.
const OKLAB_L: vec3<f32> = vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468);
const OKLAB_A: vec3<f32> = vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099);
const OKLAB_B: vec3<f32> = vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660);

// How far linear RGB is outside the [0, 1] cube (<= 0 inside).
fn gamut_excess(c: vec3<f32>) -> f32 {
    return max(max(c.r, max(c.g, c.b)) - 1.0, -min(c.r, min(c.g, c.b)));
}

// Tolerance of the gamut tests.
const GAMUT_EPS: f32 = 1e-4;

// Linear target RGB of lightness `l` (cube root LMS `l`) and chroma `s`
// times that of `dq` = q - l.
fn chroma_scaled(l: f32, dq: vec3<f32>, s: f32) -> vec3<f32> {
    let q = vec3<f32>(l) + s * dq;
    return lms_to_target(q * q * q);
}

// Fast path of gamut_map_oklab, no cube roots: RGB whose largest channel
// is at most GAMUT_FAST_RATIO times its smallest and with
// max + GAMUT_FAST_SPREAD * (max - min) <= GAMUT_FAST_MAX stays inside the
// cube with chroma / GAMUT_KNEE, so the mapping leaves it untouched (the
// GLES shader explains the bound; hdr_math_tests checks it).
const GAMUT_FAST_RATIO: f32 = 6.0;
const GAMUT_FAST_SPREAD: f32 = 0.3;
const GAMUT_FAST_MAX: f32 = 0.98;

// Perceptual gamut mapping of linear output-gamut RGB: keeps Oklab
// lightness and hue angle, finds the gamut's chroma limit C_max(L, h) and
// compresses chroma with a soft knee: untouched below GAMUT_KNEE * C_max,
// then a tanh roll-off (C1 at the knee) that approaches C_max, so
// saturated highlights keep their hue and gradients stay smooth. C_max: 6
// bisection steps on the chroma scale, then one regula falsi step on the
// gamut excess (the bracket ends' excess is known up front).
fn gamut_map_oklab(rgb: vec3<f32>) -> vec3<f32> {
    let hi_c = max(rgb.r, max(rgb.g, rgb.b));
    let lo_c = min(rgb.r, min(rgb.g, rgb.b));
    if (hi_c + GAMUT_FAST_SPREAD * (hi_c - lo_c) <= GAMUT_FAST_MAX
        && hi_c <= GAMUT_FAST_RATIO * lo_c) {
        return rgb;
    }
    let q = cbrt3(target_to_lms(rgb));
    let l = dot(OKLAB_L, q);
    if (l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let c = length(vec2<f32>(dot(OKLAB_A, q), dot(OKLAB_B, q)));
    if (c < 1e-6) {
        return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let dq = q - vec3<f32>(l);
    // Still inside with chroma / knee: C <= knee * C_max, nothing to do.
    let e_knee = gamut_excess(chroma_scaled(l, dq, 1.0 / GAMUT_KNEE));
    if (e_knee <= GAMUT_EPS) {
        return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    // Bracket of C_max / C: [1, 1 / knee] when the colour is inside, else
    // [0, 1] (scale 0 is the grey of lightness l).
    let e_rgb = gamut_excess(rgb);
    let g = l * l * l;
    var lo = 0.0;
    var hi = 1.0;
    var e_lo = max(g - 1.0, -g);
    var e_hi = e_rgb;
    if (e_rgb <= GAMUT_EPS) {
        lo = 1.0;
        hi = 1.0 / GAMUT_KNEE;
        e_lo = e_rgb;
        e_hi = e_knee;
    }
    for (var i = 0; i < 6; i = i + 1) {
        let mid = 0.5 * (lo + hi);
        let e = gamut_excess(chroma_scaled(l, dq, mid));
        if (e <= GAMUT_EPS) {
            lo = mid;
            e_lo = e;
        } else {
            hi = mid;
            e_hi = e;
        }
    }
    let t = clamp((GAMUT_EPS - e_lo) / max(e_hi - e_lo, 1e-9), 0.0, 1.0);
    let s_max = max(lo + (hi - lo) * t, 1e-6 / c);
    let d = 1.0 / s_max;
    var d2 = d;
    if (d > GAMUT_KNEE) {
        d2 = GAMUT_KNEE + (1.0 - GAMUT_KNEE) * stanh((d - GAMUT_KNEE) / (1.0 - GAMUT_KNEE));
    }
    let mapped = chroma_scaled(l, dq, d2 * s_max);
    return clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Brings linear output-gamut RGB into [0, 1]: Oklab soft mapping or the
// desaturating clip, per `perceptual_gamut`.
fn map_gamut(rgb: vec3<f32>) -> vec3<f32> {
    if (params.perceptual_gamut == 1u) {
        return gamut_map_oklab(rgb);
    }
    return gamut_clip(rgb, dot(target_luma(), rgb));
}

// Pulls linear `rgb` toward its luminance `y` just enough to land in
// [0, 1]: keeps luminance and hue, gives up saturation instead of clipping
// channels one by one.
fn gamut_clip(rgb: vec3<f32>, y_in: f32) -> vec3<f32> {
    let y = clamp(y_in, 0.0, 1.0);
    let hi = max(rgb.r, max(rgb.g, rgb.b));
    let lo = min(rgb.r, min(rgb.g, rgb.b));
    var s = 1.0;
    if (hi > 1.0) {
        s = min(s, (1.0 - y) / max(hi - y, 1e-6));
    }
    if (lo < 0.0) {
        s = min(s, y / max(y - lo, 1e-6));
    }
    let mapped = vec3<f32>(y) + (rgb - vec3<f32>(y)) * clamp(s, 0.0, 1.0);
    return clamp(mapped, vec3<f32>(0.0), vec3<f32>(1.0));
}

// ITU-R BT.2390 EETF (black lift omitted: source and target black are 0).
// `e1` is the PQ signal normalised to the source peak, `max_lum` the target
// peak on the same scale; returns the mapped normalised signal.
fn bt2390_eetf(e1: f32, max_lum: f32) -> f32 {
    let ks = max(1.5 * max_lum - 0.5, 0.0);
    if (e1 <= ks || ks >= 1.0) {
        return e1;
    }
    let t = (e1 - ks) / (1.0 - ks);
    let t2 = t * t;
    let t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * ks
        + (t3 - 2.0 * t2 + t) * (1.0 - ks)
        + (-2.0 * t3 + 3.0 * t2) * max_lum;
}

// Monotonic Hermite spline in absolute PQ: 1:1 below the knee, then a
// cubic from (knee, knee) with slope 1 to (src, dst) with slope
// SPLINE_END_BETA * secant (mirrors the GLES shader).
fn spline_pq(x: f32, src: f32, dst: f32) -> f32 {
    if (src <= dst) {
        return x;
    }
    let k = max((SPLINE_KNEE_ALPHA * dst - src) / (SPLINE_KNEE_ALPHA - 1.0), 0.0);
    if (x <= k) {
        return x;
    }
    let w = src - k;
    let t = clamp((x - k) / w, 0.0, 1.0);
    let t2 = t * t;
    let t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * k
        + (t3 - 2.0 * t2 + t) * w
        + (-2.0 * t3 + 3.0 * t2) * dst
        + (t3 - t2) * SPLINE_END_BETA * (dst - k);
}

// Hable / Uncharted 2 filmic curve.
fn hable(x: f32) -> f32 {
    let a = 0.15;
    let b = 0.50;
    let c = 0.10;
    let d = 0.20;
    let e = 0.02;
    let f = 0.30;
    return (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f;
}

// Linear display light in nits, in the output primaries (luma `weights`)
// -> linear SDR (1.0 = reference white), not yet gamut-mapped. The curve
// (BT.2390 EETF or the spline in the PQ domain, Hable or extended Reinhard
// per `hdr_mode`) runs on luminance and the colour is scaled with it, so
// hue holds; highlights lose some colour.
fn tone_map(nits: vec3<f32>, weights: vec3<f32>) -> vec3<f32> {
    let ref_white = max(params.ref_white_nits, 1.0);
    let peak = max(params.peak_nits, ref_white);
    let y_in = dot(weights, nits);
    if (y_in <= 1e-6) {
        return vec3<f32>(0.0);
    }
    var y_out: f32;
    if (params.hdr_mode == HDR_HABLE) {
        let white = hable(peak / ref_white * HABLE_EXPOSURE);
        y_out = min(hable(y_in / ref_white * HABLE_EXPOSURE) / max(white, 1e-6), 1.0);
    } else if (params.hdr_mode == HDR_REINHARD) {
        let l = y_in / ref_white;
        let lw = peak / ref_white;
        y_out = min(l * (1.0 + l / (lw * lw)) / (1.0 + l), 1.0);
    } else if (params.hdr_mode == HDR_SPLINE) {
        let src_pq = max(params.tone_src_pq, 1e-6);
        let dst_pq = params.tone_dst_pq;
        let x = min(pq_inverse_eotf(y_in / PQ_MAX_NITS), src_pq);
        y_out = min(pq_eotf(spline_pq(x, src_pq, dst_pq)) * PQ_MAX_NITS / ref_white, 1.0);
    } else {
        let src_pq = max(params.tone_src_pq, 1e-6);
        let e1 = min(pq_inverse_eotf(y_in / PQ_MAX_NITS) / src_pq, 1.0);
        let max_lum = params.tone_dst_pq / src_pq;
        let e2 = bt2390_eetf(e1, max_lum);
        y_out = min(pq_eotf(e2 * src_pq) * PQ_MAX_NITS / ref_white, 1.0);
    }
    var rgb = nits * (y_out / y_in);
    let desat = HIGHLIGHT_DESAT * clamp(1.0 - ref_white / y_in, 0.0, 1.0);
    return mix(rgb, vec3<f32>(y_out), desat);
}

fn srgb_oetf(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

// Non-linear source RGB -> the gamma-encoded BT.709 values the surface shows.
fn to_display(rgb: vec3<f32>) -> vec3<f32> {
    let transfer = params.transfer;
    let color_space = params.color_space;
    // Dolby Vision IPT-PQ-c2 is always PQ.
    if (transfer == TRANSFER_PQ || transfer == TRANSFER_HLG || color_space == CS_DV_IPT) {
        if (params.hdr_mode == HDR_PASSTHROUGH) {
            if (color_space == CS_DV_IPT) {
                // Native HDR output wants BT.2020 PQ, not L'M'S'.
                let l = clamp(dv_lms_to_bt2020(pq_to_nits(rgb)) / PQ_MAX_NITS, vec3<f32>(0.0), vec3<f32>(1.0));
                return vec3<f32>(pq_inverse_eotf(l.r), pq_inverse_eotf(l.g), pq_inverse_eotf(l.b));
            }
            // Native HDR output: the PQ / HLG signal goes out as is.
            return rgb;
        }
        var nits: vec3<f32>;
        if (color_space == CS_DV_IPT) {
            // PQ L'M'S' -> linear LMS -> linear BT.2020.
            nits = dv_lms_to_bt2020(pq_to_nits(rgb));
        } else if (transfer == TRANSFER_PQ) {
            nits = pq_to_nits(rgb);
        } else {
            nits = hlg_to_nits(rgb, color_space);
        }
        nits = to_target_primaries(nits, color_space);
        return srgb_oetf(map_gamut(tone_map(nits, target_luma())));
    }
    if (color_space == CS_BT2020) {
        // SDR BT.2020: BT.1886 linearise, map primaries, re-encode.
        let lin = to_target_primaries(pow(max(rgb, vec3<f32>(TINY)), vec3<f32>(2.4)), color_space);
        return pow(max(map_gamut(lin), vec3<f32>(TINY)), vec3<f32>(1.0 / 2.4));
    }
    if (params.output_gamut == GAMUT_P3) {
        // SDR BT.709 / BT.601 on a P3 surface: re-express in P3 so it is
        // not stretched to the wider primaries (BT.709 fits inside P3).
        let lin = bt709_to_display_p3(pow(max(rgb, vec3<f32>(TINY)), vec3<f32>(2.4)));
        return pow(clamp(lin, vec3<f32>(TINY), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.4));
    }
    // SDR BT.709 / BT.601: the signal is shown as is.
    return rgb;
}

// Linear light in the source primaries -> the output primaries. BT.601 /
// BT.709 sources are taken as BT.709 primaries.
fn to_target_primaries(c: vec3<f32>, color_space: u32) -> vec3<f32> {
    if (color_space == CS_BT2020 || color_space == CS_DV_IPT) {
        if (params.output_gamut == GAMUT_P3) {
            return bt2020_to_display_p3(c);
        }
        return bt2020_to_bt709(c);
    }
    if (params.output_gamut == GAMUT_P3) {
        return bt709_to_display_p3(c);
    }
    return c;
}

fn srgb_eotf(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((max(c, vec3<f32>(0.04045)) + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// Brightness, contrast (around mid-grey), Rec.709 saturation and gamma on
// display-referred RGB; exactly the input when all four are neutral.
fn picture_adjust(rgb: vec3<f32>) -> vec3<f32> {
    if (params.brightness == 0.0 && params.contrast == 1.0
        && params.saturation == 1.0 && params.gamma == 1.0) {
        return rgb;
    }
    var c = (rgb - vec3<f32>(0.5)) * params.contrast + vec3<f32>(0.5 + params.brightness);
    c = mix(vec3<f32>(dot(c, LUMA_709)), c, params.saturation);
    c = pow(max(c, vec3<f32>(TINY)), vec3<f32>(1.0 / max(params.gamma, 1e-3)));
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Interleaved gradient noise (Jimenez 2014): cheap, well spread, no texture.
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

// Triangular-PDF dither of +-1 step of the surface, so 10-bit and
// tone-mapped gradients do not band (as in the GLES shader). Black and white
// stay exact.
const DITHER_EDGE: f32 = 1.0 / 4096.0;
fn dither(c: vec3<f32>, at: vec2<f32>) -> vec3<f32> {
    let u = 2.0 * ign(at) - 1.0;
    let d = sign(u) * (1.0 - sqrt(max(1.0 - abs(u), 0.0))) * params.dither_lsb;
    let inside = select(
        vec3<f32>(0.0),
        vec3<f32>(1.0),
        c > vec3<f32>(DITHER_EDGE) & c < vec3<f32>(1.0 - DITHER_EDGE),
    );
    return clamp(c + d * inside, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let display_uv = in.uv;
    // Picture UV per output pixel, taken before any branch so the
    // derivatives are well defined.
    let along_x = dpdx(rotate_uv(display_uv, params.rotation));
    let along_y = dpdy(rotate_uv(display_uv, params.rotation));
    if (any(display_uv < vec2<f32>(0.0)) || any(display_uv > vec2<f32>(1.0))) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let uv = rotate_uv(display_uv, params.rotation);
    tap_a = 0.25 * (along_x + along_y);
    tap_b = 0.25 * (along_x - along_y);

    // Explicit LOD keeps sampling valid in this non-uniform branch.
    if (params.format_mode == FORMAT_RGBA8) {
        // One filter per picture: bicubic replaces the bilinear fetch
        // instead of running after it.
        var rgba: vec4<f32>;
        if (params.high_quality == 1u) {
            rgba = catmull_rom_f32(rgba_tex, uv);
        } else {
            rgba = textureSampleLevel(rgba_tex, picture_sampler, uv, 0.0);
        }
        var shown = rgba.rgb;
        if (params.output_gamut == GAMUT_P3) {
            // sRGB pictures on a P3 surface.
            shown = srgb_oetf(clamp(bt709_to_display_p3(srgb_eotf(shown)), vec3<f32>(0.0), vec3<f32>(1.0)));
        }
        return vec4<f32>(finite01(picture_adjust(shown)), 1.0);
    }

    var size = vec2<f32>(textureDimensions(y_tex));
    if (params.format_mode == FORMAT_P010 && params.sample_mode == 1u) {
        size = vec2<f32>(textureDimensions(y_u16));
    }
    minified = any((abs(along_x) + abs(along_y)) * size > vec2<f32>(2.05));
    var rgb: vec3<f32>;
    if (params.format_mode == FORMAT_P010) {
        rgb = p010_to_rgb(sample_p010_codes(uv), params.color_space);
    } else {
        let y_code = sample_luma(uv);
        let chroma = textureSampleLevel(uv_tex, picture_sampler, chroma_uv(uv, textureDimensions(uv_tex)), 0.0).rg;
        rgb = ycbcr_to_rgb(y_code, chroma.x, chroma.y, params.color_space);
    }
    // NaN scrubbed before the dither (its clamp would pass a NaN on).
    return vec4<f32>(dither(finite01(picture_adjust(to_display(rgb))), in.position.xy), 1.0);
}
