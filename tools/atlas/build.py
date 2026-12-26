#!/usr/bin/env python3
"""Make apps/veylo/assets/atlas.bin, the index inside the app (apps/veylo/src/atlas.rs), from the
tables tools/atlas/fetch.py keeps in a folder. Wikidata (CC0) says who made what, when, where and
of which genre; the page views of Wikipedia (CC0) say how well known it is, in the world and in
Italy, and its clickstream (CC0) which title its readers go on to; the categories its English articles stand in say what a film is like, the boxes on its pages
which genres it is first and who plays the leads. How near two stories are is told by the model
inside the app (bge-small, which Picks uses), run once here over the plots of the articles.

    tools/atlas/fetch.py ~/.cache/veylo-atlas        # hours: the services are asked politely
    tools/atlas/build.py ~/.cache/veylo-atlas --stories      # writes stories.json for the model
    VEYLO_STORIES=~/.cache/veylo-atlas VEYLO_PICKS_AI_TEST_ASSETS=<model.onnx, tokenizer.json, runtime> \\
        cargo test --release -p veylo --lib stories_side -- --ignored --nocapture   # a quarter of an hour
    tools/atlas/build.py ~/.cache/veylo-atlas        # a few minutes

Prints what went in; `--show "The Godfather"` prints what a title is like without writing. `--names`
gives the titles of the index as it is their other names anew (`also_called`), a matter of seconds."""
import collections
import json
import math
import re
import struct
import sys
import unicodedata
from pathlib import Path

APP = Path(__file__).resolve().parents[2] / "apps/veylo"
OUT = APP / "assets/atlas.bin"
VERSION = 2
TITLES, SERIES_TITLES, PEOPLE = 24000, 6600, 17000
CAST, LIKE = 12, 14
# From how well known on a title is looked for by its other names.
KNOWN = 0.3
NONE = 0xFFFFFFFF
SERIES, HIDDEN = 1, 2
ACTS, DIRECTS, WOMAN = 1, 2, 4

