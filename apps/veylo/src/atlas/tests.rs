//! The index the app ships, asked the way people ask.
use super::find::Found;
use super::*;
use crate::lang::{Lang, TEST_LANG};

fn names(titles: &[Title]) -> Vec<&'static str> {
    titles.iter().map(|t| atlas().english(*t)).collect()
}
fn found(query: &str) -> Found {
    find::search(query, true)
}
/// The names of what a search finds, nearest first.
fn hits(query: &str) -> Vec<&'static str> {
    let titles: Vec<Title> = found(query).titles.iter().map(|(_, t)| *t).collect();
    names(&titles)
}
fn people(query: &str) -> Vec<&'static str> {
    found(query).people.iter().map(|p| p.name()).collect()
}

#[test]
fn the_file_is_read_whole() {
    let a = atlas();
    assert!(
        a.titles > 20_000 && a.people > 10_000,
        "{} {}",
        a.titles,
        a.people
    );
    assert_eq!(a.facets[0], "Action");
    assert!(a.facets[..browse::PLAIN_GENRES].contains(&"Western"));
    assert!(!a.facets[browse::PLAIN_GENRES..].contains(&"Western"));
    assert!(TELLING.iter().all(|g| a.mask(&[g]) != 0));
    let numbers: Vec<u32> = a.all().map(|t| a.imdb.u32(t.0.into())).collect();
    assert!(
        numbers.windows(2).all(|w| w[0] < w[1]),
        "in the order of their numbers"
    );
    assert!(a.all().all(|t| !a.english(t).is_empty()));
    // A file of another make is refused, not misread.
    assert!(Atlas::read(b"VATL\x09\0\0\0").is_none());
    assert!(Atlas::read(&DATA[..DATA.len() / 2]).is_none());
}

#[test]
fn titles_are_known_by_their_italian_names() {
    assert_eq!(italian_name("tt0068646"), Some("Il padrino"));
    assert_eq!(italian_name("tt0099785"), Some("Mamma, ho perso l'aereo"));
    // The same in both languages.
    // (None where it is the English one, or nobody has written one down.)
    assert_eq!(italian_name("tt1375666"), None);
    assert_eq!(english_name("tt1375666"), Some("Inception"));
    assert_eq!(italian_name("tt9999999999"), None);
    assert_eq!(italian_name("tt0068646?x=1"), None);
}

#[test]
fn a_title_is_known_by_every_name_its_files_may_have() {
    for (imdb, name) in [
        ("tt5311514", "Kimi no Na wa"),
        ("tt0047478", "Shichinin no samurai"),
        ("tt6751668", "Gisaengchung"),
        ("tt0096283", "Tonari no Totoro"),
        // Its own names come first.
        ("tt0068646", "The Godfather"),
        ("tt0068646", "Il padrino"),
    ] {
        let names = super::names(imdb);
        assert!(names.contains(&name), "{name}: {names:?}");
    }
    assert!(super::names("tt9999999999").is_empty());
    // The first year anywhere, not the American one.
    assert_eq!(first_year("tt5311514"), Some(2016));
    assert_eq!(first_year("tt0068646"), Some(1972));
    assert_eq!(first_year("tt9999999999"), None);
}

#[test]
fn a_name_may_be_another_titles_too() {
    let of = |imdb: &str, names: &[&str], series: bool| {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        names_of_others(&names, imdb, series)
    };
    // The first is called in Italy as the fourth is everywhere.
    let fast = ["Fast and Furious", "The Fast & Furious"];
    assert_eq!(of("tt0232500", &fast, false), fast);
    assert_eq!(of("tt1013752", &fast, false), fast);
    // A remake is another film, and an Italian name counts as well.
    let lions = ["The Lion King", "Il re leone"];
    assert_eq!(of("tt6105098", &lions, false), lions);
    assert_eq!(of("tt0110357", &lions, false), lions);
    // One that few know of takes nothing from Benigni's.
    assert_eq!(
        of(
            "tt0118799",
            &["Life Is Beautiful", "La vita è bella"],
            false
        ),
        [""; 0]
    );
    // Films and series do not take each other's.
    assert_eq!(of("tt14915608", &["Castlevania"], true), ["Castlevania"]);
    assert_eq!(of("tt14915608", &["Castlevania"], false), [""; 0]);
    assert_eq!(of("tt0903747", &["Breaking Bad", "BrBa"], true), [""; 0]);
}

