// Veylo's picture: one text for Direct3D (HLSL) and Metal (`VEYLO_METAL`), a port of the GLES colour pipeline
// (dmabuf_egl.rs FRAGMENT_BODY). What the two say differently is said here, in front.

// Specialisation (picture.rs, `Stages`): a stage defined to 0 is compiled out where
// its constants would skip it anyway. Undefined = the full uber-shader.
#ifndef VEYLO_HDR
#define VEYLO_HDR 1
#endif
#ifndef VEYLO_BICUBIC
#define VEYLO_BICUBIC 1
#endif
#ifndef VEYLO_POST
#define VEYLO_POST 1
#endif
#ifndef VEYLO_OKLAB
#define VEYLO_OKLAB 1
#endif
// 1: the picture is slice 0 of two Texture2DArray views of a hardware
// decoder's NV12 / P010 texture, its visible part inside a larger surface.
#ifndef VEYLO_ARRAY
#define VEYLO_ARRAY 0
#endif

#ifdef VEYLO_METAL

#include <metal_stdlib>
using namespace metal;
#define CONST constant
#define BRANCH
#define LOOP
#define TRUE3(b) float3(b)
#define out_float2 thread float2&
#define frac fract
#define ddx dfdx
#define ddy dfdy
#define asuint as_type<uint>
// HLSL takes one number for each part of a vector, Metal does not.
inline float pow_(float a, float b) { return pow(a, b); }
inline float3 pow_(float3 a, float b) { return pow(a, float3(b)); }
inline float max_(float a, float b) { return max(a, b); }
inline float2 max_(float2 a, float b) { return max(a, float2(b)); }
inline float3 max_(float3 a, float b) { return max(a, float3(b)); }
inline float clamp_(float a, float lo, float hi) { return clamp(a, lo, hi); }
inline float2 clamp_(float2 a, float2 lo, float2 hi) { return clamp(a, lo, hi); }
inline float3 clamp_(float3 a, float lo, float hi) { return clamp(a, float3(lo), float3(hi)); }
inline float3 step_(float3 edge, float a) { return step(edge, float3(a)); }
inline float4 step_(float4 edge, float4 a) { return step(edge, a); }
inline float lerp_(float a, float b, float t) { return a + (b - a) * t; }
inline float3 lerp_(float3 a, float3 b, float t) { return a + (b - a) * t; }
inline float3 lerp_(float3 a, float3 b, float3 t) { return a + (b - a) * t; }
#define pow pow_
#define max max_
#define clamp clamp_
#define step step_
#define lerp lerp_

struct Params {
    float4 transform;      // picture_uv = surface_uv * xy + zw
    float4 luma_bounds;    // min.xy, max.xy texel centres
    float4 chroma_bounds;
    float4 bcsg;           // brightness, contrast, saturation, gamma
    float4 tone;           // ref white, peak (nits), PQ of peak, PQ of white
    float4 tex;            // luma size.xy, chroma size.zw (texels)
    float4 enh;            // sharpness, deband, dither LSB, SDR white in HDR10 output
    int4 mode0;            // format, colour space, transfer, HDR curve
    int4 mode1;            // output gamut, perceptual gamut, range, rotation
    int4 mode2;            // bicubic, HDR10 output, decoder texture, Dolby Vision RPU
    float4 src;            // texture_uv = picture_uv * xy + zw (decoder texture)
    float4 siting;         // chroma lookup offset in chroma texels (ChromaLocation)
};
#define u_transform (params.transform)
#define u_luma_bounds (params.luma_bounds)
#define u_chroma_bounds (params.chroma_bounds)
#define u_bcsg (params.bcsg)
#define u_tone (params.tone)
#define u_tex (params.tex)
#define u_enh (params.enh)
#define u_mode0 (params.mode0)
#define u_mode1 (params.mode1)
#define u_mode2 (params.mode2)
#define u_src (params.src)
#define u_siting (params.siting)

#else

#define CONST static const
#define BRANCH [branch]
#define LOOP [loop]
#define TRUE3(b) ((float3)(b))
#define out_float2 out float2

cbuffer Params : register(b0) {
    float4 u_transform;      // picture_uv = surface_uv * xy + zw
    float4 u_luma_bounds;    // min.xy, max.xy texel centres
    float4 u_chroma_bounds;
    float4 u_bcsg;           // brightness, contrast, saturation, gamma
    float4 u_tone;           // ref white, peak (nits), PQ of peak, PQ of white
    float4 u_tex;            // luma size.xy, chroma size.zw (texels)
    float4 u_enh;            // sharpness, deband, dither LSB, SDR white in HDR10 output
    int4 u_mode0;            // format, colour space, transfer, HDR curve
    int4 u_mode1;            // output gamut, perceptual gamut, range, rotation
    int4 u_mode2;            // bicubic, HDR10 output, decoder texture, Dolby Vision RPU
    float4 u_src;            // texture_uv = picture_uv * xy + zw (decoder texture)
    float4 u_siting;         // chroma lookup offset in chroma texels (ChromaLocation)
};

