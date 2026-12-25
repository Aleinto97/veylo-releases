#!/usr/bin/env python3
"""Fetch what tools/atlas/build.py makes the index inside the app from, into a folder.

    tools/atlas/fetch.py ~/.cache/veylo-atlas

Everything is public and free to use: Wikidata (CC0) through two query services; Wikipedia's page
views and which article its readers go to next (both CC0); and of its articles the categories, the
genres and leading players in the box on a film's page, and the plots, which stay in the folder
(the model inside the app compares them, see build.py). Every step keeps what it got: run it again
to go on from where it stopped, delete a file to have it fetched anew. The services are asked
slowly and wait when they say so; the whole takes about three hours."""
import collections
import concurrent.futures
import gzip
import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

AGENT = "VeyloCatalogueBuilder/1.0 (+https://github.com/Aleinto97/veylo-releases)"
QLEVER = "https://qlever.dev/api/wikidata"  # whole tables; 600 s of query time an hour
WDQS = "https://query.wikidata.org/sparql"  # a few hundred items at a time
PREFIXES = """PREFIX wd: <http://www.wikidata.org/entity/>
PREFIX wdt: <http://www.wikidata.org/prop/direct/>
PREFIX wikibase: <http://wikiba.se/ontology#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX schema: <http://schema.org/>
"""
# What counts as a film and as a series (feature films of every make; series, miniseries, anime).
FILMS = "Q11424 Q24869 Q202866 Q29168811 Q20650540 Q506240 Q93204 Q226730 Q229390 Q28968511 Q17517379".split()
SERIES = "Q5398426 Q1259759 Q581714 Q117467246 Q63952888 Q1366112 Q15416 Q526877 Q11086742 Q21664088 Q431102 Q113687694".split()
ITALY = "wd:Q38"
# A property of a title, by the name of its table.
PROPERTIES = {
    "class": "P31", "orig": "P1476", "end": "P582", "genre": "P136", "country": "P495",
    "director": "P57", "creator": "P170", "writer": "P58", "cast": "P161", "subject": "P921",
    "series": "P179", "award": "P166", "based": "P144", "minutes": "P2047", "lang": "P364",
}
PEOPLE = 30000
# An Italian title counts for its people as if this many more Wikipedias had it.
AT_HOME = 8
DAYS = 60


def ask(url, params, accept=None, timeout=180):
    """The answer's text, or None after a dozen tries."""
    for attempt in range(12):
        request = urllib.request.Request(url, data=urllib.parse.urlencode(params).encode())
        request.add_header("User-Agent", AGENT)
        request.add_header("Accept-Encoding", "gzip")
        if accept:
            request.add_header("Accept", accept)
        try:
            with urllib.request.urlopen(request, timeout=timeout) as answer:
                body = answer.read()
                if answer.headers.get("Content-Encoding") == "gzip":
                    body = gzip.decompress(body)
                return body.decode()
        except urllib.error.HTTPError as e:
            wait = int(e.headers.get("Retry-After") or 20) if e.code in (429, 503) else 10
        except (OSError, EOFError):
            wait = 3 * (attempt + 1)
        print(f"  waiting {wait} s for {urllib.parse.urlsplit(url).hostname}", flush=True)
        time.sleep(wait + 1)
    return None


class Folder:
    def __init__(self, path):
        self.path = Path(path)
        self.path.mkdir(parents=True, exist_ok=True)

    def has(self, name):
        return (self.path / name).exists()

    def json(self, name, default):
        return json.loads((self.path / name).read_text()) if self.has(name) else default

    def keep(self, name, value):
        text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
        (self.path / name).write_text(text)

    def rows(self, name):
        with open(self.path / name, encoding="utf-8") as lines:
            next(lines, None)
            for line in lines:
                yield line.rstrip("\n").split("\t")

    def many(self, name):
        out = collections.defaultdict(list)
        for row in self.rows(name):
            out[row[0].strip("<>")].append(row[1])
        return out


def titles_query(classes, links, links_at_home):
    """The titles with an IMDb id that enough Wikipedias cover, Italian ones with fewer."""
    kinds = " ".join("wd:" + c for c in classes)
    base = f"VALUES ?c {{ {kinds} }} ?f wdt:P31 ?c; wdt:P345 ?i; wikibase:sitelinks ?n."
    return (
        f"{{ {{ SELECT DISTINCT ?f WHERE {{ {base} FILTER(?n >= {links}) }} }} UNION "
        f"{{ SELECT DISTINCT ?f WHERE {{ {base} ?f wdt:P495 {ITALY} FILTER(?n >= {links_at_home}) }} }} }}"
    )