#[test]
fn a_few_letters_find_the_film_everyone_means() {
    for (typed, wanted) in [
        ("god", "The Godfather"),
        ("padri", "The Godfather"),
        ("il padrino", "The Godfather"),
        ("mamma ho perso", "Home Alone"),
        ("la vita e bella", "Life Is Beautiful"),
        ("incep", "Inception"),
        ("spiderman no way", "Spider-Man: No Way Home"),
        ("breaking b", "Breaking Bad"),
        ("tre uomini e una g", "Three Men and a Leg"),
        ("gomorra", "Gomorrah"),
    ] {
        let hits = hits(typed);
        assert!(
            hits.iter().take(5).any(|n| n.starts_with(wanted)),
            "{typed}: {:?}",
            &hits[..hits.len().min(8)]
        );
    }
}

#[test]
fn people_are_found_with_what_they_do() {
    let s = found("sorrentino");
    assert_eq!(s.people[0].name(), "Paolo Sorrentino");
    assert!(s.person_first && s.people[0].role().mostly_directs());
    let d = found("leonardo dic");
    assert_eq!(d.people[0].name(), "Leonardo DiCaprio");
    assert!(d.person_first);
    assert_eq!(d.people[0].role(), Role::Actor { woman: false });
    assert_eq!(people("sophia loren")[0], "Sophia Loren");
    assert_eq!(
        found("sophia loren").people[0].role(),
        Role::Actor { woman: true }
    );
    // A film's name is no search for a person.
    assert!(!found("the godfather").person_first);
    assert!(!found("matrix").person_first);
}

#[test]
fn a_slip_of_the_finger_is_read_as_what_was_meant() {
    let f = found("leonrado dicaprio");
    assert_eq!(f.people[0].name(), "Leonardo DiCaprio");
    assert_eq!(f.read_as.as_deref(), Some("leonardo dicaprio"));
    assert_eq!(found("leonardo dicaprio").read_as, None);
    assert_eq!(found("xqzwkj").read_as, None);
    // Written as it sounds, joined, parted, or with a little word too many.
    for (typed, wanted) in [
        ("sofia loren", "Sophia Loren"),
        ("jonny depp", "Johnny Depp"),
        ("di caprio", "Leonardo DiCaprio"),
        ("deniro", "Robert De Niro"),
        ("leo di caprio", "Leonardo DiCaprio"),
        ("clint istwood", "Clint Eastwood"),
        ("arnold svarzeneger", "Arnold Schwarzenegger"),
    ] {
        assert_eq!(people(typed).first(), Some(&wanted), "{typed}");
    }
    for (typed, wanted) in [
        ("harry poter", "Harry Potter"),
        ("forest gump", "Forrest Gump"),
        ("jon wick", "John Wick"),
        ("xmen", "X-Men"),
        ("dune parte 2", "Dune: Part Two"),
        ("scemo e piu scemo", "Dumb and Dumber"),
        ("squid geim", "Squid Game"),
        ("nemo", "Finding Nemo"),
    ] {
        let first = hits(typed);
        assert!(
            first.first().is_some_and(|n| n.starts_with(wanted)),
            "{typed}: {:?}",
            &first[..first.len().min(4)]
        );
    }
}

#[test]
fn a_persons_films_are_theirs() {
    let p = person_named("Paolo Sorrentino").unwrap();
    let (directed, _) = p.work();
    let directed = names(&directed);
    for film in ["The Great Beauty", "Il Divo", "The Hand of God"] {
        assert!(directed.contains(&film), "{film}: {directed:?}");
    }
    let (_, acted) = person_named("Al Pacino").unwrap().work();
    assert_eq!(names(&acted)[0], "The Godfather");
}

