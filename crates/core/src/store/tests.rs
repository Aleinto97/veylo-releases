//! The store against a plain model of it: opened again and again, cut, torn, damaged, killed.
use super::*;
use crate::tests::Data;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

/// Numbers nobody would guess, the same each time.
pub(crate) struct Dice(pub u64);
impl Dice {
    pub fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d);
        self.0 = self.0.wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) as usize % most
    }
    fn text(&mut self, most: usize) -> String {
        let (long, from) = (self.below(most + 1) / 4, self.below(1000));
        let letter = |i: usize| ['é', 'a', ' ', '"', 'z'][(from + i * i / 3) % 5];
        (0..long).map(letter).collect()
    }
    fn at(&mut self) -> Option<i64> {
        (self.below(3) > 0).then(|| 1_700_000_000 + self.below(100_000) as i64)
    }
}

/// Some rows of a small world change.
fn some_change(change: &mut Change, dice: &mut Dice) {
    for _ in 0..=dice.below(5) {
        let key = format!("title {}", dice.below(8));
        let id = format!("video {}", dice.below(5));
        let number = dice.below(1 << 30) as i64;
        match dice.below(16) {
            0 => {
                change.remove_title(&key);
                change.forget(&key, number);
            }
            1..=4 => {
                let title = Title {
                    kind: "movie".into(),
                    id: key.clone(),
                    addon: dice.text(40),
                    saved: dice.below(2) == 0,
                    liked: dice.below(3) as i64 - 1,
                    position: number - (1 << 29),
                    video: (dice.below(2) == 0).then(|| id.clone()),
                    updated: number,
                    marks_at: dice.at(),
                    sagas: [None, None, Some(dice.text(20))],
                    ..Title::default()
                };
                let most = if dice.below(20) == 0 { 70_000 } else { 900 };
                let (short, rest) = (dice.text(most), dice.text(most));
                let rest = (dice.below(2) == 0).then_some(&*rest);
                change.put_title(&key, title, Some(&short), rest);
            }
            5..=7 => {
                if let Some(title) = change.title(&key) {
                    title.position = number;
                    title.watched = !title.watched;
                    title.place_at = dice.at();
                    title.watched_at = dice.at();
                }
            }
            8..=10 => {
                let video = Video {
                    position: number,
                    duration: i64::MAX - number,
                    watched: dice.below(2) == 0,
                    mark_at: dice.at(),
                    place_at: dice.at(),
                    ..Video::default()
                };
                change.put_video(&key, &id, video);
            }
            11 => change.remove_videos(&key, |video| video.position % 2 == 0),
            12 => {
                let url = format!("https://{}.test/manifest.json", dice.below(4));
                if dice.below(3) == 0 {
                    change.remove_addon(&url);
                } else {
                    let addon = Installed {
                        manifest: dice.text(600),
                        allow_http: dice.below(2) == 0,
                        generation: dice.text(32),
                        order: number,
                    };
                    change.put_addon(&url, addon);
                }
            }
            13 | 14 => {
                let key = format!("answer {}", dice.below(6));
                if dice.below(3) == 0 {
                    change.remove_answer(&key);
                } else {
                    let body = dice.text(5000);
                    change.put_answer(&key, &body, number, -number);
                }
            }
            _ => {
                change.clear(&key, number);
                change.set_origin(Some(dice.text(50)));
            }
        }
    }
}
/// The same as it is written: one change, all of it made.
fn change_some(store: &mut Store, dice: &mut Dice) {
    let mut change = store.change();
    some_change(&mut change, dice);
    change.commit().unwrap();
}

/// All that a store has with its long texts, and not where in the file they stand.
#[derive(Clone, Debug, Default, PartialEq)]
struct Told {
    tables: Tables,
    details: BTreeMap<String, (Option<String>, Option<String>)>,
    answers: BTreeMap<String, Option<String>>,
}
fn told(store: &Store) -> Told {
    let mut told = Told {
        tables: store.tables().clone(),
        ..Told::default()
    };
    let read = |text: Option<Text>| text.map(|text| store.read(&text).unwrap());
    for (key, title) in &mut told.tables.titles {
        let Details { short, rest } = std::mem::take(&mut title.details);
        told.details.insert(key.clone(), (read(short), read(rest)));
    }
    for (key, answer) in &mut told.tables.answers {
        let body = std::mem::take(&mut answer.body);
        told.answers.insert(key.clone(), store.read(&body).ok());
    }
    told
}

