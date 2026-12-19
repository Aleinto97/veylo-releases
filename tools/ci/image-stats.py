#!/usr/bin/env python3
"""Numbers about a screenshot, with nothing but the standard library (any CI runner).

  image-stats.py <shot.png>                      {"width", "height", "mean", "colours", "dark"}
  image-stats.py <shot.png> --compare <b.png>    also "changed": fraction of pixels that differ
  ... --compare <b.png> --min-changed 0.01       exit 1 unless at least that fraction differs
  image-stats.py <shot.png> --require-picture    exit 1 if the screen is black or one flat colour
  image-stats.py <shot.png> --require-ui         exit 1 unless an interface is drawn: light detail
                                                 (text, buttons) away from the top and bottom
                                                 edges, where a phone's own status bars are. For
                                                 a dark page with no artwork (no network).
  image-stats.py <shot.png> --require-video      exit 1 unless a quarter of it is strongly coloured
                                                 (the bundled test clip is colour bars)
  ... --require-video --min-saturated 0.1        a smaller share (a whole-desktop capture, where
                                                 the window covers only part of the screen)

mean: average brightness 0..1; colours: distinct colours (each channel quantised to 32 levels);
dark: fraction of pixels darker than 4 %; saturated: fraction of strongly coloured pixels; lit:
fraction of the middle of the screen (6 % to 94 % of its height) brighter than 50 %; changed: fraction of pixels whose brightness differs by
more than 6 % (both images the same size). Big screenshots are read every Nth pixel (exact enough).
"""
import json
import struct
import sys
import zlib


def read_png(path):
    data = open(path, "rb").read()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise SystemExit(f"{path}: not a PNG")
    pos, idat, palette = 8, [], None
    width = height = depth = ctype = interlace = None
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", body)
        elif kind == b"PLTE":
            palette = [tuple(body[i:i + 3]) for i in range(0, len(body), 3)]
        elif kind == b"IDAT":
            idat.append(body)
        elif kind == b"IEND":
            break
    if interlace:
        raise SystemExit(f"{path}: interlaced PNGs are not supported")
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[ctype]
    if depth < 8 and ctype not in (0, 3):
        raise SystemExit(f"{path}: {depth}-bit colour PNGs are not supported")
    bpp = max(1, channels * depth // 8)
    stride = (width * channels * depth + 7) // 8
    raw = zlib.decompress(b"".join(idat))
    rows, prev = [], bytearray(stride)
    for y in range(height):
        f = raw[y * (stride + 1)]
        cur = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        if f == 1:
            for i in range(bpp, stride):
                cur[i] = (cur[i] + cur[i - bpp]) & 255
        elif f == 2:
            cur = bytearray((a + b) & 255 for a, b in zip(cur, prev))
        elif f == 3:
            for i in range(stride):
                left = cur[i - bpp] if i >= bpp else 0
                cur[i] = (cur[i] + ((left + prev[i]) >> 1)) & 255
        elif f == 4:
            for i in range(stride):
                a = cur[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                cur[i] = (cur[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(cur)
        prev = cur

    def pixel(x, y):
        row = rows[y]
        if depth < 8 or ctype == 3:
            per = 8 // depth
            byte = row[x // per] if depth < 8 else row[x]
            idx = (byte >> (8 - depth * (x % per + 1))) & ((1 << depth) - 1) if depth < 8 else byte
            if ctype == 3:
                return palette[idx]
            return (idx * 255 // ((1 << depth) - 1),) * 3
        step = depth // 8
        o = x * channels * step
        vals = [row[o + k * step] for k in range(channels)]
        if channels in (1, 2):
            return (vals[0],) * 3
        return tuple(vals[:3])

    return width, height, pixel


def samples(width, height):
    step = max(1, int((width * height / 250_000) ** 0.5))
    for y in range(0, height, step):
        for x in range(0, width, step):
            yield x, y


def luma(p):
    return (0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]) / 255


def main():
    args = sys.argv[1:]
    if not args:
        raise SystemExit(__doc__)
    w, h, px = read_png(args[0])
    total = dark = saturated = lit = middle = 0
    middle_colours = set()
    bright = 0.0
    colours = set()
    for x, y in samples(w, h):
        p = px(x, y)
        lum = luma(p)
        bright += lum
        dark += lum < 0.04
        saturated += max(p) - min(p) > 100
        colours.add((p[0] >> 3, p[1] >> 3, p[2] >> 3))
        total += 1
        if 0.06 * h <= y < 0.94 * h:
            middle += 1
            lit += lum > 0.5
            middle_colours.add((p[0] >> 3, p[1] >> 3, p[2] >> 3))
    out = {"width": w, "height": h, "mean": round(bright / total, 4), "colours": len(colours),
           "dark": round(dark / total, 4), "saturated": round(saturated / total, 4),
           "lit": round(lit / max(middle, 1), 4)}
    if "--compare" in args:
        other = args[args.index("--compare") + 1]
        w2, h2, px2 = read_png(other)
        if (w2, h2) != (w, h):
            out["changed"] = 1.0
        else:
            diff = sum(abs(luma(px(x, y)) - luma(px2(x, y))) > 0.06 for x, y in samples(w, h))
            out["changed"] = round(diff / total, 4)
    print(json.dumps(out))
    if "--require-picture" in args and (out["mean"] < 0.02 or out["colours"] < 8):
        print(f"{args[0]}: the screen is black or one flat colour (nothing was drawn)", file=sys.stderr)
        return 1
    if "--require-ui" in args and (out["lit"] < 0.001 or len(middle_colours) < 8):
        print(f"{args[0]}: no interface on screen (no light detail between the system bars)", file=sys.stderr)
        return 1
    least = float(args[args.index("--min-saturated") + 1]) if "--min-saturated" in args else 0.25
    if "--require-video" in args and out["saturated"] < least:
        print(f"{args[0]}: no video picture (the test clip's colour bars are not on screen)", file=sys.stderr)
        return 1
    if "--min-changed" in args and out.get("changed", 0.0) < float(args[args.index("--min-changed") + 1]):
        print(f"{args[0]}: too little changed against the other screenshot", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