#[test]
fn a_part_among_the_leads_comes_before_a_moment_on_the_screen() {
    let first = |who: &str, n: usize| {
        let (_, acted) = person_named(who).unwrap().work();
        let mut names = names(&acted);
        names.truncate(n);
        names
    };
    // She is on for a minute in Twin Peaks, and is what Malèna is about.
    let bellucci = first("Monica Bellucci", 8);
    assert!(bellucci.contains(&"Malèna"), "{bellucci:?}");
    assert!(!bellucci.contains(&"Twin Peaks"), "{bellucci:?}");
    let loren = first("Sophia Loren", 8);
    assert!(
        loren.contains(&"Two Women") && !loren.contains(&"Quo Vadis"),
        "{loren:?}"
    );
}

#[test]
fn italy_has_its_series_and_its_comedians() {
    TEST_LANG.set(Some(Lang::Italian));
    for (typed, wanted) in [
        ("mare fuori", "The Sea Beyond"),
        ("un posto al sole", "Un posto al sole"),
        ("boris", "Boris"),
    ] {
        assert!(
            hits(typed).iter().take(3).any(|n| *n == wanted),
            "{typed}: {:?}",
            hits(typed)
        );
    }
    assert_eq!(people("checco zalone")[0], "Checco Zalone");
    // By the name he was born with, too.
    assert_eq!(people("luca medici")[0], "Checco Zalone");
    let page = browse::asked("ficarra e picone", true, false).unwrap();
    assert_eq!(page.people().len(), 2, "{}", page.name);
    assert!(page.best().len() >= 5);
    // An American film with Italian spoken in it is not from Italy.
    let a = atlas();
    let godfather = a.by_imdb(68_646).unwrap();
    assert!(!a.made_in(godfather, a.country_mark("Italy")));
    TEST_LANG.set(None);
}

#[test]
fn a_genres_page_has_what_is_of_that_genre() {
    let shelf = |asks: &str| names(&browse::asked(asks, true, false).unwrap().best());
    let comedies = shelf("commedia");
    assert!(comedies.contains(&"Home Alone"), "{comedies:?}");
    for not in ["Breaking Bad", "Pulp Fiction", "The Simpsons"] {
        assert!(!comedies.contains(&not), "{not}: {comedies:?}");
    }
    let christmas = shelf("film di natale");
    assert_eq!(christmas[0], "Home Alone", "{christmas:?}");
    assert!(!christmas[..12].contains(&"Rocky"), "{christmas:?}");
    assert!(!shelf("documentari").contains(&"Once Upon a Time in America"));
}

#[test]
fn an_italian_comedy_is_italian_and_a_comedy() {
    TEST_LANG.set(Some(Lang::Italian));
    let theme = themes().next().unwrap();
    assert_eq!(crate::lang::say(theme.name), "Commedia italiana");
    let shelves = theme.browse().shelves(2026);
    let best = names(&shelves[0].1);
    assert_eq!(best.len(), 40);
    let a = atlas();
    let italy = a.country_mark("Italy");
    assert!(shelves
        .iter()
        .flat_map(|s| &s.1)
        .all(|t| a.made_in(*t, italy)));
    for film in ["My Friends", "Fantozzi", "Quo vado?"] {
        assert!(best.contains(&film), "{film}: {best:?}");
    }
    // As much a drama: not among the first, but there.
    let there = |film: &str| shelves.iter().any(|s| names(&s.1).contains(&film));
    assert!(there("Life Is Beautiful"));
    // In English it is still there, further down.
    TEST_LANG.set(Some(Lang::English));
    assert_eq!(themes().next().unwrap().name, "Action");
    assert!(themes().any(|t| t.name == "Italian comedy"));
    TEST_LANG.set(None);
}