# Plain genres first (atlas/browse.rs PLAIN_GENRES counts them), then the themes. Each is a
# pattern over the English names of a title's Wikidata genres.
GENRES = [
    ("Action", r"\baction\b|martial arts|kung fu|wuxia|ninja|girls with guns|swashbuckler"),
    ("Adventure", r"adventure|pirate|treasure hunt|swashbuckler|sword and sorcery|survival film"),
    ("Animation", r"\banimated\b|\banime\b"),
    ("Biography", r"biograph|biopic"),
    ("Comedy", r"comed|parody|satir|slapstick|farce|commedia|mockumentary|sitcom"),
    ("Crime", r"crime|gangster|mafia|heist|police|detective|hood film|poliziott|noir|prison"),
    ("Documentary", r"(?<!pseudo-)documentar|docufiction"),
    ("Drama", r"drama|tragedy|melodrama"),
    ("Family", r"family film|family television|children's|fairy tale"),
    ("Fantasy", r"fantas|fairy tale|sword and sorcery|magic realist"),
    ("History", r"histor|period drama|medieval|sword-and-sandal|\bepic film|jidaigeki"),
    ("Horror", r"horror|slasher|splatter|zombie|cannibal|found footage"),
    ("Musical", r"musical|opera film|dance film|concert film|rockumentary"),
    ("Mystery", r"mystery|giallo|detective|whodunit"),
    ("Romance", r"romance|romantic"),
    ("Sci-Fi", r"science fiction|cyberpunk|space opera|dystop|time-travel|alien invasion|kaiju|mecha|steampunk|apocalyptic"),
    ("Sport", r"\bsport|boxing|football film|basketball|baseball|athletics|racing film|martial arts tournament"),
    ("Thriller", r"thriller|suspense"),
    ("War", r"\bwar film|\bwar drama|partisan film|anti-war|euro war|war television"),
    ("Western", r"western"),
    ("Romantic comedy", r"romantic comedy|screwball"),
    ("Gangsters and mafia", r"gangster|mafia|hood film|poliziott|yakuza|triad"),
    ("Superheroes", r"superhero"),
    ("Spies", r"\bspy\b|espionage"),
    ("Heists", r"heist|caper"),
    ("Spaghetti western", r"spaghetti western"),
    ("Christmas", r"christmas"),
    ("Giallo", r"giallo"),
    ("Noir", r"film noir|neo-noir|noir fiction"),
    ("Psychological thriller", r"psychological (thriller|horror)"),
    ("Black comedy", r"black comedy"),
    ("Horror comedy", r"(comedy horror|zombie comedy|horror comedy)"),
    ("Zombies", r"zombie"),
    ("Vampires", r"vampire"),
    ("Ghosts", r"ghost film|supernatural horror|haunted"),
    ("Time travel", r"time-travel|time travel|time loop"),
    ("End of the world", r"apocalyptic|dystop"),
    ("Disasters", r"disaster"),
    ("Martial arts", r"martial arts|kung fu|wuxia|ninja|samurai|bruceploitation"),
    ("Coming of age", r"coming-of-age|teen film|high school film"),
    ("Best Picture Oscar", None),
]
PLAIN = 20
# Said by a title's subjects and categories rather than by its genre.
BY_WORDS = {
    "Gangsters and mafia": r"american mafia|sicilian mafia|\bmafia|camorra|yakuza|organized crime|gangsters|ndrangheta",
    "Superheroes": r"superhero|marvel cinematic|dc extended",
    "Spies": r"\bspies\b|\bspy\b|espionage|james bond|cia officers",
    "Heists": r"heist|bank robber",
    "Christmas": r"christmas",
    "Zombies": r"zombie",
    "Vampires": r"vampire|dracula",
    "Ghosts": r"ghosts|haunted",
    "Time travel": r"time travel|time loop",
    "End of the world": r"post-apocalyptic|apocalyptic|dystopian",
    "Disasters": r"disaster films",
    "Martial arts": r"martial arts|kung fu",
    "Coming of age": r"coming-of-age|teen (comedy|drama)",
    "Romantic comedy": r"romantic comedy",
    "Black comedy": r"black comedy",
    "Horror comedy": r"comedy horror|horror comedy",
    "Psychological thriller": r"psychological thriller",
    "Noir": r"film noir|neo-noir",
}
# How the plain genres are called in the categories of an article. Editors choose those with more
# care than Wikidata's genres, which make an adventure of Shutter Island and a horror of Coco: where
# an article has any, they decide, but for the genres the categories do not always tell.
IN_CATEGORIES = {
    "Action": r"\baction\b|martial arts|kung fu|swashbuckler",
    "Adventure": r"adventure|swashbuckler|pirate",
    "Animation": r"\banimated (\w+ )*(films|television|series)|\banime\b",
    "Biography": r"biographical",
    "Comedy": r"comedy(?![- ]drama)|comedies|commedia|parod|slapstick|sitcom",
    "Crime": r"\bcrime (comedy|drama|film|television|thriller|action)|gangster|mafia (films|television|comedy)|heist films|police|detective (films|television)|film noir|neo-noir|prison (films|drama)|poliziott|true crime",
    "Documentary": r"documentary (films|television)",
    "Drama": r"drama|tragedy",
    "Family": r"children's|children and family|family films",
    "Fantasy": r"\bfantasy|fairy tale|sword and sorcery",
    "History": r"historical|costume drama|sword-and-sandal",
    "Horror": r"horror|slasher|splatter|zombie|cannibal",
    "Musical": r"\bmusical|dance films|(?<!space )opera films",
    "Mystery": r"mystery|detective (films|television)|giallo",
    "Romance": r"romantic|(?<!planetary )romance (films|television|drama)",
    "Sci-Fi": r"science fiction|cyberpunk|dystopian|kaiju|space opera",
    "Sport": r"sports|boxing|racing films",
    "Thriller": r"thriller|giallo",
    "War": r"\bwar( i| ii)? (films|drama|television|epic|adventure|comedy|romance)|anti-war",
    "Western": r"western \(genre\)|spaghetti western|neo-western|westerns\b|western (comedy|drama|horror)",
}
# Categories do not always say these.
ALSO_WIKIDATA = {"Animation", "Documentary", "Family"}
# The genres in the box on an Italian article's page, the one that says most first.
IN_BOXES = {
    "drammatico": "Drama", "dramma": "Drama", "commedia": "Comedy", "comico": "Comedy",
    "satirico": "Comedy", "satira": "Comedy", "parodistico": "Comedy", "parodia": "Comedy", "thriller": "Thriller",
    "azione": "Action", "avventura": "Adventure", "fantascienza": "Sci-Fi", "horror": "Horror", "orrore": "Horror",
    "sentimentale": "Romance", "romantico": "Romance", "fantastico": "Fantasy", "fantasy": "Fantasy", "fiabesco": "Fantasy",
    "animazione": "Animation", "storico": "History", "in costume": "History", "epico": "History", "biblico": "History",
    "biografico": "Biography", "musicale": "Musical", "musical": "Musical", "poliziesco": "Crime", "gangster": "Crime",
    "crimine": "Crime", "noir": "Crime", "western": "Western", "guerra": "War", "bellico": "War", "giallo": "Mystery",
    "documentario": "Documentary", "spionaggio": "Thriller", "sportivo": "Sport", "sport": "Sport", "famiglia": "Family",
    "per ragazzi": "Family", "commedia drammatica": "Comedy", "commedia romantica": "Comedy", "dramma adolescenziale": "Drama",
}
# The genres a theme is at home in: a film of none of them has it by the way. Eyes Wide Shut is no
# Christmas film for that, nor is Corpse Bride one about zombies.
AT_HOME_IN = {
    "Christmas": {"Family", "Comedy", "Animation", "Romance", "Musical", "Fantasy"},
    "Zombies": {"Horror"}, "Ghosts": {"Horror", "Fantasy", "Mystery"}, "Vampires": {"Horror", "Fantasy", "Romance"},
    "Psychological thriller": {"Thriller", "Horror", "Mystery"}, "Noir": {"Crime", "Thriller", "Mystery"},
    "Gangsters and mafia": {"Crime"}, "Heists": {"Crime", "Comedy", "Thriller"}, "Superheroes": {"Action", "Sci-Fi", "Animation"},
    "Spies": {"Action", "Thriller"}, "Time travel": {"Sci-Fi", "Fantasy", "Comedy"}, "Martial arts": {"Action"},
    "End of the world": {"Sci-Fi", "Horror", "Action"}, "Disasters": {"Action", "Thriller", "Drama", "Adventure"},
}
# A Christmas film, not one that only happens at Christmas.
SET_AT_CHRISTMAS = r"set (around|at|during|on) christmas"
# What a category calls a film from a country.
FROM = {
    "Italy": "italian", "United States": "american", "United Kingdom": "british|english|scottish", "France": "french",
    "Germany": "german", "Spain": "spanish", "Japan": "japanese", "South Korea": "south korean", "India": "indian",
    "China": "chinese", "Hong Kong": "hong kong", "Canada": "canadian", "Australia": "australian", "Sweden": "swedish",
    "Denmark": "danish", "Belgium": "belgian", "Austria": "austrian", "Switzerland": "swiss", "Poland": "polish",
    "Mexico": "mexican", "Brazil": "brazilian", "Argentina": "argentine", "Ireland": "irish", "Netherlands": "dutch",
    "Russia": "russian", "Soviet Union": "soviet", "Czechoslovakia": "czechoslovak", "Turkey": "turkish",
}
BEST_PICTURE = "Q102427"
# Not for a shelf, and never like anything else: found by its whole name only. What says so in a
# title's genres and categories, unless it is better known than the number beside it (many a famous
# film is called erotic too); who made it; or its number (Cousins in Love, Bilitis, Laura, Pretty
# Baby, Beau-pere, Nene, In the Realm of the Senses, Salo).
ADULT = [
    (r"commedia sexy|softcore|pink films?\b|hentai|unsimulated|pornographic", 9.0),
    (r"erotic(?! comedy film stubs)|sexploitation|nunsploitation|nazi exploitation|women in prison|\becchi\b|\bbdsm\b", 0.6),
    (r"erotic comedy film stubs", 0.5),
    (r"nazi (antisemitic )?propaganda films", 9.0),
]
ADULT_MAKERS = {
    "Tinto Brass", "Joe D'Amato", "Just Jaeckin", "Walerian Borowczyk", "David Hamilton", "Rocco Siffredi",
    "Gerard Damiano", "Russ Meyer", "Jesús Franco", "Radley Metzger", "Jean Rollin", "Andrew Blake",
}
BY_NAME_ONLY = {81614, 75753, 79449, 78111, 82054, 76445, 74102, 73650}
# Nor is the Klan's praise (The Birth of a Nation), or what a category calls Nazi propaganda.
BY_NAME_ONLY.add(4972)
# Not in the index at all.
OUT_ALTOGETHER = r"porn|hardcore"
NEVER = {
    int(n)
    for n in re.search(r"const NEVER: [^=]*= \[([\d, ]+)\]", (APP / "src/atlas.rs").read_text()).group(1).split(",")
}
FORMATS = r"talk show|reality|game show|quiz|news (program|broadcast)|newscast|variety show|sports (broadcast|television)|award|beauty pageant|song contest|music festival|telethon|late-night"
# The same as the box on its Italian article says it. What is only called a television programme has
# to be called a kind of story too.
SHOWS = r"talent|reality|game show|talk|infotainment|rotocalco|varietà|contenitore|pubblicità|telegiornale|investigativo|dating|daiting|sportivo|divulga|musicale$"
STORIES = r"dramm|drama|commedia|comed|comico|sitcom|poliziesc|giallo|thriller|fantas|animat|anime|avventura|crime|horror|soap|sceneggiato|storico"
# "Part of the series" of a magazine's hundred best, or of everything a studio made.
LISTS = r"greatest|best films|top \d+|\blist of|feature films?$|original movies"
# A category's name without what says when, where and in which language: "2010s English-language
# science fiction action films" and "American science fiction action films" are one.
PLACE = (
    "american british english scottish welsh irish french german austrian swiss belgian dutch italian spanish "
    "portuguese catalan basque greek turkish swedish danish norwegian finnish icelandic polish czech czechoslovak "
    "slovak hungarian romanian bulgarian serbian croatian bosnian yugoslav slovenian albanian macedonian russian "
    "soviet ukrainian georgian armenian estonian latvian lithuanian israeli iranian iraqi lebanese egyptian moroccan "
    "tunisian algerian nigerian indian pakistani bangladeshi nepalese chinese taiwanese japanese korean thai "
    "vietnamese filipino philippine indonesian malaysian singaporean australian canadian quebec mexican cuban "
    "brazilian argentine chilean colombian peruvian venezuelan uruguayan european african scandinavian"
).split()
PREFIX = re.compile(
    r"^(\d{4}s?|\d\d(st|th)-century|[a-z]+-language|(north|south|east|west) (african|korean|german)|hong kong|"
    r"new zealand|latin american|african-american|" + "|".join(PLACE) + r")\s+"
)
# How a film was made, sold and rewarded says nothing of what it is like...
DROP = re.compile(
    r"award|winner|nominat|festival|film registry|network|original (programming|films|series)|television series by|"
    r"(shot|filmed|produced|scored|directed|edited|written|created) (in|at|on|by)|with (screenplays|scores|underscores)|"
    r"distribut|(pictures|studios?|entertainment|productions?|cinema|company\)?|channel|media|kids) films|censored|"
    r"controvers|upcoming|lost films|debut|sequels?$|remakes?|based on|adapted|featuring|whose|impacted|postponed|"
    r"suspended|revived|endings|spin-?offs?|video games|manga|stubs|silent|black-and-white"
)
# ... these words do, and so does where it is set, a little.
KEEP = re.compile(
    r"about |in fiction|in film|in popular culture|comed|commedia|drama|thriller|horror|western|noir|roman(ce|tic)|"
    r"action|adventure|science fiction|fantasy|musical|\bwar\b|crime|mystery|epic|sport|biograph|histor|superhero|spy|"
    r"heist|teen|coming-of-age|christmas|animat|monster|zombie|vampire|ghost|slasher|giallo|police|polizi|gangster|"
    r"mafia|disaster|survival|road|buddy|parod|satir|dystop|apocalyptic|time travel|space|martial arts|kung fu|prison|"
    r"legal|courtroom|politic|psycholog|dance|music|anime|sitcom|medical|cyberpunk|nonlinear|twist|philosoph|"
    r"unreliable|existential|metafict|self-reflexive|surreal|dream|found footage|anthology|hyperlink|documentar|"
    r"supernatural|haunted|demon|splatter|serial killer|vigilante|chase|robot|swashbuckl|pirate|seafaring|samurai|"
    r"sword|treasure|espionage|detective|boxing|racing|gothic|fairy|magic|witch|dinosaur|alien|related films|feminist|"
    r"religious|christian|cannibal|neo-|art films|avant-garde|children|family|high school|midlife|pregnancy|aviation|"
    r"business|hood films|girls with guns|puppet|telenovela|new hollywood|mad scientist"
)
SET = re.compile(r"\bset (in|on|at|during) ")