def tables(folder):
    sets = {"film": titles_query(FILMS, 7, 2), "tv": titles_query(SERIES, 5, 1)}
    label = '?f rdfs:label ?x FILTER(LANG(?x) = "{}")'
    also = '?f skos:altLabel ?x FILTER(LANG(?x) = "{}")'
    article = "?a schema:about ?f; schema:isPartOf <https://{}.wikipedia.org/>; schema:name ?x"
    patterns = {
        "id": "?f wdt:P345 ?x; wikibase:sitelinks ?s",
        "date": "?f wdt:P577|wdt:P580 ?x",
        **{lang: label.format(lang) for lang in ("en", "it", "mul")},
        **{"aka_" + lang: also.format(lang) for lang in ("en", "it")},
        **{lang + "wiki": article.format(lang) for lang in ("en", "it")},
        **{name: f"?f wdt:{p} ?x" for name, p in PROPERTIES.items()},
    }
    for kind, chosen in sets.items():
        for name, pattern in patterns.items():
            file = f"{kind}_{name}.tsv"
            if folder.has(file):
                continue
            columns = "?f ?x ?s" if name == "id" else "?f ?x"
            query = f"{PREFIXES}SELECT DISTINCT {columns} WHERE {{ {chosen} {pattern} }}"
            table = ask(QLEVER, {"query": query}, "text/tab-separated-values")
            if table is None:
                sys.exit(f"{file}: no answer; run again later")
            folder.keep(file, table.replace("http://www.wikidata.org/entity/", ""))
            print(file, table.count("\n") - 1, flush=True)
            time.sleep(4)


def pick(folder):
    """The titles worth having, of all those: the better covered, more of Italy's and the new."""
    for kind, links, at_home, recent in (("film", 12, 4, 8), ("tv", 9, 2, 9)):
        covered = {}
        for item, imdb, count in folder.rows(f"{kind}_id.tsv"):
            if re.fullmatch(r'"tt\d{5,9}"', imdb):
                covered[item.strip("<>")] = int(count)
        italian = {q for q, c in folder.many(f"{kind}_country.tsv").items() if "<Q38>" in c}
        this_year = time.gmtime().tm_year
        new = {
            q
            for q, dates in folder.many(f"{kind}_date.tsv").items()
            if any(d[:4].isdigit() and int(d[:4]) >= this_year - 7 for d in dates)
        }
        chosen = sorted(
            q
            for q, n in covered.items()
            if n >= links or (q in italian and n >= at_home) or (q in new and n >= recent)
        )
        folder.keep(f"pick_{kind}.json", chosen)
        print(kind, len(chosen), "titles", flush=True)


def labels(folder):
    """English and Italian names of the genres, countries, classes, awards and subjects."""
    have = folder.json("labels.json", {})
    count = collections.Counter()
    for kind in ("film", "tv"):
        for name in ("genre", "country", "class", "award", "series", "subject", "based"):
            items = [v.strip("<>") for vs in folder.many(f"{kind}_{name}.tsv").values() for v in vs if v.startswith("<Q")]
            least = 3 if name in ("subject", "based") else 1
            count.update({q: n for q, n in collections.Counter(items).items() if n >= least})
    todo = [q for q, _ in count.most_common() if q not in have]
    for i in range(0, len(todo), 50):
        query = {"action": "wbgetentities", "ids": "|".join(todo[i : i + 50]), "props": "labels", "languages": "en|it|mul", "format": "json"}
        answer = json.loads(ask("https://www.wikidata.org/w/api.php", query) or "{}")
        for q, entity in answer.get("entities", {}).items():
            said = {lang: v["value"] for lang, v in entity.get("labels", {}).items()}
            have[q] = [said.get("en") or said.get("mul", ""), said.get("it", "")]
        time.sleep(0.25)
    folder.keep("labels.json", have)
    print(len(have), "labels", flush=True)