// A frame's Dolby Vision RPU reshaping, DoviReshape::gpu_data (178 =
// DOVI_GPU_VEC4S): the offsets, then per component its bounds, interior
// pivots, one float4 of coefficients per piece and six of MMR weights per
// piece. Read only when u_dovi is 1.
cbuffer Dovi : register(b1) {
    float4 u_dovi_data[178];
};

#endif

#define u_ref_white u_tone.x
#define u_peak u_tone.y
#define u_tone_pq u_tone.zw
#define u_sharpness u_enh.x
#define u_deband u_enh.y
#define u_dither_lsb u_enh.z
#define u_sdr_white u_enh.w
#define u_format u_mode0.x
#define u_color_space u_mode0.y
#define u_transfer u_mode0.z
#define u_hdr_mode u_mode0.w
#define u_output_gamut u_mode1.x
#define u_perceptual_gamut u_mode1.y
#define u_range u_mode1.z
#define u_rotation u_mode1.w
#define u_hq u_mode2.x
#define u_output_pq u_mode2.y
#define u_dovi u_mode2.w

CONST int FORMAT_RGBA = 1;
CONST int FORMAT_P010 = 2;
CONST int CS_BT601 = 1;
CONST int CS_BT2020 = 2;
CONST int CS_DV_IPT = 3;
CONST int TRANSFER_PQ = 1;
CONST int TRANSFER_HLG = 2;
CONST int HDR_HABLE = 1;
CONST int HDR_REINHARD = 2;
CONST int HDR_PASSTHROUGH = 3;
CONST int HDR_SPLINE = 4;
CONST int GAMUT_P3 = 1;
CONST int RANGE_FULL = 1;
CONST float3 LUMA_709 = float3(0.2126, 0.7152, 0.0722);
CONST float3 LUMA_601 = float3(0.299, 0.587, 0.114);
CONST float3 LUMA_2020 = float3(0.2627, 0.6780, 0.0593);
CONST float3 LUMA_P3 = float3(0.2289746, 0.6917385, 0.0792869);
CONST float SPLINE_KNEE_ALPHA = 3.6;
CONST float SPLINE_END_BETA = 1.2;
CONST float GAMUT_KNEE = 0.82;
CONST float PQ_M1 = 0.1593017578125;
CONST float PQ_M2 = 78.84375;
CONST float PQ_C1 = 0.8359375;
CONST float PQ_C2 = 18.8515625;
CONST float PQ_C3 = 18.6875;
CONST float PQ_MAX_NITS = 10000.0;
CONST float HLG_A = 0.17883277;
CONST float HLG_B = 0.28466892;
CONST float HLG_C = 0.55991073;
CONST float HLG_GAMMA = 1.2;
CONST float HLG_NOMINAL_PEAK_NITS = 1000.0;
CONST float HIGHLIGHT_DESAT = 0.4;
CONST float TINY = 1e-20;
CONST float DEBAND_THRESHOLD = 0.035;
CONST float HABLE_EXPOSURE = 2.0;
CONST int DOVI_COMP_VEC4S = 59;
CONST int DOVI_MAX_PIECES = 8;
CONST float3 OKLAB_L = float3(0.2104542553, 0.7936177850, -0.0040720468);
CONST float3 OKLAB_A = float3(1.9779984951, -2.4285922050, 0.4505937099);
CONST float3 OKLAB_B = float3(0.0259040371, 0.7827717662, -0.8086757660);
CONST float GAMUT_EPS = 1e-4;
CONST float GAMUT_FAST_RATIO = 6.0;
CONST float GAMUT_FAST_SPREAD = 0.3;
CONST float GAMUT_FAST_MAX = 0.98;
CONST float DITHER_EDGE = 1.0 / 4096.0;

// (-1,-1), (3,-1), (-1,3): one triangle that covers the whole target. `at`: where a corner is in the picture, whose
// origin is at its top-left.
float4 corner(uint id, float4 transform, out_float2 at) {
    float x = float((id << 1) & 2) * 2.0 - 1.0;
    float y = float(id & 2) * 2.0 - 1.0;
    at = float2(x * 0.5 + 0.5, 0.5 - y * 0.5) * transform.xy + transform.zw;
    return float4(x, y, 0.0, 1.0);
}

#ifdef VEYLO_METAL