def kinds(categories):
    """What a title's categories say it is like, and how much each says."""
    out = {}
    for c in categories:
        c = c.lower()
        while PREFIX.match(c):
            c = PREFIX.sub("", c, count=1)
        if not DROP.search(c):
            if SET.search(c) or "related films" in c:
                out[c] = 0.4
            elif KEEP.search(c):
                out[c] = 1.0
    return out


class Raw:
    """The tables fetch.py kept."""

    def __init__(self, folder):
        self.dir = Path(folder)

    def rows(self, name):
        path = self.dir / f"{name}.tsv"
        if not path.exists():
            print("missing table", name, file=sys.stderr)
            return
        with open(path, encoding="utf-8") as lines:
            next(lines, None)
            for line in lines:
                yield line.rstrip("\n").split("\t")

    def many(self, name):
        out = collections.defaultdict(list)
        for row in self.rows(name):
            out[row[0].strip("<>")].append(row[1])
        return out

    def items(self, name):
        return {k: [v.strip("<>") for v in vs if v.startswith("<Q")] for k, vs in self.many(name).items()}

    def texts(self, name):
        out = {}
        for key, values in self.many(name).items():
            texts = [unquote(v) for v in values]
            out[key] = [t for t in texts if t]
        return out

    def json(self, name):
        path = self.dir / f"{name}.json"
        return json.loads(path.read_text()) if path.exists() else {}


def unquote(value):
    m = re.match(r'"(.*)"(@[\w-]+)?$', value)
    if not m:
        return ""
    text = m.group(1).replace('\\"', '"').replace("\\n", " ").replace("\\\\", "\\")
    return re.sub(r"\s+", " ", text).strip()


def tidy(name):
    """A label without the note some editors put after it: "Belfast (film 2021)"."""
    return re.sub(r"\s*\((film|serie|series|TV|miniserie|programma|movie|television)[^)]*\)$", "", name, flags=re.I).strip()


# Countries under the names they are looked for by.
CALLED = {
    "People's Republic of China": "China", "Republic of Ireland": "Ireland", "British Raj": "India",
    "British Hong Kong": "Hong Kong", "West Germany": "Germany", "Nazi Germany": "Germany",
    "Weimar Republic": "Germany", "German Reich": "Germany", "Kingdom of Italy": "Italy",
    "Empire of Japan": "Japan", "Francoist Spain": "Spain",
}


