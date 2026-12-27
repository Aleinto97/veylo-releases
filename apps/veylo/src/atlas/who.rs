//! The people of the index by name: one by a surname or the whole of it, several named together.
use super::find::*;
use super::heard::{near_line, Typed};
use super::*;
use std::collections::HashMap;

/// What a person does, as it is said beside their name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Actor { woman: bool },
    Director,
    ActorDirector { woman: bool },
    DirectorActor { woman: bool },
}
impl Role {
    /// Directing is what they are known for first.
    pub(crate) fn mostly_directs(self) -> bool {
        matches!(self, Role::Director | Role::DirectorActor { .. })
    }
    pub(crate) fn woman(self) -> bool {
        match self {
            Role::Actor { woman }
            | Role::ActorDirector { woman }
            | Role::DirectorActor { woman } => woman,
            Role::Director => false,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Role::Actor { woman: false } => tr!("Actor"),
            Role::Actor { woman: true } => tr!("Actress"),
            Role::Director => tr!("Director"),
            Role::ActorDirector { woman: false } => tr!("Actor and director"),
            Role::ActorDirector { woman: true } => tr!("Actress and director"),
            Role::DirectorActor { woman: false } => tr!("Director and actor"),
            Role::DirectorActor { woman: true } => tr!("Director and actress"),
        }
    }
}
/// How near a person's name is to the words as they are written.
pub(super) fn person_near(name: &str, typed: &str, words: &[&str], joined: &str) -> Option<f32> {
    // A surname alone is how most people are looked for, in one word or in two.
    let surname = |near: f32| {
        if name.strip_suffix(typed).is_some_and(|n| n.ends_with(' ')) {
            return near.max(2.4);
        }
        let last = name.rsplit(' ').next().unwrap_or(name);
        if typed.len() >= 4 && last.starts_with(typed) {
            return near.max(1.7);
        }
        near
    };
    if let Some(near) = nearness(name, typed, words) {
        return Some(surname(near));
    }
    let near = nearness_joined(name, joined)?;
    Some(if near == 1.6 { 2.3 } else { near })
}
/// Who the words can only mean: the people whose whole name or surname they are, as it is written
/// or, with `forgiving`, as it sounds, the likeliest first.
pub(super) fn called(words: &str, forgiving: bool) -> Vec<(f32, Person)> {
    let lists = lists();
    let typed: Vec<&str> = words.split(' ').collect();
    let joined: String = typed.concat();
    let mut who: Vec<(f32, Person)> = lists
        .people
        .iter()
        .filter_map(|(name, p)| {
            let near = person_near(name, words, &typed, &joined).filter(|n| *n >= 2.2)?;
            Some((near + person_fame(p), Person(p)))
        })
        .collect();
    if forgiving && who.is_empty() && joined.len() >= 5 && typed.len() <= 4 {
        let read: Vec<Typed> = typed
            .iter()
            .map(|w| Typed::new(w, typed.len() == 1, &lists.words))
            .collect();
        let read: Vec<&Typed> = read.iter().collect();
        for (i, p) in lists.people.whose.iter().enumerate() {
            let near = near_line(lists.people.words_of(i), &read, None, true);
            if let Some(near) = near.filter(|n| n.whole && n.score >= 1.7) {
                who.push((near.score + person_fame(*p), Person(*p)));
            }
        }
    }
    who.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
    // Once each, by the nearest of the names they go by.
    let mut there = std::collections::HashSet::new();
    who.retain(|w| there.insert(w.1));
    who.truncate(3);
    who
}
/// People known by their first names together, and who they are.
const GROUPS: [(&str, &[&str]); 10] = [
    (
        "aldo giovanni giacomo",
        &["Aldo Baglio", "Giovanni Storti", "Giacomo Poretti"],
    ),
    ("stanlio ollio", &["Stan Laurel", "Oliver Hardy"]),
    ("stanlio onlio", &["Stan Laurel", "Oliver Hardy"]),
    ("laurel hardy", &["Stan Laurel", "Oliver Hardy"]),
    ("gianni pinotto", &["Bud Abbott", "Lou Costello"]),
    ("abbott costello", &["Bud Abbott", "Lou Costello"]),
    ("franco ciccio", &["Franco Franchi", "Ciccio Ingrassia"]),
    ("toto peppino", &["Totò", "Peppino De Filippo"]),
    ("bud terence", &["Bud Spencer", "Terence Hill"]),
    ("cochi renato", &["Cochi Ponzoni", "Renato Pozzetto"]),
];
/// Somebody, and every title they had a hand in.
type Worked = (Person, Vec<Title>);
/// The people the words name when they name more than one, and have made something together: "bud
/// spencer terence hill", "boldi e de sica", "aldo giovanni e giacomo", "fratelli coen".
pub(super) fn together(typed: &str) -> Vec<Person> {
    let words: Vec<&str> = typed
        .split(' ')
        .filter(|w| !matches!(*w, "e" | "ed" | "and" | "con" | "with" | "y" | "et"))
        .collect();
    if !(2..=7).contains(&words.len()) {
        return vec![];
    }
    let said = words.join(" ");
    if let Some((_, names)) = GROUPS.iter().find(|(group, _)| *group == said) {
        return names.iter().filter_map(|n| person_named(n)).collect();
    }
    let brothers = |w: &str| {
        matches!(
            w,
            "fratelli" | "sorelle" | "brothers" | "sisters" | "bros" | "frati"
        )
    };
    if let Some(at) = words.iter().position(|w| brothers(w)) {
        let name = words
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != at)
            .map(|(_, w)| *w)
            .collect::<Vec<_>>()
            .join(" ");
        return family(&name);
    }
    // Every way to part the words into names, and of the people of those the ones with the most
    // titles in common.
    let mut known: HashMap<(usize, usize), Vec<Worked>> = HashMap::new();
    let mut best: (usize, Vec<Person>) = (0, vec![]);
    for cuts in 1u32..1 << (words.len() - 1) {
        let mut parts = vec![];
        let mut from = 0;
        for to in 1..=words.len() {
            if to == words.len() || cuts >> (to - 1) & 1 == 1 {
                parts.push((from, to));
                from = to;
            }
        }
        if parts.len() > 3 || parts.iter().any(|(a, b)| b - a > 3) {
            continue;
        }
        let named = parts.iter().all(|&(a, b)| {
            let who = known.entry((a, b)).or_insert_with(|| {
                // Of one word, only the very surname: too many sound like each other.
                called(&words[a..b].join(" "), b - a > 1)
                    .into_iter()
                    .map(|(_, p)| (p, p.titles()))
                    .collect()
            });
            !who.is_empty()
        });
        if !named {
            continue;
        }
        // One of each part, the titles they share so far.
        let mut chosen: Vec<(Vec<Person>, Vec<Title>)> = vec![(vec![], vec![])];
        for part in &parts {
            chosen = chosen
                .iter()
                .flat_map(|(who, shared)| {
                    known[part].iter().map(move |(p, titles)| {
                        let both = if who.is_empty() {
                            titles.clone()
                        } else {
                            let both = shared.iter().filter(|t| titles.contains(t));
                            both.copied().collect()
                        };
                        ([who.as_slice(), &[*p]].concat(), both)
                    })
                })
                .collect();
        }
        for (who, shared) in chosen {
            if shared.len() > best.0 {
                best = (shared.len(), who);
            }
        }
    }
    best.1
}
/// The people of one surname who made titles together, most of them first.
fn family(surname: &str) -> Vec<Person> {
    let lists = lists();
    let end = format!(" {surname}");
    let mut of: Vec<Worked> = lists
        .people
        .iter()
        .filter(|(name, _)| name.ends_with(&end))
        .map(|(_, p)| Person(p))
        // (Once each: some go by several names.)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|p| (p, p.titles()))
        .collect();
    of.sort_by_key(|(_, titles)| std::cmp::Reverse(titles.len()));
    of.truncate(12);
    let shared = |x: &[Title], y: &[Title]| x.iter().filter(|t| y.contains(t)).count();
    let pairs = (0..of.len()).flat_map(|i| (i + 1..of.len()).map(move |j| (i, j)));
    let Some((_, i, j)) = pairs
        .map(|(i, j)| (shared(&of[i].1, &of[j].1), i, j))
        .filter(|(n, ..)| *n > 0)
        .max_by_key(|(n, i, j)| (*n, std::cmp::Reverse((*i, *j))))
    else {
        return vec![];
    };
    // The others who were there most of the time.
    let common: Vec<Title> = of[i]
        .1
        .iter()
        .copied()
        .filter(|t| of[j].1.contains(t))
        .collect();
    let rest = (0..of.len())
        .filter(|k| *k != i && *k != j && shared(&common, &of[*k].1) * 2 >= common.len());
    [i, j].into_iter().chain(rest).map(|k| of[k].0).collect()
}
impl Atlas {
    /// The best-known person of exactly this name.
    pub(super) fn person_named(&self, name: &str) -> Option<Person> {
        let name = fold(name);
        let Lists {
            people, by_name, ..
        } = lists();
        let first = by_name.partition_point(|p| people.line((*p).into()) < name.as_str());
        by_name[first..]
            .iter()
            .take_while(|p| people.line((**p).into()) == name)
            .map(|p| Person(*p))
            .max_by(|x, y| self.known_person(*x).total_cmp(&self.known_person(*y)))
    }
}
/// The best-known person of this name, when the index has one.
pub(crate) fn person_named(name: &str) -> Option<Person> {
    atlas().person_named(name)
}
/// The person of this name who made `m`: who the index itself lists for it comes before a
/// better-known namesake (there are two Steve McQueens).
pub(crate) fn person_of(m: &Media, name: &str) -> Option<Person> {
    let folded = fold(name);
    let own = title_of(m).map(Title::people).unwrap_or_default();
    let own = own.into_iter().find(|p| fold(p.name()) == folded);
    own.or_else(|| person_named(name))
}