def people(folder):
    """Who directed, created or played in the titles, the ones behind the best covered first."""
    chosen = set(folder.json("pick_film.json", [])) | set(folder.json("pick_tv.json", []))
    weight, links = collections.Counter(), {}
    for kind in ("film", "tv"):
        for item, _, count in folder.rows(f"{kind}_id.tsv"):
            links[item.strip("<>")] = int(count)
        for q, countries in folder.many(f"{kind}_country.tsv").items():
            if "<Q38>" in countries:
                links[q] = links.get(q, 1) + AT_HOME
        for name, share in (("director", 1.0), ("creator", 1.0), ("cast", 0.5)):
            for item, person in folder.rows(f"{kind}_{name}.tsv"):
                q = item.strip("<>")
                if q in chosen and person.startswith("<Q"):
                    weight[person.strip("<>")] += share * links.get(q, 1)
    have = folder.json("who_all.json", {})
    todo = [p for p, _ in weight.most_common(PEOPLE) if p not in have]
    query = PREFIXES + """SELECT ?p ?links (SAMPLE(?e) AS ?en) (SAMPLE(?m) AS ?mul) (SAMPLE(?i) AS ?it)
 (SAMPLE(?im) AS ?image) (SAMPLE(?g) AS ?gender) (MIN(?b) AS ?born) (GROUP_CONCAT(DISTINCT ?j; separator=" ") AS ?jobs)
 (SAMPLE(?ew) AS ?enwiki) (SAMPLE(?iw) AS ?itwiki) WHERE {
 VALUES ?p { %s } ?p wikibase:sitelinks ?links.
 OPTIONAL { ?p rdfs:label ?e FILTER(LANG(?e) = "en") } OPTIONAL { ?p rdfs:label ?m FILTER(LANG(?m) = "mul") }
 OPTIONAL { ?p rdfs:label ?i FILTER(LANG(?i) = "it") } OPTIONAL { ?p wdt:P18 ?im } OPTIONAL { ?p wdt:P21 ?g }
 OPTIONAL { ?p wdt:P569 ?b } OPTIONAL { ?p wdt:P106 ?j }
 OPTIONAL { ?ea schema:about ?p; schema:isPartOf <https://en.wikipedia.org/>; schema:name ?ew }
 OPTIONAL { ?ia schema:about ?p; schema:isPartOf <https://it.wikipedia.org/>; schema:name ?iw }
} GROUP BY ?p ?links"""
    for i in range(0, len(todo), 250):
        ids = " ".join("wd:" + p for p in todo[i : i + 250])
        answer = json.loads(ask(WDQS, {"query": query % ids}, "application/sparql-results+json") or "{}")
        for row in answer.get("results", {}).get("bindings", []):
            text = lambda k: row.get(k, {}).get("value", "")
            last = lambda k: text(k).rsplit("/", 1)[-1]
            have[last("p")] = {
                "links": int(text("links") or 0),
                "en": text("en") or text("mul"),
                "it": text("it"),
                "image": last("image"),
                "gender": last("gender"),
                "born": text("born")[:4],
                "jobs": [j.rsplit("/", 1)[-1] for j in text("jobs").split()],
                "enwiki": text("enwiki"),
                "itwiki": text("itwiki"),
            }
        folder.keep("who_all.json", have)
        print("people", i + 250, "of", len(todo), flush=True)
        time.sleep(1.2)


def other_names(folder):
    """What else the people are called: stage names, the names they were born with, short ones."""
    have = folder.json("who_aka.json", {})
    todo = [p for p in folder.json("who_all.json", {}) if p not in have]
    query = PREFIXES + """SELECT ?p ?x WHERE { VALUES ?p { %s }
 ?p skos:altLabel ?x FILTER(LANG(?x) IN ("en", "it", "mul")) }"""
    for i in range(0, len(todo), 400):
        batch = todo[i : i + 400]
        answer = ask(WDQS, {"query": query % " ".join("wd:" + p for p in batch)}, "application/sparql-results+json")
        if answer is None:
            sys.exit("who_aka.json: no answer; run again later")
        have.update({p: [] for p in batch})
        for row in json.loads(answer)["results"]["bindings"]:
            names = have[row["p"]["value"].rsplit("/", 1)[-1]]
            if row["x"]["value"] not in names:
                names.append(row["x"]["value"])
        folder.keep("who_aka.json", have)
        print("other names", i + len(batch), "of", len(todo), flush=True)
        time.sleep(1.2)