def homes(titles):
    """Which country a film is from: of a co-production's, the ones its article's categories put it
    under, or else the ones whose language it speaks. An American film with Italian money is no
    Italian film."""
    spoken = collections.defaultdict(collections.Counter)
    for t in titles.values():
        if len(t["country"]) == 1:
            spoken[t["country"][0]].update(t["lang"])
    own = {c: {l for l, n in counts.items() if n * 10 >= sum(counts.values())} for c, counts in spoken.items()}
    for t in titles.values():
        # "1972 American films", "Italian crime drama films"; not "1972 Italian-language films".
        said = "|".join(re.sub(r"^\d{4}s? ", "", c).lower() for c in t["categories"])
        under = [c for c in t["country"] if c in FROM and re.search(rf"(^|\|)({FROM[c]}) ", said)]
        if len(t["country"]) > 1 and under:
            t["country"] = under
        elif len(t["country"]) > 1 and t["lang"]:
            here = [c for c in t["country"] if own.get(c, set()) & set(t["lang"])]
            t["country"] = here or t["country"][:1]


def scale(values):
    """Counts as fractions of the largest, on a logarithmic scale."""
    top = math.log1p(max(values.values(), default=1)) or 1
    return {k: math.log1p(v) / top for k, v in values.items()}


def load_titles(raw, kind):
    labels = raw.json("labels")
    name = lambda q: labels.get(q, ["", ""])[0]
    ids, links = {}, {}
    for f, x, s in raw.rows(f"{kind}_id"):
        m = re.fullmatch(r'"tt(\d{5,9})"', x)
        if m:
            ids.setdefault(f.strip("<>"), int(m.group(1)))
            links[f.strip("<>")] = int(s)
    en, it, mul, own = (raw.texts(f"{kind}_{t}") for t in ("en", "it", "mul", "orig"))
    genre, country, clas = (raw.items(f"{kind}_{t}") for t in ("genre", "country", "class"))
    director, creator, cast = (raw.items(f"{kind}_{t}") for t in ("director", "creator", "cast"))
    subject, series, award = (raw.items(f"{kind}_{t}") for t in ("subject", "series", "award"))
    based, writer, lang = (raw.items(f"{kind}_{t}") for t in ("based", "writer", "lang"))
    date, end = raw.many(f"{kind}_date"), raw.many(f"{kind}_end")
    number = lambda v: float(v) if re.fullmatch(r"[\d.]+", v) else 0.0
    minutes = {q: [number(v.strip('"')) for v in vs] for q, vs in raw.many(f"{kind}_minutes").items()}
    views_en, views_it = raw.json(f"views_{kind}_en"), raw.json(f"views_{kind}_it")
    cats = raw.json(f"cats_{kind}")
    box_it, box_en = raw.json(f"box_{kind}_it"), raw.json(f"box_{kind}_en")
    aka_it, aka_en = (raw.texts(f"{kind}_aka_{t}") for t in ("it", "en"))
    boxed = lambda box, what: [v[2:] for v in box if v.startswith(what)]
    picked = set(raw.json(f"pick_{kind}") or ids)
    year = lambda vs: sorted(int(v[:4]) for v in vs if re.match(r"(18|19|20)\d\d-", v))
    out = {}
    for q in picked:
        if q not in ids or ids[q] in NEVER:
            continue
        genres = " | ".join(name(g) for g in genre.get(q, []))
        classes = " | ".join(name(c) for c in clas.get(q, []))
        words = " | ".join([name(s) for s in subject.get(q, [])] + cats.get(q, []))
        if re.search(OUT_ALTOGETHER, genres, re.I):
            continue
        if re.search(r"short film|animated short|cartoon short", classes, re.I):
            continue
        box = [g.strip() for v in boxed(box_it.get(q, []), "g:") for g in v.split(",")]
        if kind == "tv":
            if re.search(FORMATS, genres + " | " + classes, re.I) or (box and re.search(SHOWS, box[0])):
                continue
            if classes == "television program" and not re.search(STORIES, genres + " | " + " | ".join(box), re.I):
                continue
        english = tidy((en.get(q) or mul.get(q) or own.get(q) or [""])[0])
        if not english or len(english.encode()) > 200:
            continue
        italian = tidy((it.get(q) or [""])[0])
        original = [tidy(t) for t in own.get(q, [])]
        original = next((t for t in original if t.lower() not in (english.lower(), italian.lower())), "")
        years, ended = year(date.get(q, [])), year(end.get(q, []))
        out[q] = {
            "q": q,
            "imdb": ids[q],
            "tv": kind == "tv",
            "links": links[q],
            "en": english,
            "it": "" if italian == english or len(italian.encode()) > 200 else italian,
            "own": original if len(original.encode()) <= 200 else "",
            "year": years[0] if years else 0,
            "until": ended[-1] if ended else 0,
            # Some are in seconds or hours; those are left out.
            "minutes": next((round(m) for m in minutes.get(q, []) if 1 < m <= 600), 0),
            "genres": genres + (" | animated" if re.search("animat|anime", classes, re.I) else "")
            + (" | documentary" if re.search("documentar", classes, re.I) else ""),
            "words": words,
            "kinds": kinds(cats.get(q, [])),
            "categories": cats.get(q, []),
            # What the box on its page puts first.
            "box": box,
            "billed_it": boxed(box_it.get(q, []), "a:"),
            "billed_en": boxed(box_en.get(q, []), "a:"),
            "aka": aka_it.get(q, []) + aka_en.get(q, []),
            "country": list(dict.fromkeys(CALLED.get(name(c), name(c)) for c in country.get(q, []))),
            "lang": lang.get(q, []),
            # A series is its creator's before it is that of whoever directed an episode.
            "directors": (creator.get(q, []) or director.get(q, [])[:2]) if kind == "tv" else director.get(q, []),
            "cast": cast.get(q, []),
            "writers": writer.get(q, []),
            "subject": subject.get(q, []),
            "series": [s for s in series.get(q, []) if not re.search(LISTS, name(s), re.I)],
            "based": based.get(q, []),
            "oscar": BEST_PICTURE in award.get(q, []),
            "views": views_en.get(q, 0),
            "views_it": views_it.get(q, 0),
        }
    return out


