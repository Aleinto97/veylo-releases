#!/usr/bin/env python3
"""What the model before this one is asked beside the plots: single words and short phrases. Plots
seldom say how a film feels; a model that has read everything knows that "cosy" is near "warm".

    tools/gist/said.py ~/.cache/veylo-atlas --fetch     # the word nets (12 MB), once
    tools/gist/said.py ~/.cache/veylo-atlas             # after prepare.py: said.json, gist/said.tsv

`said.json` holds the questions, a text by its key; `said.tsv` which of them say what a text of ours
means: an English word the word itself and a film of it, an Italian one those of the English words it
is translated with, a phrase itself. The answers are kept beside the questions, so nobody has to ask
again: `said.ids` has a key a line (what kind of question, and its words), `said.vec` the numbers of
each (32 bits, one after the other), told by bge-small-en-v1.5 (BAAI, MIT). Another model that turns
texts into numbers can answer them as well. What has no answer is left out of the lesson, and phrases
that were asked about once stay the phrases.

The translations are those of the Open Multilingual Wordnet (https://omwn.org): MultiWordNet (CC BY
3.0), ItalWordNet (ODC-BY 1.0) and Princeton WordNet 3.0."""
import collections
import io
import json
import math
import random
import re
import sys
import tarfile
import unicodedata
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

NETS = "https://github.com/omwn/omw-data/releases/download/v1.4/omw-{}-1.4.tar.xz"
ASKED = "Represent this sentence for searching relevant passages: "
# Italian endings, and those of the word a dictionary has.
ENDINGS = """chi co, che ca, ghi go, ghe ga, i o, i e, e a, a o, i io, e ia, ano are, ono ere, ono ire,
iscono ire, isce ire, a are, e ere, e ire, o are, ando are, endo ere, endo ire, ato are, ata are, ati are,
ate are, uto ere, uta ere, uti ere, ute ere, ito ire, ita ire, iti ire, ite ire, ava are, avano are, eva ere,
evano ere, iva ire, ivano ire, ante are, anti are, ente ere, enti ere, ente ire, andosi are, arsi are,
ersi ere, irsi ire, si -, lo e, la e, mente o, mente e, mente -"""
ENDINGS = [tuple(e.split()) for e in ENDINGS.split(",")]
ENDINGS = [(ours, "" if its == "-" else its) for ours, its in ENDINGS]


def fold(s):
    s = s.lower().replace("ß", "ss").replace("æ", "ae").replace("œ", "oe").replace("ø", "o").replace("ł", "l")
    return "".join(c for c in unicodedata.normalize("NFD", s) if not unicodedata.combining(c))


def net(folder, name):
    """A word -> the meanings it has, in order."""
    with tarfile.open(folder / f"omw-{name}.tar.xz") as tar:
        xml = tar.extractfile(f"omw-{name}/omw-{name}.xml").read()
    out = collections.defaultdict(list)
    for _, e in ET.iterparse(io.BytesIO(xml)):
        if e.tag == "LexicalEntry":
            out[e.find("Lemma").get("writtenForm")] += [s.get("synset")[len(f"omw-{name}-"):] for s in e.findall("Sense")]
            e.clear()
    return out


class Words:
    """What words mean, and what an Italian one is in English."""

    def __init__(self, folder, english):
        self.english = english
        self.meant = collections.defaultdict(list)  # a meaning -> (English word, how early among its meanings)
        self.kinds = collections.defaultdict(collections.Counter)
        for word, meanings in net(folder, "en").items():
            seen = collections.Counter()
            for m in meanings:
                kind = m[-1]
                self.meant[m].append((word, seen[kind]))
                seen[kind] += 1
                self.kinds[fold(word)]["a" if kind == "s" else kind] += 1 / (1 + seen[kind])
        self.italian = collections.defaultdict(list)
        for name in ("it", "iwn"):
            for word, meanings in net(folder, name).items():
                known = self.italian[fold(word)]
                known += [m for m in meanings if m not in known]

    def entry(self, word):
        """The word a dictionary has it under: "rapinano" stands under "rapinare"."""
        if word in self.italian:
            return word
        for ours, its in ENDINGS:
            begins = word[: len(word) - len(ours)]
            if word.endswith(ours) and len(begins) >= 3 and begins + its in self.italian:
                return begins + its
        return None

    def in_english(self, word):
        """The English words an Italian one is said with, the likeliest first."""
        entry, score = self.entry(word), collections.Counter()
        for meaning in self.italian.get(entry, []) if entry else []:
            for other, rank in self.meant.get(meaning, []):
                other = fold(other).replace("_", " ")
                met = 1 if " " in other else self.english.get(other, 0)
                score[other] += 1 / (1 + rank) * (math.log(2 + met) / math.log(3002)) ** 2
        return score.most_common(3)

    def film_of(self, word):
        kinds = self.kinds.get(word)
        kind = kinds.most_common(1)[0][0] if kinds else "n"
        return f"a {word} film" if kind == "a" else f"a film about {word}"