// (Metal has nothing of its own for a whole file: everything below belongs to one picture.)
struct Picture {
constant Params& params;
constant float4* u_dovi_data;
texture2d<float> y_tex;
texture2d<float> uv_tex;
sampler samp;
#define Y_TAP(p) y_tex.sample(samp, (p), level(0.0))
#define C_TAP(p) uv_tex.sample(samp, (p), level(0.0))

#else

SamplerState samp : register(s0);
// Every tap goes through these: the colour pipeline works in picture UV
// (0..1 over the visible picture, with its own texel bounds), whichever
// texture the picture lives in.
#if VEYLO_ARRAY
Texture2DArray<float4> y_tex : register(t0);
Texture2DArray<float4> uv_tex : register(t1);
#define Y_TAP(p) y_tex.SampleLevel(samp, float3((p) * u_src.xy + u_src.zw, 0.0), 0.0)
#define C_TAP(p) uv_tex.SampleLevel(samp, float3((p) * u_src.xy + u_src.zw, 0.0), 0.0)
#else
Texture2D<float4> y_tex : register(t0);
Texture2D<float4> uv_tex : register(t1);
#define Y_TAP(p) y_tex.SampleLevel(samp, (p), 0.0)
#define C_TAP(p) uv_tex.SampleLevel(samp, (p), 0.0)
#endif

#endif







// tanh as (e^2x - 1) / (e^2x + 1), which this compiler makes of it, is
// inf / inf from x = 44 on: NaN, and black spots in the brightest colours.
float stanh(float x) {
    return tanh(clamp(x, -10.0, 10.0));
}

// Final colour: NaN to 0, then [0, 1]. The test works on the bits, so no
// optimisation can fold it away.
float3 finite01(float3 c) {
    bool bad = (asuint(c.r + c.g + c.b) & 0x7fffffffu) > 0x7f800000u;
    return saturate(bad ? float3(0.0, 0.0, 0.0) : c);
}

float3 dv_ipt_to_lms_pq(float i, float p, float t) {
    float3 c = float3(i, p, t);
    return float3(
        dot(float3(1.0, 0.0975689305, 0.2052264332), c),
        dot(float3(1.0, -0.1138764855, 0.1332171584), c),
        dot(float3(1.0, 0.0326151099, -0.6768871831), c));
}

float3 dv_lms_to_bt2020(float3 c) {
    return float3(
        dot(float3(3.2387314573, -2.3254943749, 0.0867629176), c),
        dot(float3(-0.7192911118, 1.8782684789, -0.1589773671), c),
        dot(float3(-0.0028079651, -0.0715369729, 1.0743449380), c));
}

// Dolby Vision RPU reshaping (libplacebo pl_shader_dovi_reshape):
// component c of the reshaped signal, from the clamped base layer sample
// sig (fractions of full scale).

float dovi_component(int c, float s, float3 sig) {
    int base = 1 + c * DOVI_COMP_VEC4S;
    float4 bounds = u_dovi_data[base];
    // The piece: one past each interior pivot s reaches (unused pivot
    // slots hold 1e9).
    int piece = int(dot(step(u_dovi_data[base + 1], (float4)s), (float4)1.0)
        + dot(step(u_dovi_data[base + 2], (float4)s), (float4)1.0));
    float4 k = u_dovi_data[base + 3 + piece];
    float v;
    if (k.w == 0.0) {
        // Polynomial of the component itself.
        v = (k.z * s + k.y) * s + k.x;
    } else {
        // MMR (k.w = order) of all three components and their products.
        int m = base + 3 + DOVI_MAX_PIECES + 6 * piece;
        float4 x = float4(sig.x * sig.y, sig.x * sig.z, sig.y * sig.z, sig.x * sig.y * sig.z);
        v = k.x + dot(u_dovi_data[m].xyz, sig) + dot(u_dovi_data[m + 1], x);
        if (k.w >= 2.0) {
            v += dot(u_dovi_data[m + 2].xyz, sig * sig) + dot(u_dovi_data[m + 3], x * x);
            if (k.w >= 3.0) {
                v += dot(u_dovi_data[m + 4].xyz, sig * sig * sig)
                    + dot(u_dovi_data[m + 5], x * x * x);
            }
        }
    }
    return clamp(v, bounds.x, bounds.y);
}

// A Dolby Vision base layer sample (fractions of full scale) -> reshaped
// I'P'T' less the RPU's offsets -> PQ-coded L'M'S'.
float3 dovi_to_lms_pq(float3 sig) {
    sig = saturate(sig);
    float3 ipt = float3(
        dovi_component(0, sig.x, sig),
        dovi_component(1, sig.y, sig),
        dovi_component(2, sig.z, sig)) - u_dovi_data[0].xyz;
    return saturate(dv_ipt_to_lms_pq(ipt.x, ipt.y, ipt.z));
}

// Y' in [0, 1], Cb/Cr in [-0.5, 0.5]; non-linear RGB in [0, 1] out
// (for CS_DV_IPT: I, P, T in -> PQ-coded L'M'S' out).
float3 ycbcr_norm_to_rgb(float y, float cb, float cr, int cs) {
    float3 rgb;
    if (cs == CS_DV_IPT) {
        rgb = dv_ipt_to_lms_pq(y, cb, cr);
    } else if (cs == CS_BT601) {
        rgb = float3(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb);
    } else if (cs == CS_BT2020) {
        rgb = float3(y + 1.4746 * cr, y - 0.164553 * cb - 0.571353 * cr, y + 1.8814 * cb);
    } else {
        rgb = float3(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb);
    }
    return saturate(rgb);
}

float3 ycbcr8_to_rgb(float3 s, int cs) {
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(s);
    }
    if (u_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(s.x, s.y - 128.0 / 255.0, s.z - 128.0 / 255.0, cs);
    }
    return ycbcr_norm_to_rgb(
        (s.x * 255.0 - 16.0) / 219.0,
        (s.y * 255.0 - 128.0) / 224.0,
        (s.z * 255.0 - 128.0) / 224.0,
        cs);
}