#[test]
fn every_tile_has_films_and_a_picture() {
    for theme in themes() {
        let shelves = theme.browse().shelves(2026);
        assert!(!shelves.is_empty(), "{}", theme.name);
        assert!(
            shelves[0].1.len() >= 20,
            "{}: {}",
            theme.name,
            shelves[0].1.len()
        );
        assert!(imdb_number(theme.picture).is_some(), "{}", theme.name);
        assert!(shelves
            .iter()
            .all(|(name, t)| !name.is_empty() && !t.is_empty()));
        // Nothing meant to be found by its name only.
        assert!(shelves
            .iter()
            .flat_map(|s| &s.1)
            .all(|t| !atlas().is(*t, HIDDEN)));
    }
}

#[test]
fn words_that_name_a_genre_are_a_genre() {
    let a = atlas();
    // The very page of the tile, by its name.
    let italian = browse::asked("commedia italiana", true, false).unwrap();
    assert_eq!(italian, italian.theme().unwrap().browse());
    assert_eq!(italian.name, "Italian comedy");
    let eighties = browse::asked("commedie italiane anni 80", true, false).unwrap();
    let films = &eighties.shelves(2026)[0].1;
    assert!(films.iter().all(|t| (1980..1990).contains(&a.year_of(*t))));
    for asks in [
        "film d'amore",
        "film d'azione",
        "commedia all'italiana",
        "comedia italiana",
        "nuovi film",
        "serie tv",
        "anime",
        "film sui vampiri",
        "film horror",
        "thriller coreani",
        "french comedies",
        "sci-fi movies",
        "serie crime italiane",
        "commedia anni ottanta",
        "80s action movies",
        "western",
        "guerra mondiale",
        "film di mafia",
        "viaggi nel tempo",
        "film anni 90",
        "film 1994",
    ] {
        assert!(browse::asked(asks, true, false).is_some(), "{asks}");
        assert!(
            browse::asked(asks, true, false).unwrap().best().len() >= 5,
            "{asks}"
        );
    }
    let page = |asks: &str| browse::asked(asks, true, false).unwrap().name;
    assert_eq!(
        page("thriller coreani anni 2000"),
        "Thriller · South Korea · the 2000s"
    );
    assert_eq!(page("anni 80"), "The 80s");
    assert_eq!(page("serie crime italiane"), "Crime · Italy · Series");
    // Titles, not genres.
    for title in ["1917", "the godfather", "italian job", "parasite"] {
        assert!(browse::asked(title, true, false).is_none(), "{title}");
    }
}

#[test]
fn typing_a_genre_offers_its_tiles() {
    TEST_LANG.set(Some(Lang::Italian));
    let tiles: Vec<&str> = themes_for("comm")
        .iter()
        .map(|t| crate::lang::say(t.name))
        .collect();
    assert_eq!(tiles[..2], ["Commedia italiana", "Commedia"]);
    assert!(themes_for("mafia")
        .iter()
        .any(|t| t.name == "Gangsters and mafia"));
    assert!(themes_for("co").is_empty(), "two letters are not enough");
    TEST_LANG.set(None);
}

#[test]
fn what_a_film_is_like_respects_the_film() {
    let film = |id: &str| {
        Media::from_json(
            &json!({"id": id, "type": "movie"}),
            "https://example.invalid",
        )
        .unwrap()
    };
    let near = |id: &str| -> Vec<String> {
        like(&film(id), &Clues::default())
            .into_iter()
            .map(|m| m.name)
            .collect()
    };
    let godfather = near("tt0068646");
    assert!(godfather.len() >= 12);
    assert!(
        godfather[..3].contains(&"The Godfather Part II".to_owned()),
        "{godfather:?}"
    );
    assert!(
        godfather.contains(&"Goodfellas".to_owned()),
        "{godfather:?}"
    );
    assert!(!godfather.contains(&"The Godfather".to_owned()));
    // An Italian comedy is like Italian comedies.
    let a = atlas();
    let italy = a.country_mark("Italy");
    let t = a.by_imdb(imdb_number("tt0135007").unwrap()).unwrap();
    assert!(a.like(t).filter(|o| a.made_in(*o, italy)).count() >= 10);
}