fn open_in(folder: &Path) -> Store {
    let begin = |store: &mut Store| {
        let mut change = store.change();
        change.set_origin(Some("begun".into()));
        change.commit()
    };
    Store::open(folder, begin).unwrap()
}
fn open(data: &Data) -> Store {
    open_in(&data.0)
}
fn file(data: &Data) -> PathBuf {
    data.0.join(NAME)
}
fn put_asides(data: &Data) -> usize {
    named(&data.0, "core.damaged-").len()
}

#[test]
fn what_was_changed_is_there_when_it_is_opened_again() {
    let (data, mut dice) = (Data::new(), Dice(1));
    let mut store = open(&data);
    for round in 0..rounds(250) {
        let before = told(&store);
        // What is not committed was never made.
        some_change(&mut store.change(), &mut dice);
        assert_eq!(told(&store), before, "{round}");
        change_some(&mut store, &mut dice);
        assert_eq!(store.as_written().unwrap(), *store.tables(), "{round}");
        if dice.below(10) == 0 {
            let now = (store.tables().clone(), told(&store));
            drop(store);
            store = open(&data);
            assert_eq!((store.tables().clone(), told(&store)), now, "{round}");
        }
    }
    assert!(store.tables().titles.len() > 3 && store.tables().videos.len() > 3);
    assert_eq!(put_asides(&data), 0);
}

/// The same work, and what the store was after each change, by how long its file was then.
fn story(changes: usize, seed: u64) -> (Data, Vec<u8>, Vec<(usize, Told)>) {
    let (data, mut dice) = (Data::new(), Dice(seed));
    let mut store = open(&data);
    let mut states = vec![(store.log.long() as usize, told(&store))];
    while states.len() <= changes {
        change_some(&mut store, &mut dice);
        states.push((store.log.long() as usize, told(&store)));
    }
    drop(store);
    let all = std::fs::read(file(&data)).unwrap();
    assert_eq!(all.len(), states[changes].0);
    (data, all, states)
}

#[test]
fn a_file_that_was_cut_has_every_change_before_the_cut() {
    let (data, all, states) = story(60, 2);
    let mut dice = Dice(3);
    for round in 0..rounds(150) {
        // (Near where a piece ends more often than anywhere.)
        let cut = match round % 3 {
            0 => dice.below(all.len() + 1),
            _ => (states[dice.below(states.len())].0 + dice.below(80)).saturating_sub(40),
        };
        let cut = cut.min(all.len());
        std::fs::write(file(&data), &all[..cut]).unwrap();
        let mut store = open(&data);
        let last = states.iter().rfind(|(end, _)| *end <= cut);
        let right = last.map(|(_, told)| told.clone());
        // (Without its first piece it is none, and is begun again.)
        let right = right.unwrap_or_else(|| states[0].1.clone());
        assert_eq!(told(&store), right, "cut at {cut}");
        // And it goes on from there.
        change_some(&mut store, &mut dice);
        let now = told(&store);
        drop(store);
        assert_eq!(told(&open(&data)), now, "cut at {cut}");
        for (_, path) in named(&data.0, "core.damaged-") {
            assert!(cut < states[0].0);
            std::fs::remove_file(path).unwrap();
        }
    }
}