def facets(t):
    """The bits of a title's genres and themes, of the ones that are the most of what it is, and how
    much of it each is."""
    bit = {n: 1 << i for i, (n, _) in enumerate(GENRES)}
    said = lambda pattern, text: bool(pattern and re.search(pattern, text, re.I))
    by_genre = {n for n, pattern in GENRES if said(pattern, t["genres"])}
    by_words = {n for n, pattern in BY_WORDS.items() if said(pattern, t["words"])}
    kinds_text = " | ".join(t["kinds"])
    by_category = {n for n, pattern in IN_CATEGORIES.items() if said(pattern, kinds_text)}
    by_box = list(dict.fromkeys(IN_BOXES[g] for g in t["box"] if g in IN_BOXES))
    plain = by_genre & set(IN_CATEGORIES)
    if by_category:
        # A comedy-drama is a comedy when it is called one elsewhere too.
        if "Comedy" in plain and said(r"comedy[- ]drama|satirical", kinds_text) and said(r"comedy(?! drama)|parody", t["genres"]):
            by_category.add("Comedy")
        plain = by_category | (plain & ALSO_WIKIDATA)
    elif by_box:
        plain = plain & ALSO_WIKIDATA
    plain |= set(by_box)
    # A documentary is called one by more than a slip in Wikidata.
    if by_box and "Documentary" not in by_box and "Documentary" not in by_category:
        plain.discard("Documentary")
    has = plain | by_words | (by_genre - set(IN_CATEGORIES))
    if t["oscar"]:
        has.add("Best Picture Oscar")
    if {"Comedy", "Horror"} <= has:
        has.add("Horror comedy")
    # How much of it each genre is, by its place in the box and by how many categories name it; a
    # comedy-drama is half a comedy.
    named = {n: sum(said(pattern, k) for k in t["kinds"]) for n, pattern in IN_CATEGORIES.items()}
    named["Comedy"] += 0.5 * sum(said(r"comedy[- ]drama", k) for k in t["kinds"])
    most = max(named.values(), default=0)
    share = {}
    for n in plain:
        told = []
        if by_box:
            told.append({0: 1.0, 1: 0.7, 2: 0.45}.get(by_box.index(n), 0.3) if n in by_box else 0.0)
        if most:
            told.append(named[n] / most)
        share[n] = sum(told) / len(told) if told else (1.0 if len(plain) <= 2 else 0.5)
    # A theme is what it is about when its genre says so, or more than one category does: Rocky is
    # an "American Christmas film" too.
    for n in has - set(IN_CATEGORIES):
        times = sum(said(BY_WORDS[n], c) and not said(SET_AT_CHRISTMAS, c) for c in t["categories"]) if n in BY_WORDS else 0
        at_home = n not in AT_HOME_IN or any(share.get(g, 0) >= 0.4 for g in AT_HOME_IN[n])
        told = n not in BY_WORDS or times >= 2 or (n in by_genre and (times or not t["categories"]))
        share[n] = 1.0 if told and at_home else 0.0
    # A film that is as much a comedy as a romance is a romantic comedy, whoever forgot to say so.
    if min(share.get("Comedy", 0), share.get("Romance", 0)) >= 0.5 and not has & {"Horror", "Action"}:
        has.add("Romantic comedy")
        share["Romantic comedy"] = 1.0
    # Lady and the Tramp is called one too, but it is a cartoon to everybody.
    if share.get("Animation", 0) >= 0.5:
        share["Romantic comedy"] = 0.0
    share["Horror comedy"] = max(share.get("Horror comedy", 0), min(share.get("Comedy", 0), share.get("Horror", 0)))
    # A theme brings its genre along.
    for theme, genre in (("Romantic comedy", "Comedy"), ("Romantic comedy", "Romance"), ("Black comedy", "Comedy"),
                         ("Horror comedy", "Horror"), ("Spaghetti western", "Western"), ("Giallo", "Thriller"),
                         ("Zombies", "Horror"), ("Psychological thriller", "Thriller")):
        if theme in has:
            has.add(genre)
    main = {n for n in has if share.get(n, 0) >= 0.5}
    # Four steps for a genre, yes or no for a theme (atlas.rs `share`).
    steps = 0
    for i, (n, _) in enumerate(GENRES):
        if n in has and i < PLAIN:
            steps |= min(3, int(share.get(n, 0) * 4)) << (2 * i)
        elif n in main:
            steps |= 1 << (PLAIN + i)
    bits = lambda names: sum(b for n, b in bit.items() if n in names)
    return bits(has), bits(main), steps


def adult(t, names):
    said = (t["genres"] + " | " + t["words"]).lower()
    known = max(t["fame"], t["fame_it"])
    return (
        t["imdb"] in BY_NAME_ONLY
        or any(known < least and re.search(what, said) for what, least in ADULT)
        or ("sex comed" in t["genres"].lower() and known < 0.6)
        or any(names.get(p, {}).get("en") in ADULT_MAKERS for p in t["directors"])
    )


def fame(titles):
    """Two numbers, 0 to 1: the world's (English readers and languages covered) and Italy's."""
    christmas = 1 << [n for n, _ in GENRES].index("Christmas")
    links = scale({q: t["links"] for q, t in titles.items()})
    en = scale({q: t["views"] for q, t in titles.items()})
    it = scale({q: t["views_it"] for q, t in titles.items()})
    for q, t in titles.items():
        # The views are of two months; a Christmas film is not that famous in July.
        season = 0.12 if t["mask"] & christmas else 0.0
        world = 0.5 * links[q] + 0.5 * max(0, en[q] - season)
        italy = 0.3 * links[q] + 0.7 * max(0, it[q] - season)
        t["fame"], t["fame_it"] = world, italy


# How much a near story counts beside what two titles share, and from how near on it does; how much
# it counts that readers went from the one title's article to the other's, and how many of them
# make half of that.
STORY, STORY_FROM = 0.55, 0.2
READERS, HALF = 0.3, 60


def paths(raw, titles):
    """The titles readers went on to from each one's article, and came from, with how many did: in
    the Italian Wikipedia a reader counts as three, there are that many fewer."""
    taken = collections.defaultdict(collections.Counter)
    names = {q: {spelled(n) for n in (t["en"], t["it"], t["own"]) if n} for q, t in titles.items()}
    for wiki, weight in (("en", 1), ("it", 3)):
        for came, went, count in raw.rows(f"clicks_{wiki}"):
            if came == went or came not in titles or went not in titles:
                continue
            readers = weight * int(count)
            # Who looks for Titanic and lands on Titanic II was not sent there by a likeness.
            series = set(titles[came]["series"]) & set(titles[went]["series"])
            if not series and any(a == b or a.startswith(b + " ") or b.startswith(a + " ") for a in names[came] for b in names[went]):
                readers *= 0.15
            taken[came][went] += readers
            taken[went][came] += 0.5 * readers
    return taken


