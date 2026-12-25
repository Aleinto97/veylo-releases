#!/usr/bin/env python3
"""Generate src/icons_data.rs from tools/lucide_icons.txt (Lucide, ISC).

The source keeps one line per icon: its Lucide name and its SVG elements.
Run from anywhere: python3 apps/veylo/tools/gen_icons.py
"""
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[3]
SRC = ROOT / "apps" / "veylo" / "tools" / "lucide_icons.txt"
OUT = ROOT / "apps" / "veylo" / "src" / "icons_data.rs"

line_re = re.compile(
    r"^#\[component\]\s*pub fn (\w+)\(\)\s*->\s*Element\s*\{\s*rsx!\s*\{\s*Glyph\s*\{(.*)\}\s*\}\s*\}\s*$"
)
elem_re = re.compile(r"\b(path|circle|rect)\s*\{([^}]*)\}")
attr_re = re.compile(r'(\w+)\s*:\s*"([^"]*)"')


def shout(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).upper()


def f(v):
    return repr(float(v))


out = [
    "// GENERATED CODE - DO NOT MODIFY BY HAND.",
    "// Generated from apps/veylo/tools/lucide_icons.txt by apps/veylo/tools/gen_icons.py.",
    "",
]
count = 0
for line in SRC.read_text(encoding="utf-8").splitlines():
    m = line_re.match(line.strip())
    if not m:
        continue
    name, body = m.group(1), m.group(2)
    fillable = bool(re.search(r"\bfillable\s*:\s*true\b", body))
    prims = []
    for em in elem_re.finditer(body):
        kind, attrs = em.group(1), dict(attr_re.findall(em.group(2)))
        if kind == "path":
            prims.append(f'Prim::Path("{attrs["d"]}")')
        elif kind == "circle":
            prims.append(f'Prim::Circle({f(attrs["cx"])}, {f(attrs["cy"])}, {f(attrs["r"])})')
        else:
            prims.append(
                "Prim::Rect({}, {}, {}, {}, {})".format(
                    f(attrs.get("x", "0")),
                    f(attrs.get("y", "0")),
                    f(attrs["width"]),
                    f(attrs["height"]),
                    f(attrs.get("rx", "0")),
                )
            )
    assert prims, name
    out.append(
        "pub const {}: Icon = Icon {{ prims: &[{}], fillable: {} }};".format(
            shout(name), ", ".join(prims), "true" if fillable else "false"
        )
    )
    count += 1
assert count >= 50, count
with open(OUT, "w", encoding="utf-8") as fh:
    fh.write("\n".join(out) + "\n")
print(f"{count} icons -> {OUT}")