def articles(folder, kind, wiki):
    """Article name -> item."""
    if kind == "who":
        who = folder.json("who_all.json", {})
        return {d[wiki + "wiki"]: q for q, d in who.items() if d[wiki + "wiki"]}
    chosen = set(folder.json(f"pick_{kind}.json", []))
    out = {}
    for item, name in folder.rows(f"{kind}_{wiki}wiki.tsv"):
        q = item.strip("<>")
        m = re.match(r'"(.*)"(@[\w-]+)?$', name)
        if m and q in chosen:
            out[m.group(1).replace('\\"', '"')] = q
    return out


def wikipedia(folder, wiki, file, names, prop, take, lanes):
    """Ask a Wikipedia for a property of its articles, fifty at a time."""
    have = folder.json(file, {})
    todo = [n for n, q in names.items() if q not in have]
    batches = [todo[i : i + 50] for i in range(0, len(todo), 50)]

    def one(batch):
        got, more = {n: [] for n in batch}, {}
        for _ in range(20):
            query = {"action": "query", "format": "json", "formatversion": 2, "titles": "|".join(batch), **prop, **more}
            answer = json.loads(ask(f"https://{wiki}.wikipedia.org/w/api.php", query, timeout=60) or "{}")
            said = {n["to"]: n["from"] for n in answer.get("query", {}).get("normalized", [])}
            for page in answer.get("query", {}).get("pages", []):
                got.setdefault(said.get(page["title"], page["title"]), []).extend(take(page))
            more = answer.get("continue") or {}
            if not more:
                break
        return got

    with concurrent.futures.ThreadPoolExecutor(lanes) as pool:
        for i, got in enumerate(pool.map(one, batches), 1):
            have.update({names[n]: v for n, v in got.items() if n in names})
            if i % 50 == 0 or i == len(batches):
                folder.keep(file, have)
                print(file, i, "of", len(batches), flush=True)


def fame_and_kin(folder):
    """How often the titles and the people are read about, and the categories the titles are in."""
    for kind in ("film", "tv", "who"):
        for wiki in ("it", "en"):
            file = f"views_{kind}_{wiki}.json"
            prop = {"prop": "pageviews", "pvipdays": DAYS}
            count = lambda page: [sum(v or 0 for v in page["pageviews"].values())] if page.get("pageviews") else []
            wikipedia(folder, wiki, file, articles(folder, kind, wiki), prop, count, 6)
            views = folder.json(file, {})
            folder.keep(file, {q: v if isinstance(v, int) else sum(v) for q, v in views.items()})
        if kind != "who":
            prop = {"prop": "categories", "clshow": "!hidden", "cllimit": "max"}
            names = lambda page: [c["title"].split(":", 1)[1] for c in page.get("categories", [])]
            wikipedia(folder, "en", f"cats_{kind}.json", articles(folder, kind, "en"), prop, names, 3)


def box(page):
    """What the box on a film's page says, in its order: its genres ("g:", the Italian ones do) and
    who plays in it ("a:", the article's name when they have one)."""
    text = page["revisions"][0]["slots"]["main"].get("content", "") if page.get("revisions") else ""
    text = re.sub(r"<!--.*?-->|<ref[^>/]*/>|<ref.*?</ref>", "", text, flags=re.S)
    said = r"^[ \t]*\|[ \t]*(genere(?: \d)?|attori|starring)[ \t]*=(.*?)(?=^[ \t]*\|[ \t]*[\w ]+=|^[ \t]*\}\}|\Z)"
    link = re.compile(r"\[\[([^\]|#]+)(?:#[^\]|]*)?(?:\|[^\]]*)?\]\]")
    genres, players = [], []
    for name, value in re.findall(said, text, re.S | re.M):
        if name.startswith("genere"):
            genres.append(re.sub(r"\[\[(?:[^\]|]*\|)?([^\]]*)\]\]", r"\1", value).strip().lower())
            continue
        # One to a line, their part after a colon; or one after the other.
        lines = [line for line in re.split(r"\n\s*\*|^\s*\*", value) if line.strip()]
        if len(lines) > 1 or "*" in value:
            for line in lines:
                m = link.search(line.split(":")[0])
                players.append(m.group(1) if m else re.split(r"[:<{\n]", line)[0])
        else:
            players += [m.group(1) for m in link.finditer(value)] or re.split(r",|<br ?/?>|\n", value)
    clean = lambda names: [n.strip() for n in names if 1 < len(n.strip()) < 60 and not re.search(r"[{}|=\[\]]", n)]
    return ["g:" + g for g in clean(genres)[:4]] + ["a:" + a for a in clean(players)[:15]]