/// Every row is as it was at one of these moments, and its long texts are, too.
fn is_of(now: &Told, states: &[(usize, Told)], what: &str) {
    fn all<V: PartialEq + std::fmt::Debug>(
        now: &BTreeMap<String, V>,
        states: &[(usize, Told)],
        of: impl Fn(&Told) -> &BTreeMap<String, V>,
        what: &str,
    ) {
        let keys = states.iter().flat_map(|(_, state)| of(state).keys());
        for key in keys.chain(now.keys()).collect::<BTreeSet<_>>() {
            let one = states
                .iter()
                .any(|(_, state)| of(state).get(key) == now.get(key));
            assert!(one, "{what}: {key} is {:?}", now.get(key));
        }
    }
    all(&now.tables.addons, states, |t| &t.tables.addons, what);
    all(&now.tables.titles, states, |t| &t.tables.titles, what);
    let videos = states
        .iter()
        .flat_map(|(_, state)| &state.tables.videos)
        .chain(&now.tables.videos);
    let videos = videos.flat_map(|(title, videos)| videos.keys().map(move |id| (title, id)));
    for (title, id) in videos.collect::<BTreeSet<_>>() {
        let is = now.tables.video(title, id);
        let one = states
            .iter()
            .any(|(_, state)| state.tables.video(title, id) == is);
        assert!(one, "{what}: {id} of {title} is {is:?}");
    }
    all(&now.tables.forgotten, states, |t| &t.tables.forgotten, what);
    all(&now.tables.cleared, states, |t| &t.tables.cleared, what);
    let none = (None, None);
    for (key, details) in &now.details {
        // (Those of a title that was new may be lost with the power.)
        let mut known = states.iter().map(|(_, state)| state.details.get(key));
        assert!(
            known.any(|known| known.unwrap_or(&none) == details),
            "{what}: the details of {key}"
        );
    }
    for (key, body) in &now.answers {
        let mut known = states.iter().map(|(_, state)| state.answers.get(key));
        assert!(known.any(|known| known == Some(body)), "{what}: {key}");
    }
}

/// The power goes: of what came after the last time all was on the disk, any part may be there, and there may be
/// nothing in the place of the rest.
#[test]
fn what_was_on_the_disk_outlives_a_power_cut() {
    let (data, all, states) = story(60, 4);
    let mut dice = Dice(5);
    for round in 0..rounds(120) {
        let settled = dice.below(states.len());
        let block = [512, 4096][dice.below(2)];
        let from = states[settled].0;
        let mut there = all.clone();
        for block in there[from..].chunks_mut(block) {
            match dice.below(4) {
                0 => block.fill(0),
                1 if dice.below(4) == 0 => block.fill(0xa5),
                _ => {}
            }
        }
        if dice.below(2) == 0 {
            there.truncate(from + dice.below(all.len() - from + 1));
        }
        std::fs::write(file(&data), &there).unwrap();
        let store = open(&data);
        let what = format!("round {round}, on the disk up to change {settled}");
        let mut now = told(&store);
        // (Where a piece in the middle is lost, the store before this one is to be looked at again.)
        if put_asides(&data) > 0 {
            now.tables.origin = None;
        }
        is_of(&now, &states[settled..], &what);
        drop(store);
        let again = open(&data);
        let mut again = told(&again);
        if put_asides(&data) > 0 {
            again.tables.origin = None;
        }
        assert_eq!(again, now, "{what}, opened again");
        for (_, path) in named(&data.0, "core.damaged-") {
            std::fs::remove_file(path).unwrap();
        }
    }
}

