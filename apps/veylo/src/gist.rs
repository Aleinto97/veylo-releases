//! What a title, a mood or typed words are about: 256 numbers that point the same way for what is
//! alike. They come from Veylo's own small model (`crates/gist`; `tools/gist` tells how it was
//! made), which is inside the app. A title of the index is looked up by its IMDb number; all else
//! is read here, in English or Italian, in microseconds: nothing is asked of a network, kept on
//! disk or waited for.
use crate::{
    backend::{imdb_number, Media},
    picks_metadata::clean,
    picks_rules as rules,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::sync::{Arc, LazyLock};
pub use veylo_gist::near;
use veylo_gist::{unit, Gist, Row, Space, D};

static FILE: &[u8] = include_bytes!("../assets/gist.bin");
static GIST: LazyLock<Gist<'static>> = LazyLock::new(|| Gist::open(FILE).unwrap_or_default());

/// Shared: a title's goes along with every copy of the taste.
pub type Vector = Arc<Row>;

/// Which model these numbers are of: beside another one's they say nothing.
pub fn version() -> u32 {
    static PRINT: LazyLock<u32> = LazyLock::new(|| GIST.print());
    *PRINT
}
/// The directions titles differ along the most.
pub fn space() -> &'static Space {
    static SPACE: LazyLock<Space> = LazyLock::new(|| GIST.space());
    &SPACE
}

/// What the title with this IMDb id is about, when the index has it: made from all that is known
/// of it, and better than what a few sentences say.
pub fn of_id(imdb: &str) -> Option<Vector> {
    GIST.title(imdb_number(imdb)?).map(Arc::new)
}
/// What a title is about: as the index has it, else by its name and what its catalog tells of it.
/// (No genres: they count by themselves in the taste.)
pub fn of(m: &Media) -> Option<Vector> {
    rules::imdb(m).and_then(|id| of_id(&id)).or_else(|| {
        let told = clean(&m.description, 4000);
        // A name alone says as often as not something else.
        (told.chars().count() >= 30)
            .then(|| read(&format!("{}. {told}", clean(&m.name, 256))))
            .flatten()
    })
}
/// What a text is about; `None` when the model knows none of its words.
pub fn read(text: &str) -> Option<Vector> {
    GIST.read(text).map(Arc::new)
}
/// A title as it differs from the others: words are compared with this.
pub fn apart(title: &Row) -> Row {
    veylo_gist::apart(title, &space().mean)
}
/// What the title with this IMDb id is about as it differs from the others, and a bit of what
/// `more` says: "like Arrival, but funny".
pub fn like(imdb: &str, more: &str) -> Option<Vector> {
    let mut row = apart(&*of_id(imdb)?);
    if let Some(more) = read(more) {
        row.iter_mut()
            .zip(more.iter())
            .for_each(|(x, m)| *x += 0.8 * m);
        unit(&mut row);
    }
    Some(Arc::new(row))
}
/// Every title of the index, by its IMDb number, and how near it is to `words`: a text that was
/// read, or a title as it differs from the others.
pub fn nearness(words: &Row) -> impl Iterator<Item = (u32, f32)> + '_ {
    GIST.nearness(words, &space().mean)
}

/// How much titles are like `one`: by what they are about, and a little by the genres they share.
/// Of two chance titles hardly any are above [`ALIKE`].
pub fn likeness(one: &Media) -> impl Fn(&Media) -> f32 + '_ {
    let own = of(one).map(|row| apart(&row));
    move |m| {
        let both = own.as_ref().zip(of(m));
        let about = both.map_or(0., |(own, row)| near(own, &apart(&row)));
        let shared = m.genres.iter().filter(|g| one.genres.contains(g));
        about + 0.06 * shared.count() as f32
    }
}
pub const ALIKE: f32 = 0.25;

