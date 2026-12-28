#!/usr/bin/env python3
"""Lay out what Veylo's small model (crates/gist) learns from, out of the tables tools/atlas/fetch.py keeps.

    tools/atlas/fetch.py ~/.cache/veylo-atlas                 # the tables of the index (hours)
    tools/gist/prepare.py ~/.cache/veylo-atlas --fetch        # and what is only wanted here (two hours)
    tools/gist/prepare.py ~/.cache/veylo-atlas                # lays it out in ~/.cache/veylo-atlas/gist
    tools/gist/said.py ~/.cache/veylo-atlas                   # and what single words mean (its --fetch first)
    cargo run --release -p veylo-gist --example train -- ~/.cache/veylo-atlas/gist
        # learns from nine films of ten and sits the exam about the tenth
    cargo run --release -p veylo-gist --example train -- ~/.cache/veylo-atlas/gist apps/veylo/assets/gist.bin
        # learns from all of them and writes the model the app carries

What it learns from: the plots of the English and the Italian Wikipedia and what they tell of the critics
(CC BY-SA; read, never copied into the model), the themes its articles are filed under, Wikidata's subjects
and genres in both languages (CC0), which title Wikipedia's readers go on to (CC0), the few sentences
Cinemeta tells of a title, as the app gets them, and what the model before this one said of the plots
(`stories.vec`) and of words and short phrases (`said.vec`, see said.py): bge-small-en-v1.5 by BAAI, MIT.
Nothing was written for it by an AI, and nothing may be (their makers forbid it).

`exam.txt` holds the questions of the exam, in both languages, and the themes that answer them."""
import collections
import concurrent.futures
import json
import re
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "atlas"))
import fetch  # noqa: E402

SHORT = "short_en.jsonl"
# One title of so many is kept for the exam.
KEPT = 10


def text(s):
    return re.sub(r"\s+", " ", s or "").strip()


def tables(folder, name):
    """The rows of the films' and of the series' table of a name."""
    for kind in ("film", "tv"):
        if folder.has(f"{kind}_{name}.tsv"):
            for row in folder.rows(f"{kind}_{name}.tsv"):
                if len(row) > 1:
                    yield kind, row[0].strip("<>"), row[1]


def labels(folder, name):
    out = {}
    for _, q, value in tables(folder, name):
        m = re.match(r'"(.*)"(@[\w-]+)?$', value)
        if m:
            out.setdefault(q, text(m[1].replace('\\"', '"')))
    return out


def numbers(folder):
    return {q: v.strip('"') for _, q, v in reversed(list(tables(folder, "id"))) if v.strip('"').startswith("tt")}


def index():
    """The IMDb numbers of the titles in the index inside the app, and how well known each is there."""
    data = (HERE.parents[1] / "apps/veylo/assets/atlas.bin").read_bytes()
    count = int.from_bytes(data[8:12], "little")
    column = lambda at, size: [int.from_bytes(data[at + size * i : at + size * (i + 1)], "little") for i in range(count)]
    # (Its columns: numbers, first and last year, minutes, flags, fame in the world and in Italy.)
    numbers, fame = column(44, 4), 44 + 11 * count
    return dict(zip(numbers, map(max, column(fame, 2), column(fame + 2 * count, 2))))


def italian_plots(folder):
    prop = {"prop": "revisions", "rvprop": "content", "rvslots": "main"}
    for kind in ("film", "tv"):
        names = fetch.articles(folder, kind, "it")
        fetch.wikipedia(folder, "it", f"both_{kind}_it.json", names, prop, fetch.story, 3)


CRITICS = (
    r"(critical |public |general )?(reception|response|reviews?|reaction)s?( and .*)?|critical .*|"
    r"accoglienza( .*)?|critica|ricezione( .*)?|giudizi.*|recensioni"
)
# Parts of those sections, and sentences, that say nothing of the film itself.
MONEY = r"box[ -]office|accolades|awards?.*|nominations?|ratings?|viewership|home media|incass.*|riconosciment.*|premi.*|ascolti|botteghino"
COUNTED = re.compile(r"Rotten Tomatoes|Metacritic|CinemaScore|PostTrak|IMDb|weighted average|Movieplayer|MYmovies|\d ?%", re.I)