float3 p010_to_rgb(float3 codes, int cs) {
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(codes / 1023.0);
    }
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

float3 luma_weights(int cs) {
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return LUMA_2020;
    }
    if (cs == CS_BT601) {
        return LUMA_601;
    }
    return LUMA_709;
}

float pq_eotf(float e) {
    float p = pow(max(saturate(e), TINY), 1.0 / PQ_M2);
    float num = max(p - PQ_C1, 0.0);
    float den = PQ_C2 - PQ_C3 * p;
    return pow(max(num / den, TINY), 1.0 / PQ_M1);
}

float pq_inverse_eotf(float l) {
    float p = pow(max(saturate(l), TINY), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

float3 pq_to_nits(float3 rgb) {
    return float3(pq_eotf(rgb.r), pq_eotf(rgb.g), pq_eotf(rgb.b)) * PQ_MAX_NITS;
}

float3 nits_to_pq(float3 nits) {
    float3 l = saturate(nits / PQ_MAX_NITS);
    return float3(pq_inverse_eotf(l.r), pq_inverse_eotf(l.g), pq_inverse_eotf(l.b));
}

float hlg_inverse_oetf(float e) {
    float x = saturate(e);
    if (x <= 0.5) {
        return x * x / 3.0;
    }
    return (exp((x - HLG_C) / HLG_A) + HLG_B) / 12.0;
}

float3 hlg_to_nits(float3 rgb, int cs) {
    float3 scene = float3(hlg_inverse_oetf(rgb.r), hlg_inverse_oetf(rgb.g), hlg_inverse_oetf(rgb.b));
    float ys = max(dot(luma_weights(cs), scene), TINY);
    return HLG_NOMINAL_PEAK_NITS * pow(ys, HLG_GAMMA - 1.0) * scene;
}

float3 signal_to_nits(float3 rgb, int cs) {
    if (cs == CS_DV_IPT) {
        return dv_lms_to_bt2020(pq_to_nits(rgb));
    }
    if (u_transfer == TRANSFER_HLG) {
        return hlg_to_nits(rgb, cs);
    }
    return pq_to_nits(rgb);
}

float3 bt2020_to_bt709(float3 c) {
    return float3(
        dot(float3(1.6604910, -0.5876411, -0.0728499), c),
        dot(float3(-0.1245505, 1.1328999, -0.0083494), c),
        dot(float3(-0.0181508, -0.1005789, 1.1187297), c));
}

float3 bt2020_to_display_p3(float3 c) {
    return float3(
        dot(float3(1.3435782526, -0.2821796705, -0.0613985821), c),
        dot(float3(-0.0652974528, 1.0757879158, -0.0104904631), c),
        dot(float3(0.0028217873, -0.0195984945, 1.0167767073), c));
}

float3 bt709_to_display_p3(float3 c) {
    return float3(
        dot(float3(0.8224619687, 0.1775380313, 0.0), c),
        dot(float3(0.0331941989, 0.9668058011, 0.0), c),
        dot(float3(0.0170826307, 0.0723974407, 0.9105199286), c));
}

// Linear BT.709 -> linear BT.2020 (ITU-R BT.2087), for HDR10 output.
float3 bt709_to_bt2020(float3 c) {
    return float3(
        dot(float3(0.6274039, 0.3292830, 0.0433131), c),
        dot(float3(0.0690973, 0.9195404, 0.0113623), c),
        dot(float3(0.0163914, 0.0880133, 0.8955953), c));
}

float3 target_luma() {
    return u_output_gamut == GAMUT_P3 ? LUMA_P3 : LUMA_709;
}

float3 to_target_primaries(float3 c, int cs) {
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return u_output_gamut == GAMUT_P3 ? bt2020_to_display_p3(c) : bt2020_to_bt709(c);
    }
    return u_output_gamut == GAMUT_P3 ? bt709_to_display_p3(c) : c;
}

float3 target_to_lms(float3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return float3(
            dot(float3(0.4813798544, 0.4621183697, 0.0565017758), c),
            dot(float3(0.2288319449, 0.6532168128, 0.1179512422), c),
            dot(float3(0.0839457557, 0.2241652689, 0.6918889754), c));
    }
    return float3(
        dot(float3(0.4122214708, 0.5363325363, 0.0514459929), c),
        dot(float3(0.2119034982, 0.6806995451, 0.1073969566), c),
        dot(float3(0.0883024619, 0.2817188376, 0.6299787005), c));
}

