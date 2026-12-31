#!/usr/bin/env python3
"""Cuts the typefaces of the app out of the variable fonts they come from.

Veylo does not set the weight of a variable font, and the whole fonts are ten times as large as what
the app writes with them. What is kept: Latin with all its accents (also of the names and the
subtitles of films), punctuation, and the arrows and signs the interface uses.

    pip install fonttools
    tools/fonts/cut.py INTER.ttf OUTFIT.ttf

with `ofl/inter/Inter[opsz,wght].ttf` and `ofl/outfit/Outfit[wght].ttf` of
https://github.com/google/fonts (Inter 4.001, Outfit 1.100; both under the Open Font License, see
`licenses/`). They are written to `apps/veylo/assets/`.
"""

import sys
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ASSETS = Path(__file__).resolve().parents[2] / "apps/veylo/assets"
SIGNS = (
    [0x02BB, 0x02BC, 0x02C6, 0x02DA, 0x02DC, 0x0300, 0x0301, 0x0303, 0x0304, 0x0308, 0x0309]
    + [0x0323, 0x2002, 0x2009, 0x200B, 0x2013, 0x2014, 0x2018, 0x2019, 0x201A, 0x201C, 0x201D]
    + [0x201E, 0x2022, 0x2026, 0x2032, 0x2033, 0x2039, 0x203A, 0x2044, 0x2074, 0x20AC, 0x2122]
    + [0x2191, 0x2193, 0x2212, 0x2215, 0xFEFF]
)
LETTERS = [*range(0x20, 0x250), *range(0x1E00, 0x1F00), *SIGNS]
CUTS = {
    "Inter-Medium.ttf": (1, {"wght": 500, "opsz": 14}),
    "Inter-SemiBold.ttf": (1, {"wght": 600, "opsz": 14}),
    "Outfit-Bold.ttf": (2, {"wght": 700}),
    "Outfit-ExtraBold.ttf": (2, {"wght": 800}),
}


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    for name, (source, axes) in CUTS.items():
        font = instancer.instantiateVariableFont(TTFont(sys.argv[source]), axes)
        options = subset.Options()
        options.layout_features = ["ccmp", "kern", "locl", "mark", "mkmk", "tnum", "pnum"]
        cut = subset.Subsetter(options)
        cut.populate(unicodes=LETTERS)
        cut.subset(font)
        font.save(ASSETS / name)
        print(name, len(font.getBestCmap()), "letters,", (ASSETS / name).stat().st_size, "bytes")


main()