def critics(page):
    """What the critics said of it, as its article tells: how a film feels is said here if anywhere."""
    text = page["revisions"][0]["slots"]["main"].get("content", "") if page.get("revisions") else ""
    parts = re.split(r"^==([^=].*?)==\s*$", text, flags=re.M)
    said = []
    for name, body in zip(parts[1::2], parts[2::2]):
        if re.fullmatch(CRITICS, name.strip(), re.I):
            pieces = re.split(r"^===+([^=].*?)===+\s*$", body, flags=re.M)
            said.append(pieces[0])
            said += [piece for title, piece in zip(pieces[1::2], pieces[2::2]) if not re.fullmatch(MONEY, title.strip(), re.I)]
    sentences = re.split(r"(?<=[.!?]) +(?=[A-ZÀ-Ý«“\"])", fetch.plain(" ".join(said)))
    told = " ".join(s for s in sentences if not COUNTED.search(s))
    return [told[:4000]] if len(told) > 120 else []


def reviews(folder):
    """The most read titles only, first the most read: the articles of the others say little of this."""
    prop = {"prop": "revisions", "rvprop": "content", "rvslots": "main"}
    for wiki, kind, most in (("en", "film", 9000), ("it", "film", 6000), ("en", "tv", 2500), ("it", "tv", 1500)):
        views, names = folder.json(f"views_{kind}_{wiki}.json", {}), fetch.articles(folder, kind, wiki)
        names = dict(sorted(names.items(), key=lambda n: -views.get(n[1], 0))[:most])
        fetch.wikipedia(folder, wiki, f"critics_{kind}_{wiki}.json", names, prop, critics, 3)


def few_sentences(folder):
    """What Cinemeta tells of each title, seven a second; goes on where it stopped."""
    told = folder.path / SHORT
    have = {json.loads(line)[0] for line in open(told, encoding="utf-8")} if told.exists() else set()
    ids, kinds, known = numbers(folder), {q: kind for kind, q, _ in tables(folder, "id")}, index()
    plots = {**folder.json("plot_film_en.json", {}), **folder.json("plot_tv_en.json", {})}
    work = [q for q in ids if (plots.get(q) or int(ids[q][2:]) in known) and q not in have]
    turn, lock = [time.time()], threading.Lock()

    def one(q):
        kind = "series" if kinds[q] == "tv" else "movie"
        url = f"https://v3-cinemeta.strem.io/meta/{kind}/{ids[q]}.json"
        for attempt in range(4):
            with lock:
                turn[0] = max(turn[0] + 1 / 7, time.time())
                at = turn[0]
            time.sleep(max(0, at - time.time()))
            try:
                request = urllib.request.Request(url, headers={"User-Agent": fetch.AGENT})
                with urllib.request.urlopen(request, timeout=30) as answer:
                    meta = json.loads(answer.read()).get("meta") or {}
                year = str(meta.get("releaseInfo") or meta.get("year") or "")[:4]
                return [q, ids[q], text(meta.get("name")), year, meta.get("genres") or [], text(meta.get("description"))]
            except urllib.error.HTTPError as e:
                if e.code == 404:
                    return [q, ids[q], "", "", [], ""]
                time.sleep(20 * (attempt + 1))
            except (OSError, ValueError):
                time.sleep(4 * (attempt + 1))
        return None

    print(len(work), "titles to ask for", flush=True)
    with open(told, "a", encoding="utf-8") as out, concurrent.futures.ThreadPoolExecutor(8) as pool:
        for i, got in enumerate(pool.map(one, work), 1):
            if got:
                out.write(json.dumps(got, ensure_ascii=False) + "\n")
            if i % 1000 == 0:
                out.flush()
                print(i, "of", len(work), flush=True)