float3 lms_to_target(float3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return float3(
            dot(float3(3.1277689867, -2.2571357955, 0.1293668086), c),
            dot(float3(-1.0910090474, 2.4133317583, -0.3223227107), c),
            dot(float3(-0.0260108132, -0.5080413257, 1.5340521389), c));
    }
    return float3(
        dot(float3(4.0767416613, -3.3077115904, 0.2309699287), c),
        dot(float3(-1.2684380041, 2.6097574007, -0.3413193963), c),
        dot(float3(-0.0041960865, -0.7034186145, 1.7076147009), c));
}

float3 cbrt3(float3 v) {
    return sign(v) * pow(max(abs(v), TINY), 1.0 / 3.0);
}


float gamut_excess(float3 c) {
    return max(max(c.r, max(c.g, c.b)) - 1.0, -min(c.r, min(c.g, c.b)));
}


float3 chroma_scaled(float l, float3 dq, float s) {
    float3 q = (float3)l + s * dq;
    return lms_to_target(q * q * q);
}


// Perceptual gamut mapping in Oklab (see the GLES shader for the details).
float3 gamut_map_oklab(float3 rgb) {
    float hi_c = max(rgb.r, max(rgb.g, rgb.b));
    float lo_c = min(rgb.r, min(rgb.g, rgb.b));
    if (hi_c + GAMUT_FAST_SPREAD * (hi_c - lo_c) <= GAMUT_FAST_MAX
            && hi_c <= GAMUT_FAST_RATIO * lo_c) {
        return rgb;
    }
    float3 q = cbrt3(target_to_lms(rgb));
    float l = dot(OKLAB_L, q);
    if (l <= 0.0) {
        return float3(0.0, 0.0, 0.0);
    }
    float c = length(float2(dot(OKLAB_A, q), dot(OKLAB_B, q)));
    if (c < 1e-6) {
        return saturate(rgb);
    }
    float3 dq = q - (float3)l;
    float e_knee = gamut_excess(chroma_scaled(l, dq, 1.0 / GAMUT_KNEE));
    if (e_knee <= GAMUT_EPS) {
        return saturate(rgb);
    }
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
    LOOP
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
    float t = saturate((GAMUT_EPS - e_lo) / max(e_hi - e_lo, 1e-9));
    float s_max = max(lo + (hi - lo) * t, 1e-6 / c);
    float d = 1.0 / s_max;
    if (d > GAMUT_KNEE) {
        d = GAMUT_KNEE + (1.0 - GAMUT_KNEE) * stanh((d - GAMUT_KNEE) / (1.0 - GAMUT_KNEE));
    }
    return saturate(chroma_scaled(l, dq, d * s_max));
}

float3 gamut_clip(float3 rgb, float y_in) {
    float y = saturate(y_in);
    float hi = max(rgb.r, max(rgb.g, rgb.b));
    float lo = min(rgb.r, min(rgb.g, rgb.b));
    float s = 1.0;
    if (hi > 1.0) {
        s = min(s, (1.0 - y) / max(hi - y, 1e-6));
    }
    if (lo < 0.0) {
        s = min(s, y / max(y - lo, 1e-6));
    }
    float3 mapped = (float3)y + (rgb - (float3)y) * saturate(s);
    return saturate(mapped);
}

float3 map_gamut(float3 rgb) {
#if VEYLO_OKLAB
    if (u_perceptual_gamut == 1) {
        return gamut_map_oklab(rgb);
    }
#endif
    return gamut_clip(rgb, dot(target_luma(), rgb));
}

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

float spline_pq(float x, float src, float dst) {
    if (src <= dst) {
        return x;
    }
    float k = max((SPLINE_KNEE_ALPHA * dst - src) / (SPLINE_KNEE_ALPHA - 1.0), 0.0);
    if (x <= k) {
        return x;
    }
    float w = src - k;
    float t = saturate((x - k) / w);
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * k
        + (t3 - 2.0 * t2 + t) * w
        + (-2.0 * t3 + 3.0 * t2) * dst
        + (t3 - t2) * SPLINE_END_BETA * (dst - k);
}

float hable(float x) {
    const float A = 0.15;
    const float B = 0.50;
    const float C = 0.10;
    const float D = 0.20;
    const float E = 0.02;
    const float F = 0.30;
    return (x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F) - E / F;
}

