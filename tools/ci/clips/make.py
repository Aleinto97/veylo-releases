#!/usr/bin/env python3
"""Makes the colour-bar clips of this folder (FFmpeg with libx264 and libx265 on the PATH).

The six bars of crates/picture-check (red, green, blue, yellow, magenta, cyan, 384x216), computed
here sample by sample so each clip's colour description is exact:

  bars-h264.mp4         H.264 High, 8-bit, BT.709 limited range
  bars-hevc10.mp4       HEVC Main 10, 10-bit, BT.709 limited range
  bars-hevc10-hdr10.mp4 HEVC Main 10, BT.2020 PQ (HDR10) with mastering display and content
                        light level; the bars are the BT.709 colours at 203 nits (HDR reference
                        white), so a correct HDR or tone-mapped picture shows the same six
                        colours as the SDR clips
  bars-sound.mp4        the app's own clip (apps/veylo/assets/colour-bars.mp4, three minutes) with a
                        track of silence beside it, for what a system does with a film that is heard

15 seconds at 24 pictures a second; a still picture, so each file is a few kilobytes. CI plays
them through the packaged app (tools/ci/picture-test.sh with VEYLO_PICTURE_CLIP).

  python3 tools/ci/clips/make.py [out folder]
"""
import os
import struct
import subprocess
import sys

W, H, FPS, SECONDS = 384, 216, 24, 15
BARS = [(1, 0, 0), (0, 1, 0), (0, 0, 1), (1, 1, 0), (1, 0, 1), (0, 1, 1)]
BT709, BT2020 = (0.2126, 0.0722), (0.2627, 0.0593)
TO_BT2020 = (
    (0.6274, 0.3293, 0.0433),
    (0.0691, 0.9195, 0.0114),
    (0.0164, 0.0880, 0.8956),
)


def pq(nits):
    m1, m2 = 2610 / 16384, 2523 / 4096 * 128
    c1, c2, c3 = 3424 / 4096, 2413 / 4096 * 32, 2392 / 4096 * 32
    y = (max(nits, 0.0) / 10000.0) ** m1
    return ((c1 + c2 * y) / (1 + c3 * y)) ** m2


def ycbcr(rgb, coefficients, bits):
    kr, kb = coefficients
    r, g, b = rgb
    y = kr * r + (1 - kr - kb) * g + kb * b
    cb, cr = (b - y) / (2 * (1 - kb)), (r - y) / (2 * (1 - kr))
    scale = 1 << (bits - 8)
    return (
        round((16 + 219 * y) * scale),
        round((128 + 224 * cb) * scale),
        round((128 + 224 * cr) * scale),
    )


def hdr10(rgb):
    return tuple(pq(203.0 * sum(m * c for m, c in zip(row, rgb))) for row in TO_BT2020)


def y4m(bits, samples):
    """One clip as Y4M: `samples` maps a bar's RGB to its Y'CbCr code values."""
    pack = (lambda v: bytes([v])) if bits == 8 else (lambda v: struct.pack("<H", v))
    codes = [samples(bar) for bar in BARS]
    bar_w = W // len(BARS)
    luma = b"".join(pack(c[0]) * bar_w for c in codes) * H
    chroma = [b"".join(pack(c[k]) * (bar_w // 2) for c in codes) * (H // 2) for k in (1, 2)]
    kind = "C420mpeg2" if bits == 8 else "C420p10 XYSCSS=420P10"
    header = f"YUV4MPEG2 W{W} H{H} F{FPS}:1 Ip A1:1 {kind}\n".encode()
    return header + (b"FRAME\n" + luma + chroma[0] + chroma[1]) * (FPS * SECONDS)


def encode(out, clip, args):
    if "yuv420p10le" in args:
        formats = subprocess.run(["ffmpeg", "-hide_banner", "-h", "encoder=libx265"],
                                 capture_output=True, text=True).stdout
        if "yuv420p10le" not in formats:
            sys.exit("this FFmpeg's libx265 has no 10-bit build: " + out + " was not made")
    command = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "yuv4mpegpipe", "-i", "-"]
    command += args + ["-an", "-map_metadata", "-1", "-fflags", "+bitexact", "-movflags", "+faststart", out]
    subprocess.run(command, input=clip, check=True)
    print(f"{out}: {os.path.getsize(out)} bytes")


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))
    # The pictures carry their colour description into the encoder and the container.
    tags = lambda primaries, transfer, matrix: [
        "-vf", f"setparams=color_primaries={primaries}:color_trc={transfer}:colorspace={matrix}:range=tv"]
    encode(
        os.path.join(out, "bars-h264.mp4"),
        y4m(8, lambda bar: ycbcr(bar, BT709, 8)),
        ["-c:v", "libx264", "-profile:v", "high", "-pix_fmt", "yuv420p", "-crf", "12", "-g", "48"]
        + tags("bt709", "bt709", "bt709"),
    )
    x265 = "log-level=error:keyint=48:range=limited:"
    encode(
        os.path.join(out, "bars-hevc10.mp4"),
        y4m(10, lambda bar: ycbcr(bar, BT709, 10)),
        ["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-tag:v", "hvc1", "-crf", "12"]
        + ["-x265-params", x265 + "colorprim=bt709:transfer=bt709:colormatrix=bt709"]
        + tags("bt709", "bt709", "bt709"),
    )
    encode(
        os.path.join(out, "bars-hevc10-hdr10.mp4"),
        y4m(10, lambda bar: ycbcr(hdr10(bar), BT2020, 10)),
        ["-c:v", "libx265", "-pix_fmt", "yuv420p10le", "-tag:v", "hvc1", "-crf", "12"]
        + ["-x265-params", x265 + "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:hdr10=1:repeat-headers=1:"
           "master-display=G(8500,39850)B(6550,2300)R(35400,14600)WP(15635,16450)L(10000000,50):max-cll=1000,400"]
        + tags("bt2020", "smpte2084", "bt2020nc"),
    )
    with_sound(os.path.join(out, "bars-sound.mp4"))


def with_sound(out):
    bars = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../apps/veylo/assets/colour-bars.mp4")
    subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", bars,
         "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-map", "0:v", "-map", "1:a", "-shortest",
         "-c:v", "copy", "-c:a", "aac", "-b:a", "8k", "-map_metadata", "-1", "-fflags", "+bitexact",
         "-movflags", "+faststart", out], check=True)
    print(f"{out}: {os.path.getsize(out)} bytes")


if __name__ == "__main__":
    main()