# Categories that say who made a title, when, where or in which language, not what it is about.
MAKERS = re.compile(
    r"\b(directed|produced|scored|shot|edited|written|based on|screenplays?|studios?|Pictures|Entertainment|"
    r"Productions|debuts|endings|language|original|awards?|winners?|adapted|adaptations?|sequels?|remakes?|"
    r"franchise|Netflix|HBO|BBC|ABC|NBC|CBS|Fox|Disney|compan(?:y|ies)|distributed|preserved|Registry|lost|"
    r"unfinished|black-and-white|colou?r|silent|3D|IMAX|4DX|ScreenX|Dolby|D-Box|using|featuring|by|century|"
    r"\d{3,4}s?|(?<!^)Films|Animation|International|Miramax|Lionsgate|StudioCanal|Metro-Goldwyn-Mayer|United Artists|"
    r"Columbia|Paramount|Universal|Warner|controvers\w+|[Cc]ensored|television films|[Cc]inema|compositions|rated|"
    r"released|Emmy|Oscar|festival|Artists|TriStar|Hallmark|Lifetime|Syfy|Channel|Network|Showtime|"
    r"Amazon|Hulu|Apple|YouTube|CW|MTV|ITV|RAI|Rai|Mediaset|Canale)\b"
)
NATIONS = re.compile(
    r"^(?:\w+[ -])?(American|British|English|French|Italian|German|Spanish|Indian|Japanese|Chinese|Hong Kong|"
    r"Canadian|Australian|Mexican|Swedish|Danish|Norwegian|Finnish|Dutch|Belgian|Polish|Czech|Czechoslovak|"
    r"Hungarian|Russian|Soviet|Turkish|Greek|Irish|Scottish|Welsh|Brazilian|Argentine|Argentinian|Korean|Israeli|"
    r"Iranian|Egyptian|Austrian|Swiss|Portuguese|Romanian|Yugoslav|Ukrainian|Thai|Filipino|Philippine|Taiwanese|"
    r"Nigerian|New Zealand|African|European|Asian|Serbian|Croatian|Icelandic|Pakistani|Bangladeshi|Vietnamese|"
    r"Indonesian|Malaysian|Singaporean|Hindi|Tamil|Telugu|Malayalam|Kannada|Bengali|Marathi|Punjabi)\b"
)
SORTS = "films|movies|television series|television shows|programs|programmes|fiction|animated series"


def filed(folder, plots):
    """(kind of phrase, phrase) -> the titles filed under it, by the categories of their articles."""
    who = collections.defaultdict(set)
    for kind in ("film", "tv"):
        for q, names in folder.json(f"cats_{kind}.json", {}).items():
            if q in plots:
                for name in names:
                    who[name].add(q)
    out = collections.defaultdict(set)
    for name, titles in who.items():
        if MAKERS.search(name):
            continue
        about = re.match(rf"(?:([\w -]+?) )?(?:{SORTS}) (about|set in|on|involving|with) (.+)$", name, re.I)
        sort = re.match(r"([A-Za-z' –-]+?) (?:\(genre\) )?(?:films|movies|television series|animated series)$", name)
        phrases = []
        if about:
            phrases.append(f"{about[2]} {about[3]}")
            if about[1] and not NATIONS.match(about[1]):
                phrases.append(f"{about[1]} films {about[2]} {about[3]}")
        elif sort and len(sort[1].split()) <= 4 and not NATIONS.match(sort[1]):
            phrases.append(sort[1])
        for phrase in phrases:
            out[text(re.sub(r"\(.*?\)", "", phrase))] |= titles
    return out


def subjects(folder, plots):
    """What Wikidata says a title is about, of which genre, and where and when it plays, in both languages."""
    names, who = folder.json("labels.json", {}), collections.defaultdict(set)
    for name in ("subject", "genre", "place", "period"):
        for _, q, value in tables(folder, name):
            if q in plots:
                who[value.strip("<>")].add(q)
    out = collections.defaultdict(set)
    for item, titles in who.items():
        for name in names.get(item) or []:
            if name:
                out[text(re.sub(r"\(.*?\)", "", name))] |= titles
    return out


def stems(s):
    return {w[:5] for w in re.findall(r"[^\W\d_]{4,}", s.lower())}