def boxes(folder):
    for kind in ("film", "tv"):
        for wiki in ("it", "en"):
            prop = {"prop": "revisions", "rvprop": "content", "rvslots": "main", "rvsection": 0}
            wikipedia(folder, wiki, f"box_{kind}_{wiki}.json", articles(folder, kind, wiki), prop, box, 3)


def plain(text):
    """Wikitext as somebody reads it."""
    text = re.sub(r"<!--.*?-->|<ref[^>/]*/>|<ref.*?</ref>|<[^>]+>", " ", text, flags=re.S)
    for _ in range(4):  # templates stand in templates
        text = re.sub(r"\{\{[^{}]*\}\}", " ", text)
    text = re.sub(r"\{\|.*?\|\}", " ", text, flags=re.S)
    text = re.sub(r"\[\[(?:File|Image|Immagine):[^\[\]]*(?:\[\[[^\]]*\]\][^\[\]]*)*\]\]", " ", text)
    text = re.sub(r"\[\[(?:[^\]|]*\|)?([^\]]*)\]\]", r"\1", text)
    text = re.sub(r"\[https?:\S+ ?([^\]]*)\]|'{2,}|^[*:;#]+|^=+.*=+\s*$", r"\1", text, flags=re.M)
    return re.sub(r"\s+", " ", text).strip()


PLOT = r"plot( summary| synopsis| and \w+)?|synopsis|premise|story(line)?|summary|overview|series overview|content|trama"


def story(page):
    """What happens in it, as its article tells; without a section for that, how it begins."""
    text = page["revisions"][0]["slots"]["main"].get("content", "") if page.get("revisions") else ""
    parts = re.split(r"^==([^=].*?)==\s*$", text, flags=re.M)
    for name, body in zip(parts[1::2], parts[2::2]):
        if re.fullmatch(PLOT, name.strip(), re.I) and len(plain(body)) > 200:
            return [plain(body)[:6000]]
    begins = plain(parts[0])
    return [begins[:1500]] if len(begins) > 120 else []


def stories(folder):
    for kind in ("film", "tv"):
        prop = {"prop": "revisions", "rvprop": "content", "rvslots": "main"}
        wikipedia(folder, "en", f"plot_{kind}_en.json", articles(folder, kind, "en"), prop, story, 3)
        # In Italian, only what the English one does not tell.
        told = folder.json(f"plot_{kind}_en.json", {})
        rest = {n: q for n, q in articles(folder, kind, "it").items() if not told.get(q)}
        wikipedia(folder, "it", f"plot_{kind}_it.json", rest, prop, story, 3)


CLICKS = "https://dumps.wikimedia.org/other/clickstream"


def paths_taken(folder):
    """How many readers went from one title's article to another's in the last month Wikimedia has
    counted (its clickstream, CC0; nothing under ten): what people look at next."""
    titles = {}
    for wiki in ("it", "en"):
        titles[wiki] = {n.replace(" ", "_"): q for k in ("film", "tv") for n, q in articles(folder, k, wiki).items()}
    year, month = time.gmtime()[:2]
    for wiki, names in titles.items():
        file = f"clicks_{wiki}.tsv"
        if folder.has(file):
            continue
        for back in range(1, 4):
            y, m = (year, month - back) if month > back else (year - 1, month - back + 12)
            url = f"{CLICKS}/{y}-{m:02}/clickstream-{wiki}wiki-{y}-{m:02}.tsv.gz"
            request = urllib.request.Request(url, headers={"User-Agent": AGENT})
            try:
                with urllib.request.urlopen(request, timeout=60) as answer, gzip.open(answer, "rt", encoding="utf-8") as lines:
                    pairs = collections.Counter()
                    for line in lines:
                        came, went, _, count = line.rstrip("\n").split("\t")
                        if came in names and went in names:
                            pairs[names[came], names[went]] += int(count)
            except urllib.error.HTTPError:
                continue
            folder.keep(file, "from\tto\tcount\n" + "".join(f"{a}\t{b}\t{n}\n" for (a, b), n in pairs.items()))
            print(file, f"{y}-{m:02}", len(pairs), "paths", flush=True)
            break


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    folder = Folder(sys.argv[1])
    for step in (tables, pick, labels, people, other_names, fame_and_kin, boxes, stories, paths_taken):
        print(step.__name__.replace("_", " "), flush=True)
        step(folder)


if __name__ == "__main__":
    main()