#[test]
fn a_film_too_new_for_the_index_is_like_its_makers_others() {
    let new = Media::from_json(
        &json!({"id": "tt99999999", "type": "movie", "name": "Another", "releaseInfo": "2027", "genres": ["Drama"]}),
        "https://example.invalid",
    )
    .unwrap();
    let clues = Clues {
        directors: vec!["Paolo Sorrentino".into()],
        cast: vec!["Toni Servillo".into()],
        genres: vec!["Drama".into()],
        country: "Italy, France".into(),
    };
    let near: Vec<String> = like(&new, &clues).into_iter().map(|m| m.name).collect();
    assert!(
        near[..6].contains(&"The Great Beauty".to_owned()),
        "{near:?}"
    );
}

#[test]
fn an_entry_opens_like_a_catalogs() {
    let t = atlas().by_imdb(imdb_number("tt0903747").unwrap()).unwrap();
    let m = t.media().unwrap();
    assert_eq!(
        (m.id.as_str(), m.kind.as_str(), m.name.as_str()),
        ("tt0903747", "series", "Breaking Bad")
    );
    assert_eq!(m.year, "2008–2013");
    assert_eq!(m.addon_url, crate::backend::CINEMETA);
    assert!(m.genres.contains(&"Crime".to_owned()));
}

#[test]
fn a_title_named_in_full_is_told_from_one_still_being_typed() {
    let a = atlas();
    let named = |typed: &str| found(typed).named.map(|t| a.english(t));
    assert_eq!(named("inception"), Some("Inception"));
    assert_eq!(named("Il Padrino"), Some("The Godfather"));
    assert_eq!(named("incep"), None);
    let t = found("inception").named.unwrap();
    let made: Vec<&str> = t.people().iter().map(|p| p.name()).collect();
    assert_eq!(made[0], "Christopher Nolan", "who directed it first");
    assert!(made.contains(&"Leonardo DiCaprio"));
    assert!(t.like().len() >= ENOUGH);
}

#[test]
fn what_is_not_for_a_shelf_answers_to_its_whole_name_only() {
    let a = atlas();
    let hidden = a.all().filter(|t| a.is(*t, HIDDEN)).count();
    assert!((100..2000).contains(&hidden), "{hidden}");
    // Famous films are not among them, whatever a catalog calls them.
    for film in [
        "tt0032976",
        "tt1431045",
        "tt0053604",
        "tt0299658",
        "tt0083866",
    ] {
        let t = a.by_imdb(imdb_number(film).unwrap()).unwrap();
        assert!(!a.is(t, HIDDEN), "{}", a.english(t));
    }
    for t in a.all().filter(|t| a.is(*t, HIDDEN)).take(40) {
        assert!(a.like(t).next().is_none(), "{}", a.english(t));
        assert!(a.all().take(3000).all(|o| a.like(o).all(|l| l != t)));
    }
    // Some are not there at all.
    assert!(a.all().all(|t| !left_out(a.imdb.u32(t.0.into()))));
}

#[test]
fn the_people_to_meet_are_the_viewers_own_first() {
    let film = |id: &str| json!({"id": id, "type": "movie", "name": id});
    let kept: Vec<std::sync::Arc<Media>> = ["tt2358891", "tt3312830", "tt10837582"]
        .into_iter()
        .map(|id| Media::from_json(&film(id), "x").unwrap().into())
        .collect();
    let met = faces(&kept, 20);
    assert_eq!(met.len(), 20);
    assert_eq!(met[0].name(), "Paolo Sorrentino");
    assert!(met.iter().all(|p| p.portrait(330).is_some()));
    // With nothing kept, the ones everybody knows; each once.
    let met = faces(&[], 20);
    assert_eq!(met.len(), 20);
    let mut once = met.clone();
    once.sort();
    once.dedup();
    assert_eq!(once.len(), 20);
}