float tone_pq(float x) {
    float src_pq = u_tone_pq.x;
    float dst_pq = u_tone_pq.y;
    if (u_hdr_mode == HDR_SPLINE) {
        return min(spline_pq(min(x, src_pq), src_pq, dst_pq), dst_pq);
    }
    float e1 = min(x / src_pq, 1.0);
    return min(bt2390_eetf(e1, dst_pq / src_pq) * src_pq, dst_pq);
}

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

// Tone curve on luminance in the source primaries; linear light relative
// to the target white out, not yet gamut-mapped.
float3 tone_map(float3 nits, float3 weights) {
    float ref_white = max(u_ref_white, 1.0);
    float peak = max(u_peak, ref_white);
    float y_in = dot(weights, nits);
    if (y_in <= 1e-6) {
        return float3(0.0, 0.0, 0.0);
    }
    float y_out = saturate(tone_curve(y_in, ref_white, peak));
    float3 rgb = nits * (y_out / y_in);
    float desat = HIGHLIGHT_DESAT * saturate(1.0 - ref_white / y_in);
    return lerp(rgb, (float3)y_out, desat);
}

float3 srgb_oetf(float3 c) {
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, 0.0031308), 1.0 / 2.4) - 0.055;
    return lerp(hi, lo, step(c, 0.0031308));
}

float3 srgb_eotf(float3 c) {
    float3 lo = c / 12.92;
    float3 hi = pow((max(c, 0.04045) + 0.055) / 1.055, 2.4);
    return lerp(hi, lo, step(c, 0.04045));
}

// Light the display does not have, brought into its range (u_ref_white is its
// peak then): the curve on the luminance, the colour kept, and no primary past
// the peak.
float3 within_display(float3 nits) {
    float y_in = dot(LUMA_2020, nits);
    if (y_in <= 1e-6) {
        return nits;
    }
    float x = pq_inverse_eotf(y_in / PQ_MAX_NITS);
    float3 rgb = nits * (pq_eotf(tone_pq(x)) * PQ_MAX_NITS / y_in);
    float most = max(rgb.r, max(rgb.g, rgb.b));
    return rgb * min(1.0, u_ref_white / max(most, 1e-6));
}

// Decoded R'G'B' (or DV L'M'S') -> ST 2084 PQ BT.2020 for an HDR10
// swapchain: PQ as is where the display has the light for it, HLG through the
// BT.2100 OOTF, SDR at the SDR white.
float3 to_hdr10(float3 rgb) {
    bool dim_display = u_siting.z > 0.5;
    if (u_transfer == TRANSFER_PQ && u_color_space != CS_DV_IPT && !dim_display) {
        return rgb;
    }
    float3 nits;
    if (u_color_space == CS_DV_IPT || u_transfer == TRANSFER_PQ) {
        nits = signal_to_nits(rgb, u_color_space);
    } else if (u_transfer == TRANSFER_HLG) {
        nits = hlg_to_nits(rgb, u_color_space);
    } else {
        nits = pow(max(rgb, TINY), 2.4) * u_sdr_white;
    }
    if (u_color_space != CS_BT2020 && u_color_space != CS_DV_IPT) {
        nits = max(bt709_to_bt2020(nits), 0.0);
    }
    return nits_to_pq(dim_display ? within_display(nits) : nits);
}

float3 to_display(float3 rgb) {
#if VEYLO_HDR
    if (u_output_pq == 1) {
        return to_hdr10(rgb);
    }
    if (u_transfer == TRANSFER_PQ || u_transfer == TRANSFER_HLG || u_color_space == CS_DV_IPT) {
        if (u_hdr_mode == HDR_PASSTHROUGH) {
            if (u_color_space == CS_DV_IPT) {
                return nits_to_pq(signal_to_nits(rgb, CS_DV_IPT));
            }
            return rgb;
        }
        float3 nits = signal_to_nits(rgb, u_color_space);
        float3 lin = tone_map(nits, luma_weights(u_color_space));
        return srgb_oetf(map_gamut(to_target_primaries(lin, u_color_space)));
    }
#endif
    if (u_color_space == CS_BT2020) {
        float3 lin = to_target_primaries(pow(max(rgb, TINY), 2.4), CS_BT2020);
        return pow(max(map_gamut(lin), TINY), 1.0 / 2.4);
    }
    if (u_output_gamut == GAMUT_P3) {
        float3 lin = bt709_to_display_p3(pow(max(rgb, TINY), 2.4));
        return pow(clamp(lin, TINY, 1.0), 1.0 / 2.4);
    }
    return rgb;
}

float ign(float2 p) {
    return frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715))));
}

