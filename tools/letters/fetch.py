#!/usr/bin/env python3
"""Gets what the tables of crates/base/src/letters/ and of crates/type/src/signs.rs are made from:

    python3 tools/letters/fetch.py FOLDER            (or, for the last line alone: FOLDER tables)
    cargo run --release -p veylo-base --example letters -- FOLDER
    cargo run --release -p veylo-base --example tongues -- FOLDER/texts FOLDER/UnicodeData.txt
    cargo run --release -p veylo-type --example signs -- FOLDER

Unicode's own tables, WHATWG's indexes, and in 33 languages the beginnings of articles of its Wikipedia, in which
only pairs of letters are counted. Wikipedia lets nobody hurry: this takes an hour. What is there already stays."""
import json, pathlib, re, sys, time, urllib.parse, urllib.request

LANGUAGES = "en fr de es pt it nl da no sv fi is ca eu gl ga id sq cy cs sk hu pl hr bs sl ro tr az lt lv et vi".split()
ENOUGH = 110_000
UNICODE = "https://www.unicode.org/Public/UCD/latest/ucd/"
INDEXES = "https://encoding.spec.whatwg.org/index-"
PAGES = ("windows-1250 windows-1251 windows-1252 windows-1253 windows-1254 windows-1255 windows-1256 windows-1257 "
         "windows-1258 iso-8859-2 iso-8859-4 iso-8859-13 jis0208 euc-kr gb18030 gb18030-ranges big5").split()


def get(url):
    request = urllib.request.Request(url, headers={"User-Agent": "letter-counts/1.0"})
    for patience in (5, 70, 70, 300):
        try:
            return urllib.request.urlopen(request, timeout=60).read()
        except OSError as wrong:
            print(url.split("?")[0], wrong, flush=True)
            time.sleep(patience)
    sys.exit("nobody answers")


def texts(language):
    """The beginnings of articles anybody could have opened."""
    question = {"action": "query", "format": "json", "generator": "random", "grnnamespace": 0, "grnlimit": 20,
                "prop": "extracts", "exintro": 1, "explaintext": 1, "exlimit": "max"}
    many = 0
    while many < ENOUGH:
        answer = json.loads(get(f"https://{language}.wikipedia.org/w/api.php?{urllib.parse.urlencode(question)}"))
        for page in answer.get("query", {}).get("pages", {}).values():
            text = re.sub(r"\s+", " ", page.get("extract", "")).strip()
            if len(text) > 120:
                many += len(text.encode()) + 1
                yield text + "\n"
        time.sleep(2)


def main():
    folder = pathlib.Path(sys.argv[1])
    (folder / "texts").mkdir(parents=True, exist_ok=True)
    files = """UnicodeData BidiBrackets BidiMirroring extracted/DerivedBidiClass Scripts ArabicShaping
        IndicSyllabicCategory IndicPositionalCategory auxiliary/GraphemeBreakProperty emoji/emoji-data
        DerivedCoreProperties CompositionExclusions PropertyValueAliases""".split()
    for name, url in [(path.split("/")[-1] + ".txt", f"{UNICODE}{path}.txt") for path in files] + [
            (f"index-{page}.txt", f"{INDEXES}{page}.txt") for page in PAGES]:
        if not (folder / name).exists():
            (folder / name).write_bytes(get(url))
    if sys.argv[2:] == ["tables"]:
        return
    for language in LANGUAGES:
        path = folder / "texts" / f"{language}.txt"
        if not path.exists():
            path.write_text("".join(texts(language)), encoding="utf-8")
            print(language, flush=True)


main()