/// Damage in the middle costs what that change said, and no more; what the file was stays beside the new one.
#[test]
fn damage_in_the_middle_costs_no_more_than_that_change() {
    let (data, all, states) = story(60, 6);
    let last = &states[states.len() - 1].1;
    let mut dice = Dice(7);
    for round in 0..rounds(80) {
        let at = dice.below(all.len());
        let mut there = all.clone();
        there[at] ^= 1 << dice.below(8);
        std::fs::write(file(&data), &there).unwrap();
        let store = open(&data);
        let what = format!("round {round}, damaged at {at}");
        let mut now = told(&store);
        now.tables.origin = last.tables.origin.clone();
        // (Before the first change there was nothing.)
        let mut known = vec![(0, Told::default())];
        known.extend(states.iter().cloned());
        is_of(&now, &known, &what);
        // What the change that was hit did not touch is as it was in the end.
        let hit = states.iter().position(|(end, _)| at < *end).unwrap();
        let (before, after) = (&known[hit].1, &known[hit + 1].1);
        for (key, title) in &last.tables.titles {
            if before.tables.titles.get(key) == after.tables.titles.get(key) {
                assert_eq!(now.tables.titles.get(key), Some(title), "{what}");
            }
            if before.details.get(key) == after.details.get(key) {
                assert_eq!(now.details.get(key), last.details.get(key), "{what}");
            }
        }
        for (key, videos) in &last.tables.videos {
            if before.tables.videos.get(key) == after.tables.videos.get(key) {
                assert_eq!(now.tables.videos.get(key), Some(videos), "{what}");
            }
        }
        for (key, addon) in &last.tables.addons {
            if before.tables.addons.get(key) == after.tables.addons.get(key) {
                assert_eq!(now.tables.addons.get(key), Some(addon), "{what}");
            }
        }
        for (_, path) in named(&data.0, "core.damaged-") {
            assert_eq!(std::fs::read(&path).unwrap(), there, "{what}");
            std::fs::remove_file(path).unwrap();
        }
        // It is whole again.
        let now = told(&store);
        drop(store);
        assert_eq!(told(&open(&data)), now, "{what}");
        assert_eq!(put_asides(&data), 0, "{what}");
    }
}
/// A disk that grows old gives errors for some of its places: what stands around them is there all the same.
#[test]
fn a_place_the_disk_cannot_read_is_damage_and_no_more() {
    let (_data, all, states) = story(60, 15);
    let mut dice = Dice(16);
    for round in 0..rounds(300) {
        let from = dice.below(all.len()) as u64 & !511;
        let gone = from..from + 512 * (1 + dice.below(4) as u64);
        let broken = Place::Broken(all.clone(), gone.clone());
        let (tables, damaged) = log::read_any(&broken).unwrap();
        let mut zeros = all.clone();
        let end = (gone.end as usize).min(all.len());
        zeros[from as usize..end].fill(0);
        let same = log::read_any(&Place::Memory(zeros)).unwrap().0;
        assert!(tables == same && damaged, "round {round}, without {gone:?}");
    }
    let nothing = Place::Broken(all.clone(), 0..all.len() as u64);
    assert!(
        log::read_any(&nothing).is_err(),
        "nobody begins anew for that"
    );
    assert!(states.len() > 1);
}
/// Whatever stands in the file, something is opened, and nothing takes long or more room than there is.
#[test]
fn any_file_can_be_opened() {
    let (data, all, _) = story(12, 8);
    let mut dice = Dice(9);
    for _ in 0..rounds(80) {
        let mut there = all.clone();
        for _ in 0..=dice.below(6) {
            let (from, long) = (dice.below(there.len().max(1)), dice.below(200));
            there.resize(there.len().max(1), 0);
            let to = (from + long).min(there.len());
            match dice.below(5) {
                0 => there.truncate(from),
                1 => there[from..to].fill(dice.below(256) as u8),
                2 => drop(there.splice(from..to, all[..dice.below(300)].iter().copied())),
                3 => drop(there.drain(from..to)),
                _ => there[from] = dice.below(256) as u8,
            }
        }
        std::fs::write(file(&data), &there).unwrap();
        let mut store = open(&data);
        change_some(&mut store, &mut dice);
        drop(store);
        let store = open(&data);
        for text in texts(store.tables()) {
            let _ = store.read(text);
        }
        for (_, path) in named(&data.0, "core.damaged-") {
            std::fs::remove_file(path).unwrap();
        }
    }
}
/// Heads of pieces one after the other, each saying that all the rest is its: looked through once and no more.
#[test]
fn a_file_full_of_heads_takes_no_longer_than_another() {
    let data = Data::new();
    let mut there = std::fs::read({
        drop(open(&data));
        file(&data)
    })
    .unwrap();
    there[20] ^= 1;
    let head: Vec<u8> = [&b"\xf5VyP"[..], &[0xff, 0xff, 0x0f, 0], &[9; 24]].concat();
    there.extend(head.iter().cycle().take(8 << 20));
    std::fs::write(file(&data), &there).unwrap();
    let began = Instant::now();
    drop(open(&data));
    assert!(began.elapsed() < Duration::from_secs(20));
}

/// How often something is tried: many times more by hand (VEYLO_ROUNDS).
pub(crate) fn rounds(few: usize) -> usize {
    let many = std::env::var("VEYLO_ROUNDS");
    many.map_or(few, |many| many.parse().unwrap())
}