def piece(row):
    """A few words in a row of a title's description, as somebody would type them."""
    q, exam, told = row[0], row[4], row[12]
    if exam == "1" or not told:
        return None
    r = random.Random(q)
    parts = [p.split() for p in re.split(r'[.;:!?()"“”]|, | - | – ', told) if len(p.split()) >= 3]
    if not parts:
        return None
    part = r.choice(parts)
    long = min(len(part), r.randint(2, 9))
    at = r.randint(0, len(part) - long)
    return " ".join(part[at : at + long])


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    folder = Path(sys.argv[1]).expanduser()
    if "--fetch" in sys.argv:
        for name in ("en", "it", "iwn"):
            with urllib.request.urlopen(NETS.format(name), timeout=60) as answer:
                (folder / f"omw-{name}.tar.xz").write_bytes(answer.read())
        return
    lab = folder / "gist"
    films = [line.rstrip("\n").split("\t") for line in open(lab / "films.tsv", encoding="utf-8")]
    # Each word belongs to the language it is met more in; there is twice as much English.
    count = [collections.Counter(), collections.Counter()]
    for _, _, _, _, _, title, plot, titolo, trama, name, _, _, short, *_ in films:
        for text, title, italian in ((plot, title, 0), (trama, titolo, 1), (short, name, 0)):
            if text:
                count[italian].update(re.findall(r"[^\W_]+", fold(f"{title}. {text}")))
    met = collections.Counter(count[0]) + count[1]
    common = sorted((w for w in met if met[w] >= 5), key=lambda w: (-met[w], w))[:60_000]
    english = {w: count[0][w] for w in common if count[0][w] >= 5 and count[0][w] / 2.2 >= count[1][w]}
    italian = [w for w in common if w not in english and count[1][w] >= 5]
    words = Words(folder, english)
    asked, said = {}, []

    def ask(word):
        asked[f"w:{word}"] = ASKED + word
        asked[f"f:{word}"] = ASKED + words.film_of(word)
        return [f"w:{word}", f"f:{word}"]

    for w in english:
        if len(w) > 1 and not w.isdigit():
            said.append((w, [(key, 1) for key in ask(w)]))
    told = 0
    for w in italian:
        also = words.in_english(w) if len(w) > 2 and not w.isdigit() else []
        if also:
            told += 1
            top = also[0][1]
            said.append((w, [(key, round(c / top, 2)) for e, c in also if c >= top * 0.35 for key in ask(e)]))
    answered = folder / "said.ids"
    pieces = [k[2:] for k in answered.read_text(encoding="utf-8").splitlines() if k[0] == "s"] if answered.exists() else []
    pieces = pieces or [p for p in map(piece, films) if p]
    ours, themes = set(italian), []
    for line in open(lab / "themes.tsv", encoding="utf-8"):
        phrase = line.split("\t")[0]
        in_it = re.findall(r"\w+", fold(phrase))
        if in_it and not ours & set(in_it):
            themes.append(phrase)
    for kind, phrases in (("s", pieces), ("t", themes)):
        for phrase in phrases:
            asked[f"{kind}:{phrase}"] = ASKED + phrase
            said.append((phrase, [(f"{kind}:{phrase}", 1)]))
    (folder / "said.json").write_text(json.dumps(asked, ensure_ascii=False), encoding="utf-8")
    with open(lab / "said.tsv", "w", encoding="utf-8") as out:
        for text, keys in said:
            out.write(f"{text}\t{' '.join(f'{k.replace(chr(32), chr(95))}|{much}' for k, much in keys)}\n")
    print(len(english), "English words,", told, "of", len(italian), "Italian ones told by them,", len(pieces),
          "pieces of descriptions,", len(themes), "themes:", len(asked), "questions")


if __name__ == "__main__":
    main()