// Triangular-PDF dither of +-1 output LSB (as in the GLES shader); black and
// white stay exact.
float3 dither(float3 c, float2 frag) {
    if (u_dither_lsb <= 0.0) {
        return c;
    }
    float u = 2.0 * ign(frag) - 1.0;
    float d = sign(u) * (1.0 - sqrt(max(1.0 - abs(u), 0.0))) * u_dither_lsb;
    float3 inside = TRUE3(c > DITHER_EDGE) * TRUE3(c < 1.0 - DITHER_EDGE);
    return saturate(c + d * inside);
}

bool picture_neutral() {
    return all(u_bcsg == float4(0.0, 1.0, 1.0, 1.0));
}

float3 picture_adjust(float3 rgb) {
    if (picture_neutral()) {
        return rgb;
    }
    float3 c = (rgb - 0.5) * u_bcsg.y + 0.5 + u_bcsg.x;
    c = lerp((float3)dot(c, LUMA_709), c, u_bcsg.z);
    c = pow(max(c, 0.0), 1.0 / max(u_bcsg.w, 1e-3));
    return saturate(c);
}

float luma_at(float2 p) {
    float4 t = Y_TAP(clamp(p, u_luma_bounds.xy, u_luma_bounds.zw));
    return u_format == FORMAT_RGBA ? dot(t.rgb, LUMA_709) : t.r;
}

// Debanding, then Contrast Adaptive Sharpening, on the source luma.
float luma_delta(float y, float2 p, float2 frag) {
    float2 texel = 2.0 * u_luma_bounds.xy;
    float delta = 0.0;
    if (u_deband > 0.001) {
        float angle = ign(frag) * 6.2831853;
        float2 dir = float2(cos(angle), sin(angle)) * lerp(2.0, 14.0, u_deband);
        float2 perp = float2(-dir.y, dir.x);
        float4 n = float4(
            luma_at(p + dir * texel),
            luma_at(p - dir * texel),
            luma_at(p + perp * texel),
            luma_at(p - perp * texel));
        float4 diff = abs(n - (float4)y);
        float m = max(max(diff.x, diff.y), max(diff.z, diff.w));
        float w = u_deband * (1.0 - smoothstep(0.5 * DEBAND_THRESHOLD, DEBAND_THRESHOLD, m));
        delta += (dot(n, float4(0.25, 0.25, 0.25, 0.25)) - y) * w;
    }
    if (u_sharpness > 0.001) {
        float n = luma_at(p - float2(0.0, texel.y));
        float s = luma_at(p + float2(0.0, texel.y));
        float e = luma_at(p + float2(texel.x, 0.0));
        float w = luma_at(p - float2(texel.x, 0.0));
        float mn = min(y, min(min(n, s), min(e, w)));
        float mx = max(y, max(max(n, s), max(e, w)));
        float amp = sqrt(saturate(min(mn, 1.0 - mx) / max(mx, 1e-4)));
        float weight = -amp / lerp(8.0, 5.0, u_sharpness);
        float sharp = (y + weight * (n + s + e + w)) / (1.0 + 4.0 * weight);
        delta += sharp - y;
    }
    return delta;
}

// Catmull-Rom bicubic of y_tex from 9 bilinear taps, clamped to the
// visible texel centres.
float4 catmull_rom9(float2 uv, float2 size) {
    float2 sample_pos = uv * size;
    float2 tex_pos1 = floor(sample_pos - 0.5) + 0.5;
    float2 f = sample_pos - tex_pos1;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 inv = 1.0 / size;
    float2 lo = u_luma_bounds.xy;
    float2 hi = u_luma_bounds.zw;
    float2 t0 = clamp((tex_pos1 - 1.0) * inv, lo, hi);
    float2 t3 = clamp((tex_pos1 + 2.0) * inv, lo, hi);
    float2 t12 = clamp((tex_pos1 + w2 / w12) * inv, lo, hi);
    float4 sum =
        (Y_TAP(float2(t0.x, t0.y)) * w0.x
            + Y_TAP(float2(t12.x, t0.y)) * w12.x
            + Y_TAP(float2(t3.x, t0.y)) * w3.x) * w0.y
        + (Y_TAP(float2(t0.x, t12.y)) * w0.x
            + Y_TAP(float2(t12.x, t12.y)) * w12.x
            + Y_TAP(float2(t3.x, t12.y)) * w3.x) * w12.y
        + (Y_TAP(float2(t0.x, t3.y)) * w0.x
            + Y_TAP(float2(t12.x, t3.y)) * w12.x
            + Y_TAP(float2(t3.x, t3.y)) * w3.x) * w3.y;
    return saturate(sum);
}

float2 rotate_uv(float2 uv, int rot) {
    if (rot == 1) {
        return float2(uv.y, 1.0 - uv.x);
    }
    if (rot == 2) {
        return float2(1.0 - uv.x, 1.0 - uv.y);
    }
    if (rot == 3) {
        return float2(1.0 - uv.y, uv.x);
    }
    return uv;
}