def alike(titles, stories, taken, wanted=None):
    """For each title (or the `wanted` ones) the ones most like it. A feature two titles share counts by how rare it is;
    who made them, what they are about, their genres, how near their stories are and whether readers
    of the one go on to the other count most, then their years, their country and, a little, how
    well known the other one is."""
    order = list(titles)
    features, having = {}, collections.defaultdict(list)
    for q in order:
        t, f = titles[q], {}
        for c, says in t["kinds"].items():
            f["c:" + c] = says
        for g in filter(None, t["genres"].split(" | ")):
            f["g:" + g.lower()] = 1.0
        for i, (name, _) in enumerate(GENRES):
            if t["mask"] >> i & 1:
                f["m:" + name] = 0.6
        # Where it is from is part of what a film is like, but for the American ones everybody sees.
        for c in t["country"][:2]:
            if c not in ("", "United States"):
                f["h:" + c] = 1.2
                for i, (name, _) in enumerate(GENRES[:20]):
                    if t["mask"] >> i & 1:
                        f[f"h:{c} {name}"] = 0.8
        for s in t["subject"]:
            f["s:" + s] = 1.1
        for s in t["series"]:
            f["r:" + s] = 2.2
        for s in t["based"]:
            f["b:" + s] = 1.2
        for p in t["directors"]:
            f["d:" + p] = 1.25
        for p in t["writers"][:4]:
            f["w:" + p] = 0.4
        for p in t["top"]:
            f["a:" + p] = 0.45
        features[q] = f
        for k in f:
            having[k].append(q)
    total = len(order)
    # Past a point, rarer is not more telling: two films are not twins for one odd subject.
    rare = {k: min(5.0, math.log(total / len(v))) for k, v in having.items()}
    # A title of which little is known is not close to everything that shares it.
    size = {q: math.sqrt(80 + sum((w * rare[k]) ** 2 for k, w in f.items())) for q, f in features.items()}
    renown = {q: max(titles[q]["fame"], titles[q]["fame_it"]) for q in order}
    plain = (1 << PLAIN) - 1
    out = {}
    for q in wanted or order:
        t, f = titles[q], features[q]
        if t["hidden"]:
            out[q] = []
            continue
        score = collections.defaultdict(float)
        for k, w in f.items():
            if len(having[k]) > 4000:
                continue
            gain = w * rare[k] ** 2
            for other in having[k]:
                score[other] += gain * features[other][k]
        told = {}
        for pair in stories.get(q, "").split():
            other, _, cosine = pair.partition(":")
            if other in titles:
                told[other] = float(cosine)
                score.setdefault(other, 0.0)
        for other in taken.get(q, ()):
            score.setdefault(other, 0.0)
        ranked = []
        for other, s in score.items():
            o = titles[other]
            if other == q or o["hidden"] or o["tv"] != t["tv"]:
                continue
            apart = abs(t["year"] - o["year"]) if t["year"] and o["year"] else 15
            # Shared plain genres that are too common to count above still have to agree.
            both = 0.0
            for which in ("mask", "main"):
                mine, theirs = t[which] & plain, o[which] & plain
                both += 0.5 * bin(mine & theirs).count("1") / max(1, bin(mine | theirs).count("1"))
            # A story about a shark is not like another one when the one is for children: how near
            # it is, and where readers go, counts as far as the genres agree.
            readers = taken[q][other] if q in taken else 0
            near = s / (size[q] * size[other]) + (0.25 + 0.75 * both) * (
                STORY * max(0.0, told.get(other, 0.0) - STORY_FROM) + READERS * readers / (readers + HALF)
            )
            if near < 0.02:
                continue
            home = bool(set(t["country"]) & set(o["country"]))
            # Who watches an Italian (or a Korean) film looks for others from there more than who
            # watches an American one does.
            abroad = "United States" not in t["country"]
            place = (1.4 if home else 0.8) if abroad else (1.08 if home else 0.95)
            # Nobody looks for the forgotten cousin of a film everyone knows.
            lesser = max(0.0, renown[q] - renown[other])
            ranked.append(
                (
                    near
                    * (0.55 + 0.45 * both)
                    * place
                    * math.exp(-apart / 60 - 2.2 * lesser)
                    * (0.4 + renown[other]),
                    other,
                )
            )
        ranked.sort(key=lambda r: (-r[0], r[1]))
        # The same hand is a likeness, not the only one: past seven, a director's films go last.
        same, others, by = [], [], collections.Counter()
        for _, o in ranked[: LIKE * 4]:
            shared = set(t["directors"]) & set(titles[o]["directors"])
            by.update(shared)
            sequel = bool(set(t["series"]) & set(titles[o]["series"]))
            (others if shared and not sequel and max(by[d] for d in shared) > 7 else same).append(o)
        out[q] = (same + others)[:LIKE]
    return out


def billing(raw, titles):
    """Put who plays in each title in the order its articles name them, the leads first; the ones
    only Wikidata knows of come after them."""
    who = raw.json("who_all")
    by_article = {w: {d[w + "wiki"]: p for p, d in who.items() if d[w + "wiki"]} for w in ("en", "it")}
    for t in titles.values():
        cast = set(t["cast"])
        by_name = {n: p for p in t["cast"] if p in who for n in (who[p]["en"], who[p]["it"]) if n}
        places = collections.defaultdict(list)
        for wiki in ("en", "it"):
            for i, name in enumerate(t["billed_" + wiki]):
                bare = re.sub(r"\s*\(.*\)$", "", name)
                p = by_article[wiki].get(name) or by_name.get(bare)
                if p:
                    places[p].append(i)
        lists = sum(1 for wiki in ("en", "it") if t["billed_" + wiki])
        # Named by one of two articles, somebody is likely lower than there.
        order = sorted(places, key=lambda p: (sum(places[p]) + 6 * (lists - len(places[p]))) / max(1, lists))
        t["billing"] = order
        t["cast"] = order + [p for p in t["cast"] if p not in places]