# Words of the questions that say nothing of their topic.
PLAIN = stems(
    "film films about with from that this they their them what when where which someone people person story "
    "something another cannot great world life young family over into back come comes gone goes after each other "
    "must have dangers modern epic land night della delle degli nella nello qualcuno persone storia mondo vita "
    "giovane famiglia grande"
)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    folder = fetch.Folder(sys.argv[1])
    if "--fetch" in sys.argv:
        italian_plots(folder)
        reviews(folder)
        few_sentences(folder)
        return
    lab = folder.path / "gist"
    lab.mkdir(exist_ok=True)
    english, italian, said = {}, {}, {"en": {}, "it": {}}
    for kind in ("film", "tv"):
        for wiki in said:
            for q, critics in folder.json(f"critics_{kind}_{wiki}.json", {}).items():
                if critics:
                    said[wiki][q] = text(critics[0])
        for q, plot in folder.json(f"plot_{kind}_en.json", {}).items():
            if plot and plot[0]:
                english[q] = text(plot[0])
        for name in (f"both_{kind}_it.json", f"plot_{kind}_it.json"):
            for q, plot in folder.json(name, {}).items():
                if plot and plot[0]:
                    italian.setdefault(q, text(plot[0]))
    names, ids = {"en": labels(folder, "en"), "it": labels(folder, "it")}, numbers(folder)
    # The titles of the index, one item for each of its numbers (the better told one).
    known, listed, kinds = index(), {}, {q: kind for kind, q, _ in tables(folder, "id")}
    for q in sorted(ids, key=lambda q: (q not in english, q not in italian, q)):
        if int(ids[q][2:]) in known:
            listed.setdefault(int(ids[q][2:]), q)
    listed = {q: known[number] for number, q in listed.items()}
    every = english.keys() | italian.keys() | listed.keys()
    short = {}
    for line in open(folder.path / SHORT, encoding="utf-8"):
        q, _, name, year, genres, told = json.loads(line)
        if len(told) >= 30:
            short[q] = [name, year, "|".join(genres), told]
    fame = collections.Counter()
    for kind in ("film", "tv"):
        for q, views in folder.json(f"views_{kind}_en.json", {}).items():
            fame[q] = views if isinstance(views, (int, float)) else sum(views)
    # The exam is about titles the app could meet: with a description, by their number, not by choice.
    exam = {q for q in short if q in english and int(q[1:]) % KEPT == 0}
    with open(lab / "films.tsv", "w", encoding="utf-8") as out:
        # Those of the index first, the best known before the others.
        for q in sorted(every, key=lambda q: (-listed.get(q, -1), -fame[q], q)):
            row = [q, ids.get(q, ""), kinds.get(q, "film"), str(int(q in listed)), str(int(q in exam))]
            row += [names["en"].get(q) or names["it"].get(q, ""), english.get(q, "")]
            row += [names["it"].get(q) or names["en"].get(q, ""), italian.get(q, "")] + short.get(q, [""] * 4)
            row += [said["en"].get(q, ""), said["it"].get(q, "")]
            out.write("\t".join(x.replace("\t", " ") for x in row) + "\n")
    themes = collections.defaultdict(set)
    for some in (filed(folder, every), subjects(folder, every)):
        for phrase, titles in some.items():
            themes[phrase] |= titles
    questions, topics = [], set()
    for line in open(HERE / "exam.txt", encoding="utf-8"):
        keys, en, it = (x.strip() for x in line.split("|"))
        topics |= stems(en) | stems(it) | stems(keys)
        questions.append((en, it, set().union(*(themes[k.strip()] for k in keys.split(";")))))
    topics -= PLAIN
    asked = 0
    with open(lab / "themes.tsv", "w", encoding="utf-8") as out:
        for phrase, titles in sorted(themes.items()):
            if len(titles) >= 4 and phrase:
                topic = int(bool(stems(phrase) & topics))
                out.write(f"{phrase}\t{topic}\t{' '.join(sorted(titles))}\n")
    with open(lab / "exam.tsv", "w", encoding="utf-8") as out:
        for en, it, titles in questions:
            assert titles, f"nothing is filed under what answers: {en}"
            if len(titles & exam) >= 4:
                asked += 1
                out.write(f"{en}\t{it}\t{' '.join(sorted(titles & exam))}\n")
        # And what few films are about, as it is filed.
        for phrase, titles in sorted(themes.items()):
            if phrase.startswith("about ") and 3 <= len(titles & exam) <= 13:
                out.write(f"a film {phrase}\t\t{' '.join(sorted(titles & exam))}\n")
    with open(lab / "clicks.tsv", "w", encoding="utf-8") as out:
        for a, b, _ in folder.rows("clicks_en.tsv"):
            if a != b and a in every and b in every:
                out.write(f"{a}\t{b}\n")
    for name in ("stories.ids", "stories.vec", "said.ids", "said.vec"):
        (lab / name).write_bytes((folder.path / name).read_bytes())
    print(len(every), "titles,", len(listed), "of the index;", len(english), "told in English,", len(italian), "in Italian,", len(short),
          "in a few sentences,", len(said["en"]), "by critics,", len(said["it"]), "by Italian ones;", len(exam),
          "for the exam,", len(themes), "themes,", asked, "of", len(questions), "questions")


if __name__ == "__main__":
    main()