/// As a text of 684 letters: 16 bits a number, far finer than anything a ranking tells apart.
pub fn pack(row: &Row) -> String {
    let bytes = row
        .iter()
        .flat_map(|x| ((x.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes());
    STANDARD.encode(bytes.collect::<Vec<u8>>())
}
pub fn unpack(text: &str) -> Option<Vector> {
    let bytes = STANDARD.decode(text).ok()?;
    if bytes.len() != D * 2 {
        return None;
    }
    let mut row = [0f32; D];
    for (x, b) in row.iter_mut().zip(bytes.chunks_exact(2)) {
        *x = f32::from(i16::from_le_bytes([b[0], b[1]]));
    }
    unit(&mut row).then(|| Arc::new(row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn title(id: &str, name: &str, description: &str) -> Media {
        let raw = json!({"id": id, "type": "movie", "name": name, "description": description});
        Media::from_json(&raw, "fixture").unwrap()
    }

    #[test]
    fn the_file_is_read_whole() {
        let (words, titles) = GIST.len();
        assert!(words >= 40_000 && titles >= 30_000, "{words} {titles}");
        let space = space();
        assert_eq!((space.along.len(), space.mean.len()), (96, D));
        assert!(space.spread.iter().all(|s| s.is_finite() && *s > 0.01));
        // Nearly every title of the index (`atlas.rs`) is in it.
        let known = |id: &&str| of_id(id).is_some();
        let some = [
            "tt0111161",
            "tt0068646",
            "tt0903747",
            "tt0118799",
            "tt8579674",
            "tt2543164",
        ];
        assert_eq!(some.iter().filter(|id| known(id)).count(), some.len());
    }

    #[test]
    fn a_title_of_the_index_needs_no_text_and_any_other_does() {
        let by_id = of(&title("tt0114369", "Se7en", "")).unwrap();
        assert_eq!(of(&title("tt0114369:1:2", "Whatever", "")), Some(by_id));
        assert_eq!(of(&title("kitsu:1", "Se7en", "Too short.")), None);
        let story = "<p>Two detectives hunt a serial killer &amp; his seven deadly sins.</p>";
        let read = of(&title("kitsu:1", "Unlisted", story)).unwrap();
        let far = |id: &str| near(&apart(&of_id(id).unwrap()), &read[..]);
        assert!(far("tt0114369") > far("tt0125439") + 0.3);
    }

    #[test]
    fn what_is_like_a_title_is_about_the_same() {
        let genres = |m: Media, all: &[&str]| Media {
            genres: all.iter().map(|g| (*g).to_owned()).collect(),
            ..m
        };
        let seven = genres(title("tt0114369", "Se7en", ""), &["Crime", "Drama"]);
        let zodiac = genres(title("tt0443706", "Zodiac", ""), &["Crime", "Drama"]);
        // Of the very same genres, and another film altogether.
        let green = genres(
            title("tt0120689", "The Green Mile", ""),
            &["Crime", "Drama"],
        );
        let like = likeness(&seven);
        assert!(like(&zodiac) > ALIKE && like(&zodiac) > like(&green) + 0.1);
        // Where nothing is told of one, the genres decide.
        let blank = genres(title("own:1", "Blank", ""), &["Crime"]);
        assert!((like(&blank) - 0.06).abs() < 1e-6);
    }

    #[test]
    fn both_languages_say_the_same() {
        for (english, italian) in [
            (
                "a bank robbery goes wrong",
                "una rapina in banca finisce male",
            ),
            ("aliens invade the earth", "gli alieni invadono la terra"),
            ("a wedding in the countryside", "un matrimonio in campagna"),
            ("ghosts in an old house", "fantasmi in una vecchia casa"),
        ] {
            let (a, b) = (read(english).unwrap(), read(italian).unwrap());
            assert!(
                near(&a[..], &b[..]) > 0.5,
                "{english}: {}",
                near(&a[..], &b[..])
            );
        }
        assert_eq!(read("Xyzzyq"), None);
    }

    #[test]
    fn a_row_is_written_down_and_read_again() {
        let row = read("a bank robbery goes wrong").unwrap();
        let back = unpack(&pack(&row)).unwrap();
        assert!(near(&row[..], &back[..]) > 0.99999);
        for bad in ["AAAA", "not base64!", ""] {
            assert_eq!(unpack(bad), None);
        }
        assert_eq!(unpack(&STANDARD.encode([0; D * 2])), None, "no length");
    }
}