def load_people(raw, titles):
    """Who directed or played in the titles, with a portrait's file name and their fame."""
    who = raw.json("who_all")
    links = {p: d["links"] for p, d in who.items()}
    ve, vi = raw.json("views_who_en"), raw.json("views_who_it")
    others = raw.json("who_aka")
    decoded = lambda file: re.sub(r"(%[0-9A-Fa-f]{2})+", lambda m: bytes.fromhex(m.group(0).replace("%", "")).decode(errors="replace"), file)
    actor = {"Q33999", "Q10800557", "Q10798782", "Q2405480", "Q2259451", "Q245068", "Q948329", "Q11481802"}
    works = collections.defaultdict(lambda: [0.0, 0, 0])
    for t in titles.values():
        for p in t["directors"]:
            works[p][0] += t["fame"]
            works[p][1] += 1
        for p in t["cast"]:
            works[p][0] += 0.5 * t["fame"]
            works[p][2] += 1
    people = {}
    lw, le, li = scale(links), scale(ve), scale(vi)
    for p, (weight, directed, acted) in works.items():
        about = who.get(p, {})
        name = about.get("en") or about.get("it")
        if not name or len(name.encode()) > 120 or about["links"] < 3:
            continue
        jobs = set(about["jobs"])
        # A director seen for a moment in a few films is a director.
        acts = acted > 0 and (directed == 0 or (bool(jobs & actor) and acted >= max(2, directed / 4)))
        # Politicians and athletes who appear as themselves are not looked for here.
        if directed == 0 and jobs and not jobs & actor and acted < 6:
            continue
        people[p] = {
            "name": tidy(name),
            "image": decoded(about["image"]),
            "born": int(about["born"]) if re.match(r"(18|19|20)\d\d$", about["born"]) else 0,
            "flags": (ACTS if acts else 0)
            | (DIRECTS if directed else 0)
            | (WOMAN if about["gender"] in ("Q6581072", "Q1052281") else 0),
            "fame": 0.35 * lw.get(p, 0) + 0.4 * le.get(p, 0) + 0.25 * min(1, weight / 12),
            "fame_it": 0.2 * lw.get(p, 0) + 0.55 * li.get(p, 0) + 0.25 * min(1, weight / 12),
            "works": weight,
            "aka": others.get(p, []),
        }
    best = sorted(people, key=lambda p: -(max(people[p]["fame"], people[p]["fame_it"]) + 0.1 * min(1, people[p]["works"])))
    return {p: people[p] for p in best[:PEOPLE]}


def spelled(name):
    """As the app compares names (atlas/find.rs `fold`), about."""
    bare = "".join(c for c in unicodedata.normalize("NFD", name) if not unicodedata.combining(c))
    return re.sub(r"[^0-9a-z]+", " ", bare.lower()).strip()


def also_called(names, others, most):
    """Of what else something is called, what its own names do not answer to already."""
    # A name in another alphabet leaves nothing to compare, and nothing is part of everything: with it
    # "Kimi no Na wa" and every other title spoken in Japanese, Korean or Chinese lost these.
    have = [s for s in (spelled(n) for n in names if n) if s]
    out = []
    for other in others:
        if not 2 < len(other) <= 60 or re.search(r"[^\u0000-\u024F\u2010-\u2026]", other):
            continue
        s = spelled(tidy(other))
        letters = s.replace(" ", "")
        if len(letters) < 2:
            continue
        # "Leonardo Wilhelm DiCaprio" says no more than "Leonardo DiCaprio", nor does a part of it.
        if any(set(h.split()) <= set(s.split()) or s in h or letters == h.replace(" ", "") for h in have):
            continue
        have.append(s)
        out.append(tidy(other))
    return out[:most]


class Names:
    def __init__(self):
        self.data, self.at = bytearray(), {}

    def put(self, text):
        if not text:
            return NONE
        if text not in self.at:
            raw = text.encode()
            assert len(raw) < 256, text
            self.at[text] = len(self.data)
            self.data += bytes([len(raw)]) + raw
        return self.at[text]


def write(titles, people, like, path):
    order = sorted(titles.values(), key=lambda t: t["imdb"])
    place = {t["q"]: i for i, t in enumerate(order)}
    who = {p: i for i, p in enumerate(people)}
    names = Names()
    tally = collections.Counter(c for t in order for c in t["country"][:2])
    countries = [c for c, _ in tally.most_common(200) if c]
    mark = {c: i + 1 for i, c in enumerate(countries)}
    u16 = lambda v: struct.pack(f"<{len(v)}H", *v)
    u32 = lambda v: struct.pack(f"<{len(v)}I", *v)
    share = lambda v: max(0, min(65535, round(v * 65535)))
    cast, cast_at, behind, sims, like_at = [], [0], [], [], [0]
    for t in order:
        directors = [who[p] for p in t["directors"][:3] if p in who]
        players = [who[p] for p in t["top"] if p in who]
        cast += directors + players
        cast_at.append(len(cast))
        behind.append(len(directors))
        sims += [place[o] for o in like[t["q"]] if o in place]
        like_at.append(len(sims))
    akas = [
        (i, names.put(n))
        for i, t in enumerate(order)
        if max(t["fame"], t["fame_it"]) >= KNOWN and not t["hidden"]
        for n in also_called([t["en"], t["it"], t["own"]], t["aka"], 3)
    ]
    who_akas = [
        (i, names.put(n)) for i, p in enumerate(people.values()) for n in also_called([p["name"]], p["aka"], 2)
    ]
    pair = lambda t: [mark.get(c, 0) for c in (t["country"] + ["", ""])[:2]]
    # Italy is kept when it is one of a co-production's many countries.
    for t in order:
        if "Italy" in t["country"][2:]:
            t["country"] = ["Italy"] + [c for c in t["country"] if c != "Italy"]
    body = b"".join([
        u32([t["imdb"] for t in order]),
        u16([t["year"] for t in order]),
        u16([t["until"] for t in order]),
        u16([t["minutes"] if t["minutes"] >= (15 if t["tv"] else 40) else 0 for t in order]),
        bytes((SERIES if t["tv"] else 0) | (HIDDEN if t["hidden"] else 0) for t in order),
        u16([share(t["fame"]) for t in order]),
        u16([share(t["fame_it"]) for t in order]),
        struct.pack(f"<{len(order)}Q", *(t["mask"] for t in order)),
        struct.pack(f"<{len(order)}Q", *(t["share"] for t in order)),
        bytes(c for t in order for c in pair(t)),
        u32([names.put(t["en"]) for t in order]),
        u32([names.put(t["it"]) for t in order]),
        u32([names.put(t["own"]) for t in order]),
        u32(cast_at),
        bytes(behind),
        bytes(t["billed"] for t in order),
        u32(like_at),
        u32([names.put(p["name"]) for p in people.values()]),
        u32([int(q[1:]) for q in people]),
        u32([names.put(p["image"]) for p in people.values()]),
        u16([share(p["fame"]) for p in people.values()]),
        u16([share(p["fame_it"]) for p in people.values()]),
        bytes(p["flags"] for p in people.values()),
        u16([p["born"] for p in people.values()]),
        u16(cast),
        u16(sims),
        u16([i for i, _ in akas]),
        u32([n for _, n in akas]),
        u16([i for i, _ in who_akas]),
        u32([n for _, n in who_akas]),
        u32([names.put(n) for n, _ in GENRES]),
        u32([names.put(c) for c in countries]),
    ])
    head = [VERSION, len(order), len(people), len(cast), len(sims), len(GENRES), len(countries), len(names.data)]
    head += [len(akas), len(who_akas)]
    path.write_bytes(b"VATL" + u32(head) + body + bytes(names.data))
    print(f"{path}: {path.stat().st_size / 1e6:.2f} MB, {len(order)} titles, {len(people)} people, "
          f"{len(cast)} credits, {len(sims)} likenesses, {len(akas)} + {len(who_akas)} other names, "
          f"{len(names.data) / 1e6:.2f} MB of names")


