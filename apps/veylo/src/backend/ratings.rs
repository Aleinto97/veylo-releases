//! Which of the numbers that call themselves IMDb's is the right one.
//!
//! Held against IMDb's own file of the day on 326 titles (2026-12-26). For a title that has been
//! out for a while they are all close: Cinemeta's is 0.01 away on average, ElfHosted's as much, and
//! so is BetterPosters', but for some of the most famous (9.5 for the 9.2 of Game of Thrones). For
//! one of the last months Cinemeta often has none, ElfHosted's is the one of its first days (0.43
//! away on average, 1.8 at worst) and BetterPosters' is the day's (0.05).
use super::*;

/// A title's rating goes on changing for this long after it came out.
const NEW_DAYS: i64 = 300;

/// Whether a title is so new that only today's rating is right. `released` is its date, when that
/// is known ("2026-12-11T00:00:00.000Z").
fn new_on(released: &str, year: Option<i32>, now: i64) -> bool {
    let (y, m, d, _) = civil(now - NEW_DAYS * 86_400);
    match released.get(..10).filter(|r| r.as_bytes()[4] == b'-') {
        Some(date) => date >= format!("{y:04}-{m:02}-{d:02}").as_str(),
        None => year.is_some_and(|year| i64::from(year) >= y),
    }
}
pub(super) fn is_new(m: &Media) -> bool {
    let released = m.raw["released"].as_str().unwrap_or_default();
    new_on(released, m.first_year(), now_secs())
}
/// The same of a title's details.
pub(super) fn details_new(meta: &Value) -> bool {
    let year = s(meta, "releaseInfo");
    let year = year.get(..4).and_then(|y| y.parse().ok());
    new_on(&s(meta, "released"), year, now_secs())
}

/// The rating as a title's details or a catalog's entry give it.
pub(super) fn told(meta: &Value) -> Option<String> {
    let real = |r: &String| r.parse::<f32>().is_ok_and(|v| v > 0. && v <= 10.);
    Some(s(meta, "imdbRating")).filter(real)
}
/// The right one of those that are known. `listed` is what the catalog said, which for a title kept
/// in the library may be long ago.
pub(super) fn right(
    new: bool,
    listed: Option<String>,
    better_posters: Option<String>,
    elfhosted: Option<String>,
) -> Option<String> {
    if new {
        better_posters.or(listed).or(elfhosted)
    } else {
        elfhosted.or(listed).or(better_posters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_title_is_one_whose_rating_still_changes() {
        // 26 December 2026.
        let now = 1_798_243_200;
        assert_eq!(civil(now).0, 2026);
        assert!(new_on("2026-12-11T00:00:00.000Z", Some(2026), now));
        assert!(!new_on("2026-01-15T00:00:00.000Z", Some(2026), now));
        assert!(new_on("2027-02-01", None, now), "not out yet");
        assert!(!new_on("2011-04-17T00:00:00.000Z", Some(2011), now));
        // Without a date the year has to do, also in the first months of the next one.
        assert!(new_on("", Some(2026), now) && !new_on("", Some(2025), now));
        assert!(new_on("", Some(2026), now + 100 * 86_400));
        assert!(!new_on("", None, now) && !new_on("TBA", None, now));
        assert!(!new_on("2011–2019", Some(2011), now), "a span is no date");
    }

    #[test]
    fn each_source_is_believed_where_it_is_right() {
        let r = |v: &str| Some(v.to_owned());
        assert_eq!(right(true, r("5.8"), r("5.7"), r("6.2")), r("5.7"));
        assert_eq!(right(false, None, r("9.5"), r("9.2")), r("9.2"));
        assert_eq!(right(true, None, None, r("6.2")), r("6.2"));
        assert_eq!(right(false, r("8.0"), r("7.8"), None), r("8.0"));
        assert_eq!(right(false, None, None, None), None);
        assert_eq!(told(&json!({"imdbRating": "0.0"})), None);
        assert_eq!(told(&json!({"imdbRating": "N/A"})), None);
        assert_eq!(told(&json!({"imdbRating": "7.8"})), r("7.8"));
    }
}