#[test]
fn a_store_made_anew_has_all_and_what_changed_meanwhile() {
    let (data, mut dice) = (Data::new(), Dice(10));
    let mut store = open(&data);
    for round in 0..rounds(40) {
        for _ in 0..dice.below(30) {
            change_some(&mut store, &mut dice);
        }
        let new = store.snapshot().unwrap().write().unwrap();
        for _ in 0..dice.below(12) {
            change_some(&mut store, &mut dice);
        }
        let (was, long) = (told(&store), store.log.long());
        store.take(new).unwrap();
        assert_eq!(told(&store), was, "{round}");
        assert_eq!(store.as_written().unwrap(), *store.tables(), "{round}");
        assert!(store.log.long() < long + 200_000);
        if dice.below(3) == 0 {
            drop(store);
            store = open(&data);
            assert_eq!(told(&store), was, "{round}, opened again");
        }
        assert_eq!(named(&data.0, "core.store.").len(), 0);
    }
    // One of another store, or of this one before it was made anew, is not taken.
    let (one, two) = (store.snapshot().unwrap(), store.snapshot().unwrap());
    let (one, two) = (one.write().unwrap(), two.write().unwrap());
    store.take(one).unwrap();
    change_some(&mut store, &mut dice);
    let was = told(&store);
    store.take(two).unwrap();
    assert_eq!(told(&store), was);
    drop(store);
    assert_eq!(told(&open(&data)), was);
    assert_eq!(named(&data.0, "core.store.").len(), 0);
}
#[test]
fn a_store_is_made_anew_when_half_of_it_is_of_no_use() {
    let (data, mut dice) = (Data::new(), Dice(11));
    let mut store = open(&data);
    let title = |store: &mut Store, dice: &mut Dice, key: &str| {
        let mut change = store.change();
        let text: String = (0..1 << 20)
            .map(|_| char::from(97 + dice.below(26) as u8))
            .collect();
        change.put_title(key, Title::default(), Some(&text), None);
        change.commit().unwrap();
    };
    for i in 0..20 {
        title(&mut store, &mut dice, &format!("title {i}"));
        assert!(!store.is_wasteful(), "all of it is of use");
    }
    let mut again = 0;
    while !store.is_wasteful() {
        again += 1;
        title(&mut store, &mut dice, &format!("title {}", again % 4));
        assert!(again < 60);
    }
    assert!(again >= 20, "{again}");
    let was = told(&store);
    let new = store.snapshot().unwrap().write().unwrap();
    store.take(new).unwrap();
    assert_eq!(told(&store), was);
    assert!(store.log.long() < 21 << 20);
    assert!(!store.is_wasteful());
}

#[test]
fn a_store_without_room_shows_what_it_had_and_takes_nothing() {
    let mut dice = Dice(12);
    let mut store = Store::in_memory(|store| {
        (0..40).for_each(|_| change_some(store, &mut dice));
        Ok(())
    })
    .unwrap();
    let was = told(&store);
    assert!(was.tables.titles.len() > 2);
    let mut change = store.change();
    change.put_answer("new", "answer", 1, 2);
    some_change(&mut change, &mut dice);
    let refused = change.commit().unwrap_err();
    assert!(refused.to_string().contains("no room"), "{refused}");
    assert_eq!(told(&store), was);
    let full = veylo_base::error::Error::from(std::io::Error::from(ErrorKind::StorageFull));
    assert!(is_no_room(&full) && !is_no_room(&refused));
}

#[test]
fn a_store_waits_for_whoever_has_it() {
    let data = Data::new();
    let mut first = open(&data);
    change_some(&mut first, &mut Dice(13));
    let was = told(&first);
    let folder = data.0.clone();
    let second = std::thread::spawn(move || Store::open(&folder, |_| unreachable!()).unwrap());
    std::thread::sleep(Duration::from_millis(150));
    assert!(!second.is_finished());
    drop(first);
    assert_eq!(told(&second.join().unwrap()), was);
}