def rename(raw, path):
    """What else its titles are called, made anew in the index as it is: the rest takes the model."""
    data = path.read_bytes()
    head = list(struct.unpack("<10I", data[4:44]))
    version, n, who, cast, like, facets, countries, _, akas, who_akas = head
    assert version == VERSION, version
    # The columns of `write`, one after the other: the titles' ...
    at, columns = 44, {}
    for column, width in [("imdb", 4), ("year", 2), ("until", 2), ("minutes", 2), ("flags", 1), ("fame", 2),
                          ("fame_it", 2), ("mask", 8), ("share", 8), ("country", 2), ("en", 4), ("it", 4), ("own", 4)]:
        columns[column] = struct.unpack_from(f"<{n * width // max(1, min(width, 4))}{ {1: 'B', 2: 'H'}.get(width, 'I')}", data, at)
        at += n * width
    # ... their casts and what they are like, the people, and then these names.
    at += 4 * (n + 1) + 2 * n + 4 * (n + 1) + 19 * who + 2 * cast + 2 * like
    after = at + 6 * akas
    texts = after + 6 * who_akas + 4 * facets + 4 * countries
    names, i = Names(), 0
    names.data = bytearray(data[texts:])
    while i < len(names.data):
        end = i + 1 + names.data[i]
        names.at.setdefault(names.data[i + 1 : end].decode(), i)
        i = end
    called = {offset: text for text, offset in names.at.items()}
    # The better covered of two items with one number, as in `main`.
    items = {}
    for kind in ("film", "tv"):
        others = [raw.texts(f"{kind}_aka_{lang}") for lang in ("it", "en")]
        for q, x, links in raw.rows(f"{kind}_id"):
            m, q = re.fullmatch(r'"tt(\d{5,9})"', x), q.strip("<>")
            if m and int(links) > items.get(int(m.group(1)), (-1,))[0]:
                items[int(m.group(1))] = (int(links), [t for table in others for t in table.get(q, [])])
    found = []
    for i in range(n):
        known = max(columns["fame"][i], columns["fame_it"][i]) / 65535 >= KNOWN
        if known and not columns["flags"][i] & HIDDEN:
            own = [called.get(columns[c][i], "") for c in ("en", "it", "own")]
            found += [(i, names.put(name)) for name in also_called(own, items.get(columns["imdb"][i], (0, []))[1], 3)]
    head[7], head[8] = len(names.data), len(found)
    body = struct.pack(f"<{len(found)}H", *(i for i, _ in found)) + struct.pack(f"<{len(found)}I", *(o for _, o in found))
    path.write_bytes(b"VATL" + struct.pack("<10I", *head) + data[44:at] + body + data[after:texts] + bytes(names.data))
    print(f"{path}: {akas} other names of titles before, {len(found)} now")


def main():
    raw = Raw(sys.argv[1])
    if "--names" in sys.argv:
        return rename(raw, OUT)
    titles = load_titles(raw, "film")
    print("films", len(titles))
    shows = load_titles(raw, "tv")
    print("series", len(shows))
    titles.update({q: t for q, t in shows.items() if q not in titles})
    homes(titles)
    for t in titles.values():
        t["mask"], t["main"], t["share"] = facets(t)
        t["top"], t["billed"] = [], 0
    fame(titles)
    names = raw.json("who_all")
    for t in titles.values():
        t["hidden"] = adult(t, names)
    if "--stories" in sys.argv:
        plots = {**raw.json("plot_film_en"), **raw.json("plot_tv_en")}
        told = {q: plots[q][0] for q in titles if plots.get(q)}
        (raw.dir / "stories.json").write_text(json.dumps(told, ensure_ascii=False))
        print("stories.json", len(told))
        return
    # One entry for each IMDb number: the better covered of two items.
    by_number = {}
    for t in sorted(titles.values(), key=lambda t: -t["links"]):
        by_number.setdefault(t["imdb"], t)
    kept = []
    for tv, most in ((False, TITLES), (True, SERIES_TITLES)):
        some = [t for t in by_number.values() if t["tv"] == tv]
        some.sort(key=lambda t: -max(t["fame"], t["fame_it"]))
        kept += some[:most]
    titles = {t["q"]: t for t in kept}
    billing(raw, titles)
    people = load_people(raw, titles)
    print("people", len(people))
    for t in titles.values():
        billed = [p for p in t["billing"] if p in people][:CAST]
        rest = [p for p in t["cast"] if p in people and p not in billed]
        rest.sort(key=lambda p: -max(people[p]["fame"], people[p]["fame_it"]))
        t["top"], t["billed"] = (billed + rest)[:CAST], len(billed)
    near = raw.dir / "near.tsv"
    if not near.exists():
        print("missing near.tsv: no story is compared", file=sys.stderr)
    # Kept as it is written until it is asked for: four million pairs.
    stories = dict(line.rstrip("\n").split("\t") for line in open(near, encoding="utf-8")) if near.exists() else {}
    if "--show" in sys.argv:
        names = [n.lower() for n in sys.argv[sys.argv.index("--show") + 1 :]]
        shown = [q for q, t in titles.items() if {t["en"].lower(), t["it"].lower()} & set(names)]
        like = alike(titles, stories, paths(raw, titles), shown)
        for q in shown:
            t = titles[q]
            print(f"\n{t['en']} | {t['it']} ({t['year']}) fame {t['fame']:.2f}/{t['fame_it']:.2f}",
                  [n for i, (n, _) in enumerate(GENRES) if t["mask"] >> i & 1], "HIDDEN" if t["hidden"] else "")
            print("   ", " | ".join(f"{titles[o]['en']} ({titles[o]['year']})" for o in like[q]))
        return
    like = alike(titles, stories, paths(raw, titles))
    write(titles, people, like, OUT)


if __name__ == "__main__":
    main()