/// Regression: words of titles were taken for misspelt genres, and a genre's films stood before
/// what was asked for.
#[test]
fn words_that_names_have_are_no_slips() {
    for title in [
        "animali fantastici",
        "la ragazza",
        "le ragazze",
        "il bambino",
        "fatale",
        "hollywood movies",
        "riders",
        "nazione",
    ] {
        assert!(browse::asked(title, false, false).is_none(), "{title}");
    }
    for slip in ["comedia italiana", "trhiller", "fantascienca"] {
        assert!(browse::asked(slip, true, false).is_some(), "{slip}");
    }
    assert!(
        browse::asked("comedia italiana", true, true).is_none(),
        "a title's own words"
    );
}

/// Regression: "fratelli Marx" were Groucho, Groucho, Groucho, Harpo, Chico, Harpo and Chico.
#[test]
fn brothers_are_there_once_each() {
    for (words, all) in [
        (
            "fratelli marx",
            &["Groucho Marx", "Harpo Marx", "Chico Marx"][..],
        ),
        ("fratelli affleck", &["Ben Affleck", "Casey Affleck"]),
        ("fratelli coen", &["Joel Coen", "Ethan Coen"]),
        ("russo brothers", &[]),
    ] {
        let who: Vec<_> = who::together(words).iter().map(|p| p.name()).collect();
        let once: std::collections::HashSet<_> = who.iter().collect();
        assert_eq!(once.len(), who.len(), "{words}: {who:?}");
        if !who.is_empty() {
            assert!(all.iter().all(|n| who.contains(n)), "{words}: {who:?}");
        }
    }
}

/// Regression: a film's maker was looked up by name alone, and the actor who died in 1980 had
/// directed "12 Years a Slave".
#[test]
fn a_films_people_are_its_own() {
    let film = |id: &str| {
        let raw = json!({"id": id, "type": "movie", "name": id});
        Media::from_json(&raw, "x").unwrap()
    };
    let born = |id: &str, name: &str| person_of(&film(id), name).unwrap().born();
    assert_eq!(born("tt2024544", "Steve McQueen"), Some(1969));
    assert_eq!(born("tt0062765", "Steve McQueen"), Some(1930));
    assert_eq!(person_named("Steve McQueen").unwrap().born(), Some(1930));
}

#[test]
fn a_role_is_what_the_credits_say_it_is() {
    for p in (0..atlas().people as u16).step_by(97).map(Person) {
        let (directed, acted) = p.work();
        let both = p.is(ACTS) && p.is(DIRECTS);
        let woman = p.is(WOMAN);
        let wanted = match both {
            true if directed.len() * 2 >= acted.len() => Role::DirectorActor { woman },
            true => Role::ActorDirector { woman },
            false if p.is(DIRECTS) => Role::Director,
            false => Role::Actor { woman },
        };
        assert_eq!(p.role(), wanted, "{}", p.name());
    }
}

#[test]
fn a_number_is_the_same_in_figures() {
    for (typed, name) in [
        ("7 samurai", "Seven Samurai"),
        ("7 spose per 7 fratelli", "Seven Brides for Seven Brothers"),
        ("sevn", "Seven"),
        ("se7en", "Seven"),
    ] {
        assert!(
            hits(typed).iter().take(8).any(|n| *n == name),
            "{typed}: {:?}",
            hits(typed)
        );
    }
}

/// Regression: what came out between 2020 and three years ago was on no shelf of a genre's page.
#[test]
fn every_decade_has_its_shelf() {
    let theme = themes().find(|t| t.name == "Sci-Fi").unwrap();
    let shelves = theme.browse().shelves(2026);
    let there = |imdb: u32| {
        let t = atlas().by_imdb(imdb).unwrap();
        shelves.iter().any(|(_, titles)| titles.contains(&t))
    };
    assert!(there(6723592) && there(10872600), "Tenet and No Way Home");
}

/// Regression: words overtaken by others went on being worked out to their end.
#[test]
fn what_nobody_waits_for_is_given_up() {
    let looked = find::Looked::at("una frase che non vuol dire niente");
    assert!(looked.forgiving(&|| false).is_none());
}