#[test]
fn a_store_of_a_newer_version_stays_as_it_is() {
    let data = Data::new();
    drop(open(&data));
    let mut there = std::fs::read(file(&data)).unwrap();
    (there[12], there[14]) = (there[12] + 1, there[14] - 1);
    std::fs::write(file(&data), &there).unwrap();
    let e = Store::open(&data.0, |_| unreachable!()).err().unwrap();
    assert!(e.to_string().contains("newer version"), "{e}");
    assert_eq!(std::fs::read(file(&data)).unwrap(), there);
}
/// Tables and places that a later version may add are passed over.
#[test]
fn what_a_later_version_adds_is_passed_over() {
    let data = Data::new();
    let mut store = open(&data);
    let mut piece = Piece::default();
    piece.rows.row(200, 7, |row| {
        row.text(0, "what");
        row.number(63, -5);
    });
    piece.rows.row(4, 1, |row| {
        row.text(0, "title");
        row.text(1, "video");
        row.number(2, 77);
        row.text(40, "and more");
        row.maybe(41, Some(9));
    });
    store.log.append(&piece).unwrap();
    drop(store);
    let store = open(&data);
    assert_eq!(store.tables().video("title", "video").unwrap().position, 77);
    assert_eq!(put_asides(&data), 0);
}

const CHILD: &str = "VEYLO_STORE_TO_CHANGE";
/// What the child does, and what the parent does after it: change number `i`, and now and then a file made anew.
fn one_of_many(store: &mut Store, dice: &mut Dice) {
    change_some(store, dice);
    if dice.below(6) == 0 {
        let new = store.snapshot().unwrap().write().unwrap();
        change_some(store, dice);
        store.take(new).unwrap();
    }
}
/// (No test of its own: the next one starts it, and kills it.)
#[test]
#[ignore = "only for the test below"]
fn changes_until_it_is_killed() {
    let Ok(what) = std::env::var(CHILD) else {
        return;
    };
    let (seed, folder) = what.split_once(' ').unwrap();
    let mut dice = Dice(seed.parse().unwrap());
    let mut store = open_in(Path::new(folder));
    let mut told = std::io::stdout();
    loop {
        one_of_many(&mut store, &mut dice);
        told.write_all(b"made one\n").unwrap();
    }
}
/// Killed at any moment, it has every change it told of, and of the one it was at all or nothing.
#[test]
fn what_was_told_is_there_after_a_kill() {
    let (data, model) = (Data::new(), Data::new());
    let (mut model, mut dice) = (open(&model), Dice(14));
    let mut made_in_all = 0;
    for round in 0..rounds(15) {
        let seed = dice.below(1 << 30) as u64;
        let name = "store::tests::changes_until_it_is_killed";
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                name,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, format!("{seed} {}", data.0.display()))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut lines = out.lines().map_while(Result::ok);
        // (Either at its beginning, or after so many changes, and always at some moment between two.)
        let after = if dice.below(3) == 0 {
            0
        } else {
            dice.below(40)
        };
        let made = |line: &String| line.contains("made ");
        let mut told_of = lines.by_ref().filter(made).take(after).count();
        std::thread::sleep(Duration::from_micros(dice.below(4000) as u64));
        child.kill().unwrap();
        child.wait().unwrap();
        told_of += lines.filter(made).count();
        // The same changes in a store that nobody kills.
        let mut same = Dice(seed);
        (0..told_of).for_each(|_| one_of_many(&mut model, &mut same));
        made_in_all += told_of;
        let store = open(&data);
        let there = told(&store);
        let mut halves = vec![told(&model)];
        // What it was at when it was killed: one change, or two with the new file between them.
        let mut next = Dice(same.0);
        change_some(&mut model, &mut next);
        halves.push(told(&model));
        if next.below(6) == 0 {
            change_some(&mut model, &mut next);
            halves.push(told(&model));
        }
        let at = halves.iter().position(|half| *half == there);
        assert!(at.is_some(), "round {round}, after {told_of} changes");
        assert_eq!(put_asides(&data), 0);
        // From here on both are the same again.
        drop(store);
        drop(model);
        let fresh = Data::new();
        std::fs::copy(file(&data), file(&fresh)).unwrap();
        model = open(&fresh);
        std::mem::forget(fresh);
    }
    assert!(made_in_all > 0);
}
