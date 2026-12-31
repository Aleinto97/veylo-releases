#!/usr/bin/env python3
"""The context of crates/ui has one lock, and `ctx.input(|i| ...)` and its like hold it while their closure runs:
a closure that asks the context anything itself waits for ever, and the window with it. Finds such
closures in the app (no compiler does)."""

import re
import sys
from pathlib import Path

LOCKING = re.compile(
    r"\.(input|input_mut|input_for|input_mut_for|data|data_mut|memory|memory_mut|options|options_mut"
    r"|viewport|viewport_for|output|output_mut|graphics|graphics_mut|fonts|fonts_mut)\s*\("
)
ASKS = re.compile(r"\bctx\s*(\.|\(\)|[,)])|\begui_ctx\b")


def inside(text, start):
    """What stands between the parenthesis that ends at `start` and the one that closes it."""
    depth, at = 1, start
    while at < len(text) and depth:
        depth += {"(": 1, ")": -1}.get(text[at], 0)
        at += 1
    return text[start : at - 1]


def nested(text):
    """The lines of closures that ask the context while they have it."""
    for m in LOCKING.finditer(text):
        body = inside(text, m.end())
        closure = body.find("|")
        if 0 <= closure < 80 and ASKS.search(body[closure:]):
            yield text.count("\n", 0, m.start()) + 1


def main():
    root = Path(__file__).resolve().parents[2]
    bad = 0
    for path in sorted((root / "apps/veylo/src").rglob("*.rs")):
        for line in nested(path.read_text(encoding="utf-8")):
            name = path.relative_to(root)
            print(f"::error file={name},line={line}::the context is asked inside a closure that has its lock")
            bad += 1
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