// `frag`: the pixel of the surface; `at`: where that is in the picture.
float4 picture_at(float2 frag, float2 at) {
    float2 uv = rotate_uv(at, u_rotation);
    // Taken before any branch: a derivative needs its neighbours.
    float2 along_x = ddx(uv);
    float2 along_y = ddy(uv);
    // Crisp letterbox: nothing outside the picture is sampled.
    if (any(uv < 0.0) || any(uv > 1.0)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    // The planes hold exactly the visible picture (no coded padding).
    float2 tex_uv = uv;
    float2 luma_size = u_tex.xy;
#if VEYLO_POST
    bool enhance = u_sharpness > 0.001 || u_deband > 0.001;
#else
    bool enhance = false;
#endif
    float3 rgb;
    float4 base;
#if VEYLO_BICUBIC
    // HLSL's ?: evaluates both sides: a real branch keeps the 9 bicubic
    // taps off bilinear pixels.
    BRANCH
    if (u_hq == 1 && all(luma_size >= 4.0)) {
        base = catmull_rom9(tex_uv, luma_size);
    } else {
        base = Y_TAP(clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw));
    }
#else
    base = Y_TAP(clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw));
#endif
    // Drawn at less than half its size one tap reads a part of the picture
    // only: four of them, a quarter of a pixel around.
    BRANCH
    if (any((abs(along_x) + abs(along_y)) * luma_size > 2.05)) {
        float2 tap_a = 0.25 * (along_x + along_y);
        float2 tap_b = 0.25 * (along_x - along_y);
        base = 0.25 * (Y_TAP(clamp(tex_uv + tap_a, u_luma_bounds.xy, u_luma_bounds.zw))
            + Y_TAP(clamp(tex_uv - tap_a, u_luma_bounds.xy, u_luma_bounds.zw))
            + Y_TAP(clamp(tex_uv + tap_b, u_luma_bounds.xy, u_luma_bounds.zw))
            + Y_TAP(clamp(tex_uv - tap_b, u_luma_bounds.xy, u_luma_bounds.zw)));
    }
    if (u_format == FORMAT_RGBA) {
        rgb = base.rgb;
        if (enhance) {
            rgb = saturate(rgb + luma_delta(dot(rgb, LUMA_709), tex_uv, frag));
        }
#if VEYLO_HDR
        if (u_output_pq == 1) {
            float3 nits = max(bt709_to_bt2020(srgb_eotf(rgb) * u_sdr_white), 0.0);
            return float4(picture_adjust(nits_to_pq(nits)), 1.0);
        }
#endif
        if (u_output_gamut == GAMUT_P3) {
            rgb = srgb_oetf(saturate(bt709_to_display_p3(srgb_eotf(rgb))));
        }
        if (!picture_neutral()) {
            rgb = dither(picture_adjust(rgb), frag);
        }
        return float4(rgb, 1.0);
    }
    float y = base.r;
    if (enhance) {
        y = saturate(y + luma_delta(y, tex_uv, frag));
    }
    // 4:2:0 chroma sits where the stream says: as a rule beside the left luma
    // column, a quarter chroma texel to the right of the centred position.
    float2 chroma_uv = tex_uv + u_siting.xy / max(u_tex.zw, 1.0);
    float2 c = C_TAP(clamp(chroma_uv, u_chroma_bounds.xy, u_chroma_bounds.zw)).rg;
    if (u_format == FORMAT_P010) {
        // R16_UNORM returns v / 65535; P010 keeps the 10-bit code in bits 6..15.
        rgb = p010_to_rgb(float3(y, c) * (65535.0 / 64.0), u_color_space);
    } else {
        rgb = ycbcr8_to_rgb(float3(y, c), u_color_space);
    }
    // NaN scrubbed before the dither.
    return float4(dither(finite01(picture_adjust(to_display(rgb))), frag), 1.0);
}

#ifdef VEYLO_METAL

};
struct VsOut {
    float4 pos [[position]];
    float2 uv;
};
vertex VsOut vs_main(uint id [[vertex_id]], constant Params& params [[buffer(0)]]) {
    VsOut o;
    o.pos = corner(id, u_transform, o.uv);
    return o;
}
fragment float4 ps_main(VsOut input [[stage_in]], constant Params& params [[buffer(0)]],
                        constant float4* dovi [[buffer(1)]], texture2d<float> y_tex [[texture(0)]],
                        texture2d<float> uv_tex [[texture(1)]], sampler samp [[sampler(0)]]) {
    Picture picture{params, dovi, y_tex, uv_tex, samp};
    return picture.picture_at(input.pos.xy, input.uv);
}

#else

struct VsOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};
VsOut vs_main(uint id : SV_VertexID) {
    VsOut o;
    o.pos = corner(id, u_transform, o.uv);
    return o;
}
float4 ps_main(VsOut input) : SV_Target {
    return picture_at(input.pos.xy, input.uv);
}

#endif
