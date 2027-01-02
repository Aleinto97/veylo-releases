use crate::{
    backend,
    glass::{ease_out, still},
    kept::Kept,
};
use egui::{
    pos2, vec2, Color32 as C, ColorImage, Context, Painter, Pos2, Rect, TextureHandle, TextureId,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use veylo_base::task;
use veylo_http::Client;
use veylo_player::pictures::{self, Picture};
pub const LOGO_SIZE: u32 = 800;
type Art = (TextureHandle, C);
type Key = (String, u32);
type Done = (Key, Result<(Art, Scene), Miss>);
/// Why a picture did not come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss {
    /// Its service says that there is none, or what it sent is no picture.
    Gone,
    /// The line, or the service, was away.
    Line,
}
impl Miss {
    /// How long it is remembered before the picture is asked for again.
    fn lasts(self) -> Duration {
        match self {
            Miss::Gone => RETRY,
            Miss::Line => Duration::from_secs(8),
        }
    }
}
struct Entry {
    /// When the picture arrived or the fetch failed (a failure is retried after `RETRY`).
    at: Instant,
    /// When it was last asked for: eviction's clock. Kept apart from `at` so a failure that
    /// is still on screen is not evicted (and fetched again at once) after `IN_USE`.
    used: Instant,
    /// The frame it was last asked for in, before it came.
    asked: u64,
    art: Option<Art>,
    pending: bool,
    /// The last answer was none. It counts until a picture comes: what stands in for this one stays
    /// while it is asked for again.
    missing: Option<Miss>,
}

/// What the picture looks like, measured once off the UI thread when it loads. Only what
/// the screens read is kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scene {
    /// Centre of the subject, normalized to the texture (0..1 both axes).
    pub focus: Pos2,
    /// The lamp this artwork lends the interface: its most vivid well-lit colour, lifted
    /// until black type reads on it (the rule every Veylo client shares). None when the
    /// artwork is greyscale.
    pub lamp: Option<C>,
    /// The picture reduced to a 6 x 4 mosaic of its colours: drawn large and smoothed, it
    /// is the artwork's wash over the room behind a page.
    pub wash: [[u8; 3]; 24],
    /// The picture works as a title logo on dark artwork (transparent, visible, bright
    /// enough; plain dark logos are inverted to light). False: draw the title as text.
    pub logo_ok: bool,
}
impl Default for Scene {
    fn default() -> Self {
        Self {
            focus: pos2(0.5, 0.42),
            lamp: None,
            wash: [[0; 3]; 24],
            logo_ok: true,
        }
    }
}

/// Uploaded artwork is kept to about this much RGBA (textures live on the GPU, which on
/// the shared-memory machines Veylo runs on is the same RAM).
pub const BUDGET: usize = 64 * 1024 * 1024;
/// Less on a television: what it has is the video decoder's too, and its screens hold few pictures.
const BUDGET_TV: usize = 40 * 1024 * 1024;
fn budget() -> usize {
    if crate::is_tv() {
        BUDGET_TV
    } else {
        BUDGET
    }
}
/// And to this many pictures, remembered failures included.
pub const MAX_ENTRIES: usize = 160;
/// A picture asked for this recently is on screen (or just was): it is never evicted, so
/// a screen that needs more than the budget does not fetch its own pictures in a loop.
pub const IN_USE: Duration = Duration::from_secs(2);
/// A failure is remembered this long before the picture is asked for again.
const RETRY: Duration = Duration::from_secs(120);
/// Pictures one image server is asked for at once, and pictures that may wait for it. Each
/// server has its own, so one that never answers holds up only its own pictures.
const HOST_FETCHES: usize = 5;
const HOST_PENDING: usize = 28;
/// The same for all servers together (a page of channel logos can name a hundred of them).
const FETCHES: usize = 16;
const PENDING: usize = 96;
/// Pictures decoded at once: a large one takes tens of megabytes while it is, and on a set with
/// three cores the interface wants one of them.
fn decodes() -> usize {
    match std::thread::available_parallelism().map_or(1, usize::from) {
        0..=5 => 2,
        _ => 5,
    }
}

/// The pixel box (its longer side) to fetch a poster at that is drawn `high` pixels high. In few
/// steps, none beyond what the services' usual poster gives; nobody sees a twentieth too little.
pub fn poster_size(high: f32) -> u32 {
    let steps = [300, 360, 440].into_iter();
    let mut enough = steps.filter(|side| *side as f32 * 1.06 >= high);
    enough.next().unwrap_or(500)
}

/// One cached picture as eviction sees it.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    /// RGBA bytes it holds (0 for a remembered failure).
    pub bytes: usize,
    /// How long since it was last asked for.
    pub idle: Duration,
    /// Still being fetched: never evicted.
    pub pending: bool,
}
/// Which slots to evict, least recently used first, until the cache is within `budget`
/// bytes and `max` entries. Pending pictures and pictures used within `IN_USE` stay,
/// even if that leaves the cache over its budget. Returns indices into `slots`.
pub fn evictions(slots: &[Slot], budget: usize, max: usize) -> Vec<usize> {
    let mut bytes: usize = slots.iter().map(|s| s.bytes).sum();
    let mut count = slots.len();
    let mut order: Vec<usize> = (0..slots.len())
        .filter(|&i| !slots[i].pending && slots[i].idle >= IN_USE)
        .collect();
    order.sort_by(|&a, &b| slots[b].idle.cmp(&slots[a].idle));
    let mut out = vec![];
    for i in order {
        if bytes <= budget && count <= max {
            break;
        }
        bytes -= slots[i].bytes;
        count -= 1;
        out.push(i);
    }
    out
}

/// The sizes one address is cached at (almost always one).
type Sizes = Vec<(u32, Entry)>;
/// One image server while pictures of it are being fetched.
struct Host {
    pending: usize,
    slots: Arc<task::Semaphore>,
}
/// The server (and port) an address names.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}
pub struct Cache {
    /// By address, then size: a frame looks its pictures up by `&str`, with no key to build.
    items: HashMap<String, Sizes>,
    /// Entries in `items`, all sizes counted.
    count: usize,
    /// Entries in `items` still being fetched, and the same by server.
    pending: usize,
    hosts: HashMap<String, Host>,
    /// RGBA bytes held by `items`.
    bytes: usize,
    /// Counts the frames (see [`Entry::asked`]).
    frame: u64,
    /// The last eviction left the cache over its budget (everything was in use).
    over: bool,
    scenes: HashMap<TextureId, Scene>,
    tx: veylo_base::channel::Sender<Done>,
    rx: veylo_base::channel::Receiver<Done>,
    /// Those that came, and whose picture the graphics do not have as a whole yet.
    landing: Vec<Done>,
    http: veylo_http::Client,
    slots: Arc<task::Semaphore>,
    decodes: Arc<task::Semaphore>,
    /// The pictures kept on disk (none before the backend starts, as in unit tests).
    disk: Option<Kept>,
    /// Whether a picture may be asked for at an address.
    allowed: fn(&str) -> bool,
    /// Those that were fetched before anybody saw their place (see [`Cache::ahead`]), and whose turn
    /// it is among them.
    early: HashSet<(usize, u32)>,
    early_slots: Arc<task::Semaphore>,
}
/// How many are fetched at once before they are needed: the others of a server's places are for those
/// that are missing on screen.
const EARLY: usize = 2;
impl Default for Cache {
    fn default() -> Self {
        let (tx, rx) = veylo_base::channel::unbounded();
        let disk = backend::try_data_dir().map(|store| crate::kept::pictures(&store));
        // Expired and surplus files go once per launch, off the startup path.
        if let (Some(kept), Ok(runtime)) = (disk.clone(), backend::runtime()) {
            runtime.spawn_blocking(move || kept.prune());
        }
        Self {
            items: HashMap::new(),
            count: 0,
            pending: 0,
            hosts: HashMap::new(),
            bytes: 0,
            frame: 0,
            over: false,
            scenes: HashMap::new(),
            tx,
            rx,
            landing: vec![],
            // The metadata's own client: their services and the pictures' are the same few, and
            // a connection already open is used again instead of opened anew.
            http: backend::http().unwrap_or_else(|| Client::builder().build()),
            slots: Arc::new(task::Semaphore::new(FETCHES)),
            decodes: Arc::new(task::Semaphore::new(decodes())),
            disk,
            allowed: crate::addons::may_show,
            early: HashSet::new(),
            early_slots: Arc::new(task::Semaphore::new(EARLY)),
        }
    }
}
impl Cache {
    fn entry(&self, url: &str, size: u32) -> Option<&Entry> {
        self.items
            .get(url)?
            .iter()
            .find(|(s, _)| *s == size)
            .map(|(_, e)| e)
    }
    fn entry_mut(&mut self, url: &str, size: u32) -> Option<&mut Entry> {
        self.items
            .get_mut(url)?
            .iter_mut()
            .find(|(s, _)| *s == size)
            .map(|(_, e)| e)
    }
    /// A picture of `url` is being fetched.
    fn started(&mut self, url: &str) {
        self.pending += 1;
        let host = host_of(url);
        match self.hosts.get_mut(host) {
            Some(h) => h.pending += 1,
            None => {
                let slots = Arc::new(task::Semaphore::new(HOST_FETCHES));
                self.hosts
                    .insert(host.to_owned(), Host { pending: 1, slots });
            }
        }
    }
    /// A picture of `url` is no longer being fetched; its server is forgotten with its last one.
    fn finished(&mut self, url: &str) {
        self.pending -= 1;
        let host = host_of(url);
        if let Some(h) = self.hosts.get_mut(host) {
            h.pending -= 1;
            if h.pending == 0 {
                self.hosts.remove(host);
            }
        }
    }
    /// Puts `e` in the place of `(url, size)`, which may already hold an entry.
    fn insert(&mut self, url: &str, size: u32, e: Entry) {
        if e.pending {
            self.started(url);
        }
        match self.entry_mut(url, size) {
            Some(old) => {
                let was = old.pending;
                *old = e;
                if was {
                    self.finished(url);
                }
            }
            None => {
                self.items
                    .entry(url.to_owned())
                    .or_default()
                    .push((size, e));
                self.count += 1;
            }
        }
    }
    fn remove(&mut self, url: &str, size: u32) -> Option<Entry> {
        let sizes = self.items.get_mut(url)?;
        let at = sizes.iter().position(|(s, _)| *s == size)?;
        let (_, e) = sizes.swap_remove(at);
        if sizes.is_empty() {
            self.items.remove(url);
        }
        self.count -= 1;
        if e.pending {
            self.finished(url);
        }
        Some(e)
    }
    /// Entries cached, all sizes counted.
    #[cfg(test)]
    fn entries(&self) -> usize {
        self.count
    }
    pub fn collect(&mut self) {
        self.frame += 1;
        RISING.with_borrow_mut(|all| all.retain(|(_, since, _)| since.is_some()));
        let none = self.rx.is_empty() && self.landing.is_empty();
        if none && !self.over && self.count <= MAX_ENTRIES {
            return;
        }
        while let Ok(done) = self.rx.try_recv() {
            self.landing.push(done);
        }
        let is_here = |done: &Done| done.1.as_ref().map_or(true, |((tex, _), _)| tex.is_here());
        let here: Vec<Done> = self.landing.extract_if(.., |done| is_here(done)).collect();
        for ((url, size), done) in here {
            let before = self.frame - 1;
            if let Some(e) = self.entry_mut(&url, size) {
                // Its place is on screen and stood empty until now: it comes up there.
                let waited = e.asked >= before && e.art.is_none() && e.missing.is_none();
                if let (true, Ok(((tex, _), _))) = (waited, &done) {
                    let named = named_after(e.at.elapsed());
                    RISING.with_borrow_mut(|all| all.push((tex.id(), None, named)));
                }
                let old = e.art.take();
                e.art = done.as_ref().ok().map(|(art, _)| art.clone());
                e.missing = done.as_ref().err().copied();
                let was = std::mem::replace(&mut e.pending, false);
                e.at = Instant::now();
                e.used = e.at;
                if was {
                    self.finished(&url);
                }
                if let Some((old, _)) = old {
                    self.scenes.remove(&old.id());
                    self.bytes = self.bytes.saturating_sub(old.byte_size());
                }
                if let Ok((art, scene)) = done {
                    self.scenes.insert(art.0.id(), scene);
                    self.bytes += art.0.byte_size();
                }
            }
        }
        self.trim();
    }
    /// Lets every picture go that no screen is showing: a film has the memory for as long as it
    /// plays, and they come back from the disk in a moment.
    pub fn let_go(&mut self) {
        self.trim_to(0, 0);
    }
    /// Lets all of them go, those of this page too: nobody sees it any more.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn let_all_go(&mut self) {
        let away = Instant::now().checked_sub(IN_USE);
        for (_, e) in self.items.values_mut().flatten() {
            e.used = away.unwrap_or(e.used);
        }
        self.trim_to(0, 0);
    }
    /// Evicts the least recently used pictures down to the budget (see [`evictions`]).
    fn trim(&mut self) {
        let budget = budget();
        if self.bytes <= budget && self.count <= MAX_ENTRIES {
            self.over = false;
            return;
        }
        self.trim_to(budget, MAX_ENTRIES);
        self.over = self.bytes > budget || self.count > MAX_ENTRIES;
    }
    fn trim_to(&mut self, budget: usize, max: usize) {
        let (keys, slots): (Vec<(&str, u32)>, Vec<Slot>) = self
            .items
            .iter()
            .flat_map(|(url, sizes)| sizes.iter().map(move |(size, e)| (url.as_str(), *size, e)))
            .map(|(url, size, e)| {
                let slot = Slot {
                    bytes: e.art.as_ref().map_or(0, |a| a.0.byte_size()),
                    idle: e.used.elapsed(),
                    pending: e.pending,
                };
                ((url, size), slot)
            })
            .unzip();
        let gone: Vec<Key> = evictions(&slots, budget, max)
            .into_iter()
            .map(|i| (keys[i].0.to_owned(), keys[i].1))
            .collect();
        for (url, size) in gone {
            if let Some((tex, _)) = self.remove(&url, size).and_then(|e| e.art) {
                self.scenes.remove(&tex.id());
                self.bytes = self.bytes.saturating_sub(tex.byte_size());
            }
        }
        // Spare capacity left by a long session's addresses goes back too.
        if self.items.capacity() > 4 * self.items.len().max(MAX_ENTRIES) {
            self.items.shrink_to(self.items.len().max(MAX_ENTRIES));
        }
    }
    /// RGBA bytes of artwork the cache holds.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn get(&mut self, ctx: &Context, url: &str, size: u32) -> Option<Art> {
        let ours = || backend::trail_file(url).is_some();
        if !url.starts_with("https://") && !url.starts_with("http://") && !ours() {
            return None;
        }
        let asked = self.frame;
        // The common case, a picture already asked for, builds no key.
        if let Some(e) = self.entry_mut(url, size) {
            e.used = Instant::now();
            e.asked = asked;
            let waits = e.missing.map_or(Duration::ZERO, Miss::lasts);
            if e.pending || e.art.is_some() || e.at.elapsed() < waits {
                return e.art.clone();
            }
        }
        if !ours() && !(self.allowed)(url) {
            return None;
        }
        let waiting = self.hosts.get(host_of(url)).map_or(0, |h| h.pending);
        if waiting >= HOST_PENDING || self.pending >= PENDING {
            return None;
        }
        let key = (url.to_owned(), size);
        let missing = self.entry(url, size).and_then(|e| e.missing);
        self.insert(
            url,
            size,
            Entry {
                at: Instant::now(),
                used: Instant::now(),
                asked,
                art: None,
                pending: true,
                missing,
            },
        );
        let source = self.source(self.hosts[host_of(url)].slots.clone());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        // A picture wider than the GPU's texture limit would upload as a blank or broken
        // texture (some older TVs stop at 2048), so it is scaled down to fit first.
        let max_side = ctx.input(|i| i.max_texture_side).max(1) as u32;
        backend::runtime().unwrap().spawn(async move {
            // Logos keep their own size: their transparent margins are trimmed before scaling.
            let side = fit_side(size, max_side);
            let from = if size == LOGO_SIZE {
                std::borrow::Cow::Borrowed(key.0.as_str())
            } else {
                sized_url(&key.0, side)
            };
            let mut art = fetch(&source, &from, size, max_side).await;
            if art.as_ref().is_err_and(|e| *e == Miss::Gone) && *from != *key.0 {
                // The size asked for is not there (some are not promised by the service). A line
                // that could not carry the small one is not asked for the large one.
                art = fetch(&source, &key.0, size, max_side).await;
            }
            let (art, due) = match art {
                Ok((art, due)) => (Ok(art), due),
                Err(e) => (Err(e), None),
            };
            let show = |art: Result<Decoded, Miss>| {
                let art = art.map(|(img, c, scene)| {
                    let its = ctx.load_texture_gently("art", img, Default::default());
                    ((its, c), scene)
                });
                let _ = tx.send((key.clone(), art));
                ctx.request_repaint();
            };
            show(art);
            // It is on screen; whether its service has a newer one can be asked now.
            if let Some(due) = due {
                if let Some(newer) = renew(&source, due, size, max_side).await {
                    show(Ok(newer));
                }
            }
        });
        None
    }
    /// A title's poster in the interface's language, or the catalog's own where there is none, or
    /// the spare one it came with.
    pub fn poster(&mut self, ctx: &Context, m: &crate::backend::Media, size: u32) -> Option<Art> {
        let shown = m.shown_poster();
        let own = matches!(shown, std::borrow::Cow::Owned(_)).then_some(m.poster.as_str());
        let spare = m.raw["spare_poster"].as_str().filter(|s| !s.is_empty());
        let mut rest = own.into_iter().chain(spare);
        let mut url: &str = &shown;
        loop {
            let art = self.get(ctx, url, size);
            if art.is_some() || !self.unavailable(url, size) {
                return art;
            }
            url = rest.next()?;
        }
    }
    fn source(&self, host: Arc<task::Semaphore>) -> Source {
        Source {
            http: self.http.clone(),
            host,
            slots: self.slots.clone(),
            decodes: self.decodes.clone(),
            disk: self.disk.clone(),
        }
    }
    /// The poster of a title whose place is just beyond the screen: fetched to the disk, where it takes
    /// no memory, and from where it is there in a moment once its place is seen. Only when nothing
    /// that is on screen is still missing. Call every frame.
    pub fn ahead(&mut self, m: &Arc<crate::backend::Media>, size: u32) {
        // (The same title is the same place in memory for as long as its shelf stands.)
        if self.pending > 0 || !self.early.insert((Arc::as_ptr(m) as usize, size)) {
            return;
        }
        let Some(disk) = self.disk.clone() else {
            return;
        };
        let url = m.shown_poster();
        let is_known = self.entry(&url, size).is_some();
        if is_known || !url.starts_with("http") || !(self.allowed)(&url) {
            return;
        }
        let Ok(runtime) = backend::runtime() else {
            return;
        };
        let url = sized_url(&url, size).into_owned();
        // (Its own place at the server: those of the screen are waited for, and it is not.)
        let source = self.source(Arc::new(task::Semaphore::new(1)));
        let turn = self.early_slots.clone();
        runtime.spawn(async move {
            let _turn = turn.acquire().await;
            let name = kept_as(&url, size);
            let known = name.clone();
            let has = task::spawn_blocking(move || disk.has(&known)).await;
            if has.is_ok_and(|has| !has) {
                _ = load(&source, &url, name, None, size, u32::MAX).await;
            }
        });
    }
    /// How much of its name is to be seen in the place of a poster (0..1), under what there is of it.
    pub fn name_seen(
        &self,
        ctx: &Context,
        m: &crate::backend::Media,
        size: u32,
        poster: Option<&TextureHandle>,
    ) -> f32 {
        if let Some(tex) = poster {
            let all = RISING.with_borrow(|all| all.iter().find(|its| its.0 == tex.id()).copied());
            return all.map_or(0., |its| its.2);
        }
        let coming = self.entry(&m.shown_poster(), size);
        let Some(coming) = coming.filter(|e| e.pending && e.missing.is_none()) else {
            return 1.;
        };
        let named = named_after(coming.at.elapsed());
        if named < 1. {
            let wait = Duration::from_millis(300).saturating_sub(coming.at.elapsed());
            ctx.request_repaint_after(wait);
        }
        named
    }
    /// A picture that is here already, the largest of its sizes: nothing is asked for.
    pub fn peek(&self, url: &str) -> Option<Art> {
        let sizes = self.items.get(url)?.iter();
        let here = sizes.filter_map(|(size, e)| Some((size, e.art.as_ref()?)));
        here.max_by_key(|(size, _)| **size).map(|(_, a)| a.clone())
    }
    pub fn unavailable(&self, url: &str, size: u32) -> bool {
        url.is_empty()
            || self
                .entry(url, size)
                .is_some_and(|e| e.art.is_none() && e.missing.is_some())
    }
    /// The analysis of a texture this cache handed out; neutral defaults otherwise.
    pub fn scene(&self, tex: &TextureHandle) -> Scene {
        self.scenes.get(&tex.id()).copied().unwrap_or_default()
    }
}
/// The widths TMDB's image service serves every picture at (posters, backdrops, logos, stills).
const TMDB_WIDTHS: [u32; 8] = [92, 154, 185, 300, 342, 500, 780, 1280];
/// The address to download for a picture shown at most `side` pixels on its longer side. TMDB
/// and Cinemeta's image service keep smaller copies of every picture, so the smallest one that
/// still covers `side` is asked for, never a larger one than the address names: a w780 poster
/// drawn 440 px high was 156 KB to fetch and 0.9 megapixels to decode, its w500 copy 94 KB.
/// The width covers `side` whatever the picture's shape. Other addresses are used as they are.
///
/// JPEG throughout: TMDB sends WebP to who asks for it, a fifth lighter and six times slower to
/// decode (49 ms against 7 for a full screen on a desktop, half a second on a television).
fn sized_url(url: &str, side: u32) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    const TMDB: &str = "https://image.tmdb.org/t/p/";
    if let Some((size, path)) = url.strip_prefix(TMDB).and_then(|r| r.split_once('/')) {
        // Only backdrops are named w1280. Wider than that TMDB has them at a full HD screen's
        // size, a third of the original's weight.
        if size == "w1280" && side > 1280 {
            return Cow::Owned(format!("{TMDB}w1920_and_h1080_multi_faces/{path}"));
        }
        // `w780`, `original`; not the cropped sizes such as `w276_and_h350_face`.
        let named = match size {
            "original" => Some(u32::MAX),
            _ => size.strip_prefix('w').and_then(|w| w.parse::<u32>().ok()),
        };
        if let (Some(named), Some(&w)) = (named, TMDB_WIDTHS.iter().find(|&&w| w >= side)) {
            if w < named {
                return Cow::Owned(format!("{TMDB}w{w}/{path}"));
            }
        }
    }
    // Its backgrounds are 480 x 270 (33 KB) or full HD (700 KB and more), nothing in between.
    const BACKGROUND: &str = "https://images.metahub.space/background/medium/";
    if let Some(rest) = url.strip_prefix(BACKGROUND).filter(|_| side <= 520) {
        return Cow::Owned(format!(
            "https://images.metahub.space/background/small/{rest}"
        ));
    }
    // Cinemeta's `large` poster is 780 x 1170, `medium` 500 x 750.
    const LARGE: &str = "https://images.metahub.space/poster/large/";
    if let Some(rest) = url.strip_prefix(LARGE).filter(|_| side <= 750) {
        return Cow::Owned(format!("https://images.metahub.space/poster/medium/{rest}"));
    }
    Cow::Borrowed(url)
}
/// The longest side a picture asked for at `size` may keep on a GPU whose textures stop at
/// `max_side`.
fn fit_side(size: u32, max_side: u32) -> u32 {
    size.min(max_side.max(1))
}
type Decoded = (ColorImage, C, Scene);
/// Where a picture comes from, and whose turn it waits for on the way.
struct Source {
    http: veylo_http::Client,
    host: Arc<task::Semaphore>,
    slots: Arc<task::Semaphore>,
    decodes: Arc<task::Semaphore>,
    disk: Option<Kept>,
}
/// Cards' pictures are kept at the size they are shown rather than as they came: a poster comes
/// as a WebP of 500 x 750 that takes eight times as long to open as its own JPEG at 440.
const CARD: u32 = 640;
/// What a picture is kept under: a card's by its size too.
fn kept_as(url: &str, size: u32) -> String {
    if size <= CARD {
        format!("{url}#{size}")
    } else {
        url.to_owned()
    }
}
/// A picture shown from the disk whose service is to be asked whether it is still the same.
struct Due {
    url: String,
    name: String,
    mark: String,
}
/// How old a marked picture is when its service is asked again: BetterPosters writes the day's
/// charts on its posters ("#20 Today").
const RENEW: Duration = Duration::from_secs(12 * 3600);
/// The asking waits this long, so that what is missing on screen comes first.
const LATER: Duration = Duration::from_secs(2);
/// The picture at `url`: from the disk cache when it has it, else downloaded (and saved there
/// once it decodes). A saved picture never waits for a download's turn.
async fn fetch(
    from: &Source,
    url: &str,
    size: u32,
    max_side: u32,
) -> Result<(Decoded, Option<Due>), Miss> {
    if let Some(file) = backend::trail_file(url) {
        // A film's own, which is nowhere else.
        let _turn = from.decodes.acquire().await;
        let read = move || decode(&std::fs::read(file).ok()?, size, max_side);
        let picture = task::spawn_blocking(read).await.ok().flatten();
        return Ok((picture.ok_or(Miss::Gone)?, None));
    }
    let name = kept_as(url, size);
    if let Some(kept) = from.disk.clone() {
        let _turn = from.decodes.acquire().await;
        let (url, name) = (url.to_owned(), name.clone());
        let saved = task::spawn_blocking(move || {
            let (bytes, due) = match kept.read_marked(&name) {
                Some((age, bytes, mark)) => (bytes, (age > RENEW).then_some(mark)),
                None => (kept.read(&name)?, None),
            };
            let picture = decode(&bytes, size, max_side);
            if picture.is_none() {
                kept.forget(&name);
            }
            Some((picture?, due.map(|mark| Due { url, name, mark })))
        })
        .await
        .ok()
        .flatten();
        if let Some(saved) = saved {
            return Ok(saved);
        }
    }
    Ok((load(from, url, name, None, size, max_side).await?, None))
}
/// The newer picture its service has in the place of `due`, if there is one.
async fn renew(from: &Source, due: Due, size: u32, max_side: u32) -> Option<Decoded> {
    task::sleep(LATER).await;
    let newer = load(from, &due.url, due.name, Some(due.mark), size, max_side);
    newer.await.ok()
}
/// The picture at `url` as it is now, saved as `name`. With the `mark` of the one that is here:
/// only if it is another one.
async fn load(
    from: &Source,
    url: &str,
    name: String,
    mark: Option<String>,
    size: u32,
    max_side: u32,
) -> Result<Decoded, Miss> {
    // The server's turn first: waiting for a slow one holds none of the shared places.
    let _host = from.host.acquire().await;
    let _slot = from.slots.acquire().await;
    let sent = download(&from.http, url, mark.as_deref()).await?;
    let _turn = from.decodes.acquire().await;
    let disk = from.disk.clone();
    task::spawn_blocking(move || {
        let Sent::Picture(bytes, mark) = sent else {
            if let Some(kept) = disk {
                kept.still(&name);
            }
            return None;
        };
        let picture = decode(&bytes, size, max_side)?;
        if let Some(kept) = disk {
            let card = card_file(&picture.0, size, &bytes);
            let file = card.as_deref().unwrap_or(&bytes);
            match mark {
                Some(mark) => kept.write_marked(&name, file, &mark),
                None => kept.write(&name, file),
            }
        }
        Some(picture)
    })
    .await
    .ok()
    .flatten()
    .ok_or(Miss::Gone)
}
/// A card's picture as the JPEG it is kept as, when that is worth it: what came (`sent`) is in a
/// slower format or a larger size, and there is nothing in it to see through.
fn card_file(picture: &ColorImage, size: u32, sent: &[u8]) -> Option<Vec<u8>> {
    if size > CARD || picture.pixels().iter().any(|p| !p.is_opaque()) {
        return None;
    }
    let out = colors_of(picture)?.as_jpeg(92);
    let jpeg = sent.starts_with(&[0xff, 0xd8]);
    let worth = if jpeg {
        out.len() * 4 < sent.len() * 3
    } else {
        out.len() < sent.len() * 2
    };
    worth.then_some(out)
}
/// The same picture to be written to a file, without what shows through.
pub fn colors_of(picture: &ColorImage) -> Option<Picture> {
    let [wide, high] = picture.resolution();
    let points = picture.pixels().iter();
    let bytes = points.flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    Picture::new(wide, high, 3, bytes)
}
/// And one from a file to be shown.
pub fn shown(picture: Picture) -> ColorImage {
    let size = [picture.wide, picture.high];
    match picture.parts {
        3 => ColorImage::from_rgb(size, &picture.bytes),
        _ => ColorImage::from_rgba_unmultiplied(size, &picture.bytes),
    }
}
/// What a picture's service answered.
enum Sent {
    /// The picture, with the mark it goes by (none where its address names it for good).
    Picture(Vec<u8>, Option<String>),
    /// It is the one that is here.
    Same,
}
async fn download(http: &veylo_http::Client, url: &str, mark: Option<&str>) -> Result<Sent, Miss> {
    use veylo_http::header::{ETAG, IF_NONE_MATCH};
    let mut request = http.get(url).timeout(Duration::from_secs(12));
    if let Some(mark) = mark {
        request = request.header(IF_NONE_MATCH, mark);
    }
    let mut res = request.send().await.map_err(|_| Miss::Line)?;
    match res.status() {
        veylo_http::StatusCode::NOT_MODIFIED => return Ok(Sent::Same),
        s if s.is_success() => {}
        // (Asked too often is no answer about the picture.)
        s if s.is_client_error() && s != veylo_http::StatusCode::TOO_MANY_REQUESTS => {
            return Err(Miss::Gone)
        }
        _ => return Err(Miss::Line),
    }
    let mark = res.headers().get(ETAG).and_then(|m| m.to_str().ok());
    let mark = mark
        .filter(|_| !crate::kept::lasting(url))
        .map(str::to_owned);
    const MAX_BODY: usize = 12 * 1024 * 1024;
    // Sized from the answer when it says how long it is: growing by doubling would leave
    // up to twice the picture's bytes allocated while it downloads.
    let mut bytes = Vec::with_capacity(
        res.content_length()
            .map_or(0, |n| (n as usize).min(MAX_BODY)),
    );
    while let Some(chunk) = res.chunk().await.map_err(|_| Miss::Line)? {
        if bytes.len() + chunk.len() > MAX_BODY {
            return Err(Miss::Gone);
        }
        bytes.extend(chunk);
    }
    Ok(Sent::Picture(bytes, mark))
}
/// Decodes, scales and measures a downloaded picture. Blocking.
fn decode(bytes: &[u8], size: u32, max_side: u32) -> Option<Decoded> {
    let side = fit_side(size, max_side) as usize;
    let (mut decoded, mut alpha) = (0, false);
    // It is made smaller while it is read. But logos often ship with wide transparent margins: those go
    // first, so the texture keeps its resolution and layout sizes the visible mark.
    let mut picture = pictures::read(bytes, |from, parts| {
        decoded = from[0] * from[1] * parts;
        alpha = size == LOGO_SIZE && parts == 4;
        if alpha {
            from
        } else {
            fitted(from, side)
        }
    })?;
    if alpha {
        picture = trim(picture);
        let to = fitted([picture.wide, picture.high], side);
        if to != [picture.wide, picture.high] {
            picture = picture.in_size(to);
        }
    }
    let is_opaque = picture.parts == 3;
    let mut picture = picture.with_four();
    let all = picture.points();
    let some = all.iter().step_by((picture.bytes.len() / 4000).max(1));
    let pixels: Vec<_> = some.copied().collect();
    let lamp = backend::artwork_accent(&pixels);
    let (r, g, b) = lamp.unwrap_or((194, 210, 239));
    let accent = C::from_rgb(r.max(90), g.max(90), b.max(90));
    let mut scene = Scene {
        // Thumbnail grids use simple cover UVs. Reserve saliency analysis for features.
        focus: if size > LOGO_SIZE {
            focus(&picture)
        } else {
            Scene::default().focus
        },
        lamp: lamp.map(|(r, g, b)| C::from_rgb(r, g, b)),
        ..Scene::default()
    };
    if size != LOGO_SIZE {
        scene.wash = wash(&picture);
    }
    scene.logo_ok = alpha && judge_logo(&mut picture);
    let picture = match is_opaque {
        true => ColorImage::from_rgba_premultiplied([picture.wide, picture.high], &picture.bytes),
        false => shown(picture),
    };
    release(decoded);
    Some((picture, accent, scene))
}
/// The largest size of that shape whose sides are no longer than this; none is made larger.
fn fitted([wide, high]: [usize; 2], side: usize) -> [usize; 2] {
    let by = side as f64 / wide.max(high) as f64;
    if by >= 1. {
        return [wide, high];
    }
    [wide, high].map(|n| ((n as f64 * by).round() as usize).max(1))
}
/// Hands the decoder's scratch back to the system after a large picture. glibc keeps
/// freed blocks in the decoding thread's arena (and raises its mmap threshold after the
/// first big free), so without this every full-size backdrop decoded stays resident.
fn release(bytes: usize) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if bytes >= 4 * 1024 * 1024 {
        extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: malloc_trim only returns free memory to the system; it is thread-safe.
        unsafe {
            malloc_trim(0);
        }
    }
    let _ = bytes;
}
/// Mean colour of each cell of a 6 x 4 grid over the picture, row by row.
fn wash(picture: &Picture) -> [[u8; 3]; 24] {
    let (w, h) = (picture.wide, picture.high);
    let mut sums = [[0u64; 4]; 24];
    let step = (((w * h) as f32 / 20_000.).sqrt().ceil() as usize).max(1);
    for (y, line) in picture.points().chunks_exact(w).enumerate().step_by(step) {
        for (x, px) in line.iter().enumerate().step_by(step) {
            let cell = (y * 4 / h).min(3) * 6 + (x * 6 / w).min(5);
            for c in 0..3 {
                sums[cell][c] += px[c] as u64;
            }
            sums[cell][3] += 1;
        }
    }
    std::array::from_fn(|i| {
        let n = sums[i][3].max(1);
        [
            (sums[i][0] / n) as u8,
            (sums[i][1] / n) as u8,
            (sums[i][2] / n) as u8,
        ]
    })
}
/// How long a picture that was waited for takes to come up in its place.
const RISE: f64 = 0.22;
thread_local! {
    /// Those that come up now, since when (none: from the next time they are painted), and how much
    /// of a name was in their place.
    static RISING: RefCell<Vec<(TextureId, Option<f64>, f32)>> = const { RefCell::new(Vec::new()) };
}
/// How much of a title's name is seen where its picture has not come for so long: nothing at first,
/// for most are there in a moment.
fn named_after(waited: Duration) -> f32 {
    ((waited.as_secs_f32() - 0.3) / 0.25).clamp(0., 1.)
}
/// How much of a picture is there yet (0..1): one whose place on screen stood empty comes up in it,
/// every other is there at once.
pub fn risen(p: &Painter, tex: &TextureHandle) -> f32 {
    RISING.with_borrow_mut(|all| {
        let Some(at) = all.iter().position(|(id, ..)| *id == tex.id()) else {
            return 1.;
        };
        let now = p.ctx().input(|i| i.time);
        let since = *all[at].1.get_or_insert(now);
        let up = (now - since) / RISE;
        if up >= 1. || still(p.ctx()) {
            all.swap_remove(at);
            return 1.;
        }
        p.ctx().request_repaint();
        ease_out(up as f32)
    })
}
pub fn cover(p: &Painter, r: Rect, tex: &TextureHandle, round: u8) {
    cover_dim(p, r, tex, round, 0.);
}
/// The same with so much of its light gone (0..1): a card that steps back.
pub fn cover_dim(p: &Painter, r: Rect, tex: &TextureHandle, round: u8, dim: f32) {
    let uv = cover_uv(tex.aspect_ratio(), r.aspect_ratio(), 0.5, 0.5);
    let light = dimmed(C::WHITE, dim).gamma_multiply(risen(p, tex));
    p.add(egui::epaint::RectShape::filled(r, round, light).with_texture(tex.id(), uv));
}
/// A colour as it is under black of this strength (0..1).
pub fn dimmed(c: C, dim: f32) -> C {
    let left = |part: u8| (f32::from(part) * (1. - dim.clamp(0., 1.))).round() as u8;
    C::from_rgba_premultiplied(left(c.r()), left(c.g()), left(c.b()), c.a())
}
/// What a card stands on: a soft shadow under it, `blur` wide and `drop` lower, and its seat, seen
/// until there is a picture. Where the picture hides them they are not painted.
pub fn seat(
    p: &Painter,
    r: Rect,
    radius: f32,
    (ink, blur, drop): (C, u8, i8),
    picture: Option<&TextureHandle>,
) {
    let shadow = egui::epaint::Shadow {
        offset: [0, drop],
        blur,
        spread: 0,
        color: ink,
    };
    if picture.is_some_and(|tex| tex.is_opaque() && risen(p, tex) >= 1.) {
        p.add(shadow.below(r, radius));
    } else {
        p.add(shadow.as_shape(r, radius));
        p.rect_filled(r, radius, crate::glass::SEAT);
    }
}
/// A portrait: the crop keeps the upper part of a tall picture, where the face is.
pub fn face(p: &Painter, r: Rect, tex: &TextureHandle, round: u8) {
    let uv = cover_uv(tex.aspect_ratio(), r.aspect_ratio(), 0.5, 0.18);
    let light = C::WHITE.gamma_multiply(risen(p, tex));
    p.add(egui::epaint::RectShape::filled(r, round, light).with_texture(tex.id(), uv));
}
pub fn gradient(p: &Painter, r: Rect, a: C, b: C, vertical: bool) {
    let mut mesh = egui::Mesh::default();
    for (point, color) in [
        (r.left_top(), a),
        (r.right_top(), if vertical { a } else { b }),
        (r.right_bottom(), b),
        (r.left_bottom(), if vertical { b } else { a }),
    ] {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(mesh);
}
/// A sheet of light or shade whose strength varies across `r`: `xs` and `ys` are stops
/// (0..1) and `colour` gives the premultiplied colour at each crossing. With a picture (and the part
/// of it) this is how that dissolves into the room instead of ending at an edge. Shades laid right
/// over such a one cost nothing: both are painted as one.
pub fn sheet(
    p: &Painter,
    r: Rect,
    xs: &[f32],
    ys: &[f32],
    picture: Option<(&TextureHandle, Rect)>,
    colour: impl Fn(f32, f32) -> C,
) {
    let all = ys.iter().flat_map(|y| xs.iter().map(move |x| (*x, *y)));
    p.add(egui::epaint::Sheet {
        rect: r,
        picture: picture.map(|(tex, uv)| (tex.id(), uv)),
        is_opaque: picture.is_none_or(|(tex, _)| tex.is_opaque()),
        across: xs.to_vec(),
        down: ys.to_vec(),
        colors: all.map(|(x, y)| colour(x, y)).collect(),
    });
}
/// The texture window that covers an area of `rect_aspect`. Across, it is centred on
/// `subject` (0 left .. 1 right) as far as the picture allows; down, `rise` of the spare
/// height is left above it (0 top .. 1 bottom).
pub fn cover_uv(tex_aspect: f32, rect_aspect: f32, subject: f32, rise: f32) -> Rect {
    let rel = tex_aspect / rect_aspect;
    if !rel.is_finite() || rel <= 0. || !subject.is_finite() {
        return full();
    }
    let size = vec2((1. / rel).min(1.), rel.min(1.));
    let left = (subject - size.x * 0.5).clamp(0., 1. - size.x);
    Rect::from_min_size(pos2(left, (1. - size.y) * rise), size)
}
/// Piecewise-linear value at `t` through `(stop, value)` pairs in rising order.
pub fn ramp(stops: &[(f32, f32)], t: f32) -> f32 {
    let Some(&(first, lead)) = stops.first() else {
        return 0.;
    };
    if t <= first {
        return lead;
    }
    for pair in stops.windows(2) {
        let ((a, va), (b, vb)) = (pair[0], pair[1]);
        if t <= b {
            return if b > a {
                va + (vb - va) * (t - a) / (b - a)
            } else {
                vb
            };
        }
    }
    stops[stops.len() - 1].1
}
pub fn full() -> Rect {
    Rect::from_min_max(Pos2::ZERO, pos2(1., 1.))
}

/// Without the margins where (almost) nothing is to be seen, but for two points.
fn trim(picture: Picture) -> Picture {
    let (w, h) = (picture.wide, picture.high);
    let mut seen: Option<[usize; 4]> = None;
    for (y, line) in picture.points().chunks_exact(w).enumerate() {
        let is_some = |p: &[u8; 4]| p[3] > 10;
        let ends = [
            line.iter().position(is_some),
            line.iter().rposition(is_some),
        ];
        if let [Some(first), Some(last)] = ends {
            let [x0, y0, x1, _] = seen.unwrap_or([first, y, last, y]);
            seen = Some([x0.min(first), y0, x1.max(last), y]);
        }
    }
    let Some([x0, y0, x1, y1]) = seen else {
        return picture;
    };
    let (x0, y0) = (x0.saturating_sub(2), y0.saturating_sub(2));
    let size = [(x1 + 3).min(w) - x0, (y1 + 3).min(h) - y0];
    if size == [w, h] || size[0] < 2 || size[1] < 2 {
        return picture;
    }
    picture.cut([x0, y0], size)
}

/// Whether a transparent picture reads as a logo over dark artwork. A plain dark
/// (near-colourless) logo is inverted in place to light so it can still be used.
fn judge_logo(picture: &mut Picture) -> bool {
    let total = picture.wide * picture.high;
    let step = (total / 60_000).max(1);
    let (mut sampled, mut clear) = (0usize, 0usize);
    let (mut lums, mut sat, mut weight) = (Vec::new(), 0f32, 0f32);
    for p in picture.points().iter().step_by(step) {
        sampled += 1;
        if p[3] < 16 {
            clear += 1;
        }
        if p[3] >= 64 {
            let c = rgb(*p);
            lums.push(luma(c));
            let (_, s, v) = hsv(c);
            let wv = (v * 4.).min(1.);
            sat += s * wv;
            weight += wv;
        }
    }
    let coverage = lums.len() as f32 / sampled as f32;
    if (clear as f32) < sampled as f32 * 0.004 || coverage < 0.012 {
        return false;
    }
    lums.sort_by(f32::total_cmp);
    if lums[lums.len() * 85 / 100] >= 0.3 {
        return true;
    }
    if sat / weight.max(1e-6) < 0.25 {
        for p in picture.points_mut() {
            for c in &mut p[..3] {
                *c = 255 - *c;
            }
        }
        return true;
    }
    false
}

fn rgb(p: [u8; 4]) -> [f32; 3] {
    [p[0] as f32 / 255., p[1] as f32 / 255., p[2] as f32 / 255.]
}
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
/// Hue (0..1), saturation, value.
fn hsv([r, g, b]: [f32; 3]) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if d <= 1e-6 {
        0.
    } else if max == r {
        ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    (h / 6., if max > 0. { d / max } else { 0. }, max)
}
const GRID: usize = 40;
/// The centre of the picture's subject (0..1 both axes), from a saliency map on a coarse
/// grid: what stands out from its neighbours and from the whole, near the middle, ignoring
/// letterbox and pillarbox bars.
fn focus(picture: &Picture) -> Pos2 {
    let fallback = Scene::default().focus;
    let (w, h) = (picture.wide, picture.high);
    let side =
        |a: usize, b: usize| ((GRID as f32 * a as f32 / b as f32).round() as usize).clamp(4, GRID);
    let (cols, rows) = if w >= h {
        (GRID, side(h, w))
    } else {
        (side(w, h), GRID)
    };
    let (cols, rows) = (cols.min(w), rows.min(h));
    let n = cols * rows;
    // Box-sample about 160k pixels into the grid, colour weighted by alpha.
    let step = ((w as f32 * h as f32 / 160_000.).sqrt() as usize).max(1);
    let mut acc = vec![[0f32; 5]; n];
    for (y, line) in picture.points().chunks_exact(w).enumerate().step_by(step) {
        let row = y * rows / h * cols;
        for (x, p) in line.iter().enumerate().step_by(step) {
            let a = p[3] as f32 / 255.;
            let cell = &mut acc[row + x * cols / w];
            cell[0] += p[0] as f32 / 255. * a;
            cell[1] += p[1] as f32 / 255. * a;
            cell[2] += p[2] as f32 / 255. * a;
            cell[3] += a;
            cell[4] += 1.;
        }
    }
    let color: Vec<[f32; 3]> = acc
        .iter()
        .map(|c| {
            let a = c[3].max(1e-6);
            [c[0] / a, c[1] / a, c[2] / a]
        })
        .collect();
    let mut live: Vec<f32> = acc
        .iter()
        .map(|c| if c[4] > 0. { c[3] / c[4] } else { 0. })
        .collect();
    let l: Vec<f32> = color.iter().map(|c| luma(*c)).collect();
    let rg: Vec<f32> = color.iter().map(|c| c[0] - c[1]).collect();
    let yb: Vec<f32> = color.iter().map(|c| (c[0] + c[1]) * 0.5 - c[2]).collect();
    let chroma: Vec<f32> = color
        .iter()
        .map(|c| {
            let (_, s, v) = hsv(*c);
            s * v
        })
        .collect();
    // Letterbox and pillarbox bars are not part of the picture.
    let dark = |i: usize| l[i] < 0.04 && chroma[i] < 0.03;
    for y in 0..rows {
        if (0..cols).all(|x| dark(y * cols + x)) {
            (0..cols).for_each(|x| live[y * cols + x] = 0.);
        }
    }
    for x in 0..cols {
        if (0..rows).all(|y| dark(y * cols + x)) {
            (0..rows).for_each(|y| live[y * cols + x] = 0.);
        }
    }
    let wsum: f32 = live.iter().sum();
    if wsum < 1e-3 {
        return fallback;
    }
    let mean = |v: &[f32]| v.iter().zip(&live).map(|(a, w)| a * w).sum::<f32>() / wsum;
    let (ml, mrg, myb) = (mean(&l), mean(&rg), mean(&yb));
    let centre = |i: usize| {
        pos2(
            ((i % cols) as f32 + 0.5) / cols as f32,
            ((i / cols) as f32 + 0.5) / rows as f32,
        )
    };
    let neighbours = |i: usize| {
        let (x, y) = ((i % cols) as isize, (i / cols) as isize);
        (-1..=1isize)
            .flat_map(move |dy| (-1..=1isize).map(move |dx| (x + dx, y + dy)))
            .filter(move |&(nx, ny)| nx >= 0 && ny >= 0 && nx < cols as isize && ny < rows as isize)
            .map(move |(nx, ny)| ny as usize * cols + nx as usize)
    };
    let mut raw = vec![0f32; n];
    for i in 0..n {
        if live[i] <= 0. {
            continue;
        }
        let (mut nl, mut nrg, mut nyb, mut nw) = (0., 0., 0., 0.);
        for j in neighbours(i).filter(|&j| j != i && live[j] > 0.) {
            nl += l[j];
            nrg += rg[j];
            nyb += yb[j];
            nw += 1.;
        }
        let local = if nw > 0. {
            (l[i] - nl / nw).abs() + 0.5 * ((rg[i] - nrg / nw).abs() + (yb[i] - nyb / nw).abs())
        } else {
            0.
        };
        let global =
            ((l[i] - ml).powi(2) + 0.6 * ((rg[i] - mrg).powi(2) + (yb[i] - myb).powi(2))).sqrt();
        let c = centre(i);
        let prior = (1. - 0.9 * ((c.x - 0.5).powi(2) + (c.y - 0.45).powi(2))).max(0.35);
        let (x, y) = (i % cols, i / cols);
        let edge = if x == 0 || y == 0 || x + 1 == cols || y + 1 == rows {
            0.7
        } else {
            1.
        };
        let plain = 0.6 * global + local + 0.35 * chroma[i];
        raw[i] = (plain + 0.12 * l[i]) * prior * edge * live[i];
    }
    // Blur into blobs so the focus follows subjects, not single edges.
    let sal: Vec<f32> = (0..n)
        .map(|i| {
            let (s, k) = neighbours(i).fold((0., 0.), |(s, k), j| (s + raw[j], k + 1.));
            s / k
        })
        .collect();
    let mut ranked: Vec<f32> = (0..n).filter(|&i| live[i] > 0.).map(|i| sal[i]).collect();
    ranked.sort_by(f32::total_cmp);
    let top = ranked[ranked.len() * 3 / 4];
    let (mut fx, mut fy, mut fw) = (0., 0., 0.);
    for (i, &s) in sal.iter().enumerate() {
        if s > top && live[i] > 0. {
            let wgt = (s - top) * s;
            let c = centre(i);
            fx += c.x * wgt;
            fy += c.y * wgt;
            fw += wgt;
        }
    }
    if fw > 1e-9 && (fx / fw).is_finite() && (fy / fw).is_finite() {
        pos2((fx / fw).clamp(0.06, 0.94), (fy / fw).clamp(0.06, 0.94))
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn finds_bright_subject_on_the_right() {
        let img = Picture::drawn(320, 180, |x, y| {
            if (220..280).contains(&x) && (40..100).contains(&y) {
                [250, 150, 40, 255]
            } else {
                [22, 24, 28, 255]
            }
        });
        let f = focus(&img);
        assert!(f.x > 0.62 && f.x < 0.9, "{f:?}");
        assert!(f.y > 0.15 && f.y < 0.6, "{f:?}");
    }

    #[test]
    fn letterbox_bars_do_not_pull_focus() {
        let img = Picture::drawn(320, 240, |x, y| match y {
            0..=39 | 200.. => [0, 0, 0, 255],
            _ if (140..180).contains(&x) && (100..140).contains(&y) => [240, 240, 255, 255],
            _ => [90, 100, 120, 255],
        });
        let f = focus(&img);
        assert!((f.y - 0.5).abs() < 0.1, "{f:?}");
    }

    #[test]
    fn black_pictures_are_safe() {
        let f = focus(&Picture::drawn(64, 64, |_, _| [0, 0, 0, 255]));
        assert!(f.x.is_finite() && f.y.is_finite());
        let (h, s, v) = hsv([1., 0., 0.]);
        assert_eq!((h, s, v), (0., 1., 1.));
    }

    fn slot(mib: usize, idle: u64, pending: bool) -> Slot {
        Slot {
            bytes: mib << 20,
            idle: Duration::from_secs(idle),
            pending,
        }
    }

    #[test]
    fn eviction_drops_the_least_recently_used_down_to_the_budget() {
        // 4 x 20 MiB against a 64 MiB budget: one has to go, and it is the oldest.
        let slots = [
            slot(20, 10, false),
            slot(20, 50, false),
            slot(20, 30, false),
            slot(20, 5, false),
        ];
        assert_eq!(evictions(&slots, BUDGET, MAX_ENTRIES), vec![1]);
        // Within budget nothing goes.
        assert!(evictions(&slots[..3], BUDGET, MAX_ENTRIES).is_empty());
        // Further over, the next oldest follows.
        let slots = [
            slot(30, 10, false),
            slot(30, 50, false),
            slot(30, 30, false),
        ];
        assert_eq!(evictions(&slots, BUDGET, MAX_ENTRIES), vec![1]);
        assert_eq!(evictions(&slots, 30 << 20, MAX_ENTRIES), vec![1, 2]);
    }

    #[test]
    fn eviction_keeps_what_is_on_screen_and_pending() {
        // Everything is in use or loading: the cache stays over its budget rather than
        // dropping (and fetching again) a picture the screen is drawing.
        let slots = [slot(40, 0, false), slot(40, 1, false), slot(40, 60, true)];
        assert!(evictions(&slots, BUDGET, MAX_ENTRIES).is_empty());
        // An idle one goes before anything in use.
        let slots = [slot(40, 0, false), slot(40, 3, false), slot(40, 1, false)];
        assert_eq!(evictions(&slots, BUDGET, MAX_ENTRIES), vec![1]);
    }

    #[test]
    fn eviction_caps_the_number_of_entries() {
        // Remembered failures hold no pixels but still count.
        let slots: Vec<Slot> = (0..MAX_ENTRIES as u64 + 3)
            .map(|i| slot(0, 10 + i, false))
            .collect();
        let gone = evictions(&slots, BUDGET, MAX_ENTRIES);
        assert_eq!(gone.len(), 3);
        assert_eq!(gone, vec![MAX_ENTRIES + 2, MAX_ENTRIES + 1, MAX_ENTRIES]);
    }

    /// Regression: a 2400 px backdrop went to the GPU as is, past the 2048 px texture limit of
    /// older TVs, and came out blank (and panicked egui's debug checks).
    #[test]
    fn pictures_shrink_to_the_gpu_texture_limit() {
        assert_eq!(fit_side(2400, 2048), 2048);
        assert_eq!(fit_side(600, 2048), 600);
        assert_eq!(fit_side(2400, 16384), 2400);
        assert_eq!(fit_side(2400, 0), 1);
        let limit = Context::default().input(|i| i.max_texture_side) as u32;
        assert!(fit_side(2400, limit) <= limit);
    }

    #[test]
    fn pictures_are_fetched_at_the_size_they_are_drawn() {
        let tmdb = |s: &str| format!("https://image.tmdb.org/t/p/{s}/abc.jpg");
        // A poster drawn 440 px: the w500 copy, not w780; 300 px: w300.
        assert_eq!(sized_url(&tmdb("w780"), 440), tmdb("w500"));
        assert_eq!(sized_url(&tmdb("w780"), 300), tmdb("w300"));
        assert_eq!(sized_url(&tmdb("original"), 640), tmdb("w780"));
        assert_eq!(sized_url(&tmdb("w1280"), 1280), tmdb("w1280"));
        // Never larger than the address names, never a size TMDB does not have.
        assert_eq!(sized_url(&tmdb("w300"), 440), tmdb("w300"));
        assert_eq!(sized_url(&tmdb("original"), 1920), tmdb("original"));
        // A backdrop on a full HD screen has a size of its own.
        let full = tmdb("w1920_and_h1080_multi_faces");
        assert_eq!(sized_url(&tmdb("w1280"), 1920), full);
        assert_eq!(sized_url(&tmdb("w1280"), 300), tmdb("w300"));
        // Cropped sizes and other hosts stay as they are.
        let face = tmdb("w276_and_h350_face");
        assert_eq!(sized_url(&face, 100), face);
        let other = "https://example.com/t/p/w780/abc.jpg";
        assert_eq!(sized_url(other, 300), other);
        // Cinemeta: large (780 x 1170) to medium (500 x 750) when that covers the box.
        let large = "https://images.metahub.space/poster/large/tt1/img";
        assert_eq!(
            sized_url(large, 440),
            "https://images.metahub.space/poster/medium/tt1/img"
        );
        assert_eq!(sized_url(large, 800), large);
        let room = "https://images.metahub.space/background/medium/tt1/img";
        assert_eq!(sized_url(room, 1280), room);
        assert_eq!(
            sized_url(room, 480),
            "https://images.metahub.space/background/small/tt1/img"
        );
    }

    #[test]
    fn a_full_cache_is_trimmed_when_pictures_arrive() {
        let ctx = Context::default();
        let mut cache = Cache::default();
        let arrive = |cache: &mut Cache, i: usize| {
            // A 2048 x 1536 backdrop: 12 MiB of RGBA, at the default 2048 texture limit.
            let tex = ctx.load_texture(
                "art",
                ColorImage::filled([2048, 1536], C::BLACK),
                Default::default(),
            );
            let key = (format!("https://example.invalid/{i}"), 2400);
            cache.insert(
                &key.0,
                key.1,
                Entry {
                    at: Instant::now(),
                    used: Instant::now(),
                    asked: 0,
                    art: None,
                    pending: true,
                    missing: None,
                },
            );
            cache
                .tx
                .send((key, Ok(((tex, C::BLACK), Scene::default()))))
                .unwrap();
        };
        for i in 0..6 {
            arrive(&mut cache, i);
        }
        cache.collect();
        // Just arrived means just asked for: all six stay, over budget for now.
        assert_eq!(cache.entries(), 6);
        assert!(cache.over && cache.bytes() > BUDGET);
        // Time passes and they scroll away; the next arrival trims the oldest.
        let old = Instant::now() - Duration::from_secs(30);
        for (n, (_, e)) in cache.items.values_mut().flatten().enumerate() {
            e.used = old + Duration::from_millis(n as u64);
        }
        arrive(&mut cache, 6);
        cache.collect();
        assert!(cache.bytes() <= BUDGET, "{} MiB", cache.bytes() >> 20);
        assert_eq!(cache.entries(), 5, "64 MiB holds five of them");
        assert!(cache.entry("https://example.invalid/6", 2400).is_some());
        assert!(!cache.over);
        assert_eq!(cache.scenes.len(), cache.entries());
    }

    #[test]
    fn the_fetch_count_follows_its_entries() {
        let mut cache = Cache::default();
        let entry = |pending| Entry {
            at: Instant::now(),
            used: Instant::now(),
            asked: 0,
            art: None,
            pending,
            missing: (!pending).then_some(Miss::Gone),
        };
        let count = |c: &Cache| {
            c.items
                .values()
                .flatten()
                .filter(|(_, e)| e.pending)
                .count()
        };
        cache.insert("https://example.invalid/a", 300, entry(true));
        cache.insert("https://example.invalid/b", 300, entry(true));
        cache.insert("https://example.invalid/c", 300, entry(false));
        assert_eq!((cache.pending, count(&cache)), (2, 2));
        // A failure replaced by a retry, a fetch replaced by a failure.
        cache.insert("https://example.invalid/c", 300, entry(true));
        cache.insert("https://example.invalid/a", 300, entry(false));
        assert_eq!((cache.pending, count(&cache)), (2, 2));
        // One answers, one is removed.
        cache
            .tx
            .send((("https://example.invalid/b".into(), 300), Err(Miss::Gone)))
            .unwrap();
        cache.collect();
        cache.remove("https://example.invalid/c", 300);
        assert_eq!((cache.pending, count(&cache)), (0, 0));
    }

    /// Regression: a failed picture's clock was its failure time, never refreshed while it was
    /// asked for, so a full cache evicted on-screen failures after two seconds and the next
    /// frame fetched them again: a loop of doomed requests for every broken poster in view.
    #[test]
    fn a_failure_on_screen_is_remembered_not_fetched_again() {
        let ctx = Context::default();
        let mut cache = Cache::default();
        let long_ago = Instant::now() - Duration::from_secs(30);
        // A full cache of idle failures, and one failure still on screen.
        for i in 0..MAX_ENTRIES + 1 {
            cache.insert(
                &format!("https://example.invalid/{i}"),
                300,
                Entry {
                    at: long_ago,
                    used: long_ago,
                    asked: 0,
                    art: None,
                    pending: false,
                    missing: Some(Miss::Gone),
                },
            );
        }
        let shown = "https://example.invalid/0";
        // The page asks for it: still a remembered failure (no new fetch), and in use.
        assert!(cache.get(&ctx, shown, 300).is_none());
        let e = cache.entry(shown, 300).unwrap();
        assert!(!e.pending, "a failure within RETRY is not fetched again");
        assert!(cache.unavailable(shown, 300));
        cache.trim();
        assert!(cache.entry(shown, 300).is_some(), "on screen: not evicted");
        assert_eq!(cache.entries(), MAX_ENTRIES);
    }

    /// Answers every request with `body`; without one it takes connections and never answers.
    fn image_server(body: Option<Vec<u8>>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let Some(body) = &body else {
                    held.push(stream);
                    continue;
                };
                let _ = stream.read(&mut [0; 4096]);
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        base
    }

    /// A server that marks its picture, and answers 304 to who has it: the picture (one colour) and
    /// how often it was asked for and sent.
    fn marking_server(colour: Arc<Mutex<u8>>) -> (String, Arc<Mutex<(u32, u32)>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(Mutex::new((0, 0)));
        let counted = count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let asked: Vec<String> = lines
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .collect();
                let c = *colour.lock().unwrap();
                let mark = format!("\"{c}\"");
                let same = asked.iter().any(|l| {
                    let l = l.to_lowercase();
                    l.starts_with("if-none-match:") && l.ends_with(&mark)
                });
                let mut body = Vec::new();
                if !same {
                    body = Picture::drawn(8, 8, |_, _| [c, c, c, 255]).as_png();
                }
                {
                    let mut n = counted.lock().unwrap();
                    *n = (n.0 + 1, n.1 + u32::from(!same));
                }
                let status = if same { "304 Not Modified" } else { "200 OK" };
                let long = body.len();
                let head = format!(
                    "HTTP/1.1 {status}\r\nETag: {mark}\r\nContent-Length: {long}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (base, count)
    }

    #[test]
    fn a_kept_poster_is_shown_at_once_and_changes_when_its_service_has_another() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = crate::kept::pictures(store.path());
        let colour = Arc::new(Mutex::new(40u8));
        let (base, count) = marking_server(colour.clone());
        let url = format!("{base}/poster.png");
        let places = || Arc::new(task::Semaphore::new(2));
        let source = Source {
            http: Client::builder().build(),
            host: places(),
            slots: places(),
            decodes: places(),
            disk: Some(kept),
        };
        let runtime = task::Runtime::alone();
        let shade = |d: &Decoded| d.0.pixels()[0].r();
        let get = || runtime.block_on(fetch(&source, &url, 300, 4096)).unwrap();
        let days_pass = || {
            let folder = store.path().join("art-cache");
            for file in std::fs::read_dir(folder).unwrap().flatten() {
                let file = std::fs::File::options().write(true).open(file.path());
                let then = std::time::SystemTime::now() - 2 * RENEW;
                file.unwrap().set_modified(then).unwrap();
            }
        };
        let (first, due) = get();
        assert!(shade(&first) == 40 && due.is_none());
        // Young: from the disk, and nobody is asked.
        assert!(get().1.is_none());
        assert_eq!(*count.lock().unwrap(), (1, 1));
        // Old, and still the same: not sent again, and young once more.
        days_pass();
        let (again, due) = get();
        let due = due.expect("to be asked about");
        assert_eq!(shade(&again), 40);
        let ask = |due: Due| load(&source, &url, due.name, Some(due.mark), 300, 4096);
        assert!(runtime.block_on(ask(due)).is_err());
        assert_eq!(*count.lock().unwrap(), (2, 1));
        assert!(get().1.is_none());
        // Another one in its place: it takes over here and on the disk.
        *colour.lock().unwrap() = 200;
        days_pass();
        let due = get().1.expect("to be asked about");
        assert_eq!(
            shade(&runtime.block_on(ask(due)).expect("a newer one")),
            200
        );
        let (kept, due) = get();
        assert!(shade(&kept) == 200 && due.is_none());
        assert_eq!(*count.lock().unwrap(), (3, 2));
    }

    /// One whose place on screen stood empty comes up in it, the rest are there at once.
    #[test]
    fn a_picture_that_was_waited_for_comes_up_in_its_place() {
        let ctx = Context::default();
        let mut cache = Cache {
            allowed: |_| true,
            ..Default::default()
        };
        let picture = || {
            let image = ColorImage::filled([2, 2], C::RED);
            ctx.load_texture("art", image, Default::default())
        };
        let (seen, unseen) = ("https://a.example/seen", "https://a.example/unseen");
        for url in [seen, unseen] {
            let entry = Entry {
                at: Instant::now(),
                used: Instant::now(),
                asked: 0,
                art: None,
                pending: true,
                missing: None,
            };
            cache.insert(url, 300, entry);
        }
        for _ in 0..3 {
            cache.collect();
            assert!(cache.get(&ctx, seen, 300).is_none());
        }
        for url in [seen, unseen] {
            let art = ((picture(), C::RED), Scene::default());
            cache.tx.send(((url.to_owned(), 300), Ok(art))).unwrap();
        }
        cache.collect();
        let [seen, unseen] = [seen, unseen].map(|url| cache.get(&ctx, url, 300).unwrap().0);
        let much = |time: f64| {
            let mut out = [0.; 2];
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let _ = crate::run_headless(&ctx, input, |ui| {
                out = [&seen, &unseen].map(|tex| risen(ui.painter(), tex));
            });
            out
        };
        assert_eq!(much(1.), [0., 1.]);
        let half = much(1. + RISE / 2.)[0];
        assert!(half > 0.5 && half < 1., "{half}");
        assert_eq!(much(1.01 + RISE), [1., 1.]);
        assert!(RISING.with_borrow(Vec::is_empty));
    }

    /// Regression: every server shared five places and one queue of 28, and a saved picture
    /// waited in it too, so one server that never answered left all artwork blank for a minute.
    #[test]
    fn a_server_that_hangs_holds_up_only_its_own_pictures() {
        let png = Picture::drawn(8, 8, |_, _| [200, 40, 40, 255]).as_png();
        let store = veylo_base::temp::folder().unwrap();
        let kept = crate::kept::pictures(store.path());
        let (dead, good) = (image_server(None), image_server(Some(png.clone())));
        // A picture of the dead server that was saved while it still answered.
        let saved = format!("{dead}/saved.png");
        kept.write(&kept_as(&saved, 300), &png);
        let ctx = Context::default();
        let mut cache = Cache {
            disk: Some(kept),
            allowed: |_| true,
            ..Cache::default()
        };
        // Twice what may wait for one server is on the page before anything else.
        let mut wanted: Vec<String> = (0..2 * HOST_PENDING)
            .map(|i| format!("{dead}/{i}.png"))
            .collect();
        wanted.insert(HOST_PENDING - 1, saved.clone());
        wanted.extend((0..10).map(|i| format!("{good}/{i}.png")));
        let started = Instant::now();
        loop {
            // A frame of the page: asks for everything it shows.
            let _ = ctx.run_ui(Default::default(), |_| {});
            cache.collect();
            let shown = wanted
                .iter()
                .filter(|url| cache.get(&ctx, url, 300).is_some())
                .count();
            if shown == 11 {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "{shown} of the 11 pictures that can be had arrived"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(cache.get(&ctx, &saved, 300).is_some());
        assert_eq!(
            cache.hosts.len(),
            1,
            "a server is forgotten when it is done"
        );
        assert_eq!(cache.pending, HOST_PENDING);
    }

    #[test]
    fn a_card_is_kept_at_its_size_when_that_is_worth_it() {
        let picture =
            |w, h, a| ColorImage::filled([w, h], C::from_rgba_unmultiplied(120, 60, 30, a));
        // A WebP poster is kept as the JPEG of what is shown.
        let webp = vec![0x52; 70_000];
        let card = card_file(&picture(293, 440, 255), 440, &webp).unwrap();
        assert!(card.starts_with(&[0xff, 0xd8]) && decode(&card, 440, 4096).is_some());
        // A JPEG that is already its size stays as it came, one far larger does not.
        let jpeg = |n| [vec![0xff, 0xd8], vec![0; n]].concat();
        assert!(card_file(&picture(293, 440, 255), 440, &jpeg(card.len())).is_none());
        assert!(card_file(&picture(293, 440, 255), 440, &jpeg(200_000)).is_some());
        // What shows through, and what fills the screen, is kept as it came.
        assert!(card_file(&picture(293, 440, 90), 440, &webp).is_none());
        assert!(card_file(&picture(1280, 720, 255), 1280, &webp).is_none());
        assert_ne!(
            kept_as("https://a.example/x", 440),
            kept_as("https://a.example/x", 300)
        );
    }

    #[test]
    fn an_address_names_its_server_and_port() {
        assert_eq!(host_of("https://a.example/t/p/w500/x.jpg"), "a.example");
        assert_eq!(host_of("http://127.0.0.1:81?x=/y"), "127.0.0.1:81");
        assert_eq!(host_of("https://a.example"), "a.example");
    }

    /// One address at two sizes is two pictures: each is found, counted and evicted alone,
    /// and the address goes from the map with its last size.
    #[test]
    fn one_address_at_two_sizes_is_kept_apart() {
        let mut cache = Cache::default();
        let at = Instant::now();
        let url = "https://example.invalid/a";
        let e = |pending| Entry {
            at,
            used: at,
            asked: 0,
            art: None,
            pending,
            missing: (!pending).then_some(Miss::Gone),
        };
        cache.insert(url, 300, e(true));
        cache.insert(url, 440, e(false));
        assert_eq!(cache.entries(), 2);
        assert!(cache.entry(url, 300).unwrap().pending);
        assert!(!cache.entry(url, 440).unwrap().pending);
        assert!(
            cache.entry(url, 342).is_none()
                && cache.entry("https://example.invalid/b", 300).is_none()
        );
        // Replacing an entry does not count it twice.
        cache.insert(url, 300, e(false));
        assert_eq!(cache.entries(), 2);
        assert!(
            cache.unavailable(url, 300) && !cache.unavailable("https://example.invalid/b", 300)
        );
        assert!(cache.remove(url, 300).is_some());
        assert!(cache.remove(url, 300).is_none());
        assert_eq!(cache.entries(), 1);
        assert!(cache.items.contains_key(url));
        assert!(cache.remove(url, 440).is_some());
        assert_eq!(cache.entries(), 0);
        assert!(
            cache.items.is_empty(),
            "an address with no sizes left is dropped"
        );
    }

    /// The per-frame lookup of a picture already asked for builds no key: the address is
    /// stored once, however often it is drawn.
    #[test]
    fn asking_again_for_a_known_picture_adds_nothing() {
        let ctx = Context::default();
        let mut cache = Cache::default();
        let at = Instant::now();
        let url = "https://example.invalid/known";
        cache.insert(
            url,
            300,
            Entry {
                at,
                used: at - Duration::from_secs(5),
                asked: 0,
                art: None,
                pending: true,
                missing: None,
            },
        );
        for _ in 0..100 {
            assert!(cache.get(&ctx, url, 300).is_none());
        }
        assert_eq!(cache.entries(), 1);
        assert!(
            cache.entry(url, 300).unwrap().used > at,
            "each ask refreshes the eviction clock"
        );
    }

    #[test]
    fn a_degenerate_rect_draws_the_whole_picture() {
        assert_eq!(cover_uv(1.5, 0., 0.5, 0.5), full());
        assert_eq!(cover_uv(1.5, f32::NAN, 0.5, 0.5), full());
        let uv = cover_uv(2., 1., 0.5, 0.5);
        assert!(
            (uv.center().x - 0.5).abs() < 1e-5 && (uv.width() - 0.5).abs() < 1e-5,
            "{uv:?}"
        );
    }

    #[test]
    fn poster_size_follows_the_display() {
        // A poster of 234 points, lifted by 1.048 under the hand.
        let at = |pixels_per_point: f32| poster_size(234. * 1.048 * pixels_per_point);
        assert_eq!([1., 1.25, 1.5].map(at), [300, 300, 360]);
        assert_eq!([1.75, 2., 3.].map(at), [440, 500, 500]);
    }

    #[test]
    fn trims_transparent_padding() {
        let img = Picture::drawn(100, 50, |x, y| {
            if (60..80).contains(&x) && (10..20).contains(&y) {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 0]
            }
        });
        let out = trim(img);
        assert_eq!((out.wide, out.high), (24, 14));
        let empty = trim(Picture::drawn(30, 10, |_, _| [0; 4]));
        assert_eq!((empty.wide, empty.high), (30, 10));
    }

    fn logo(color: [u8; 3]) -> Picture {
        Picture::drawn(120, 40, |x, y| {
            if (10..110).contains(&x) && (8..32).contains(&y) && x % 12 < 8 {
                [color[0], color[1], color[2], 255]
            } else {
                [0, 0, 0, 0]
            }
        })
    }

    #[test]
    fn judges_logos() {
        let mut bright = logo([240, 230, 200]);
        assert!(judge_logo(&mut bright));
        assert_eq!(bright.points()[10 * 120 + 12][0], 240);
        let mut black = logo([20, 20, 24]);
        assert!(judge_logo(&mut black));
        assert!(
            black.points()[10 * 120 + 12][0] > 200,
            "dark plain logo is inverted"
        );
        let mut navy = logo([10, 20, 90]);
        assert!(
            !judge_logo(&mut navy),
            "dark coloured logo falls back to text"
        );
        let mut opaque = Picture::drawn(60, 20, |_, _| [255; 4]);
        assert!(!judge_logo(&mut opaque));
        let mut speck = Picture::drawn(200, 200, |x, y| {
            [255, 255, 255, if x < 3 && y < 3 { 255 } else { 0 }]
        });
        assert!(!judge_logo(&mut speck));
    }

    #[test]
    fn cover_keeps_the_subject_inside_the_window() {
        // A wide picture on a tall stage: the window follows the subject across.
        let uv = cover_uv(16. / 9., 0.63, 0.8, 0.3);
        assert!(uv.left() > 0.5 && uv.right() <= 1.0001, "{uv:?}");
        assert!((uv.center().x - 0.8).abs() < 0.03, "{uv:?}");
        // A subject at the very edge cannot drag the window off the picture.
        let uv = cover_uv(16. / 9., 0.63, 1., 0.3);
        assert!((uv.right() - 1.).abs() < 1e-4 && uv.left() >= 0., "{uv:?}");
        // A wide stage crops rows only, a third of the spare height above the window.
        let uv = cover_uv(16. / 9., 2.5, 0.5, 0.3);
        assert!(
            (uv.width() - 1.).abs() < 1e-4 && (uv.top() - (1. - uv.height()) * 0.3).abs() < 1e-4,
            "{uv:?}"
        );
        assert_eq!(cover_uv(1., 0., 0.5, 0.5), full());
        assert_eq!(cover_uv(1., 1., f32::NAN, 0.5), full());
    }

    /// Regression: two minutes after a poster had failed, asking for it again took away what stood
    /// in for it until the next failure came.
    #[test]
    fn what_stands_in_for_a_picture_stays_while_it_is_asked_for_again() {
        let ctx = Context::default();
        let mut cache = Cache {
            disk: None,
            allowed: |_| true,
            ..Cache::default()
        };
        let (gone, own) = (
            "https://example.invalid/it.jpg",
            "https://example.invalid/own.jpg",
        );
        let ago = Instant::now() - RETRY - Duration::from_secs(1);
        cache.insert(
            gone,
            300,
            Entry {
                at: ago,
                used: ago,
                asked: 0,
                art: None,
                pending: false,
                missing: Some(Miss::Gone),
            },
        );
        let tex = ctx.load_texture(
            "own",
            ColorImage::filled([4, 4], C::BLUE),
            Default::default(),
        );
        cache.insert(
            own,
            300,
            Entry {
                at: ago,
                used: ago,
                asked: 0,
                art: Some((tex, C::BLUE)),
                pending: false,
                missing: None,
            },
        );
        let raw = veylo_base::json!({"id": "tt1", "type": "movie", "poster": gone,
            "spare_poster": own});
        let film = crate::backend::Media::from_json(&raw, "x").unwrap();
        assert!(cache.poster(&ctx, &film, 300).is_some());
        let asked = cache.entry(gone, 300).unwrap();
        assert!(asked.pending && cache.unavailable(gone, 300));
        assert!(cache.poster(&ctx, &film, 300).is_some());
    }

    #[test]
    fn a_line_that_dropped_says_nothing_of_the_picture() {
        let runtime = task::Runtime::alone();
        let http = Client::builder().build();
        let get = |url: &str| runtime.block_on(download(&http, url, None)).err();
        assert_eq!(get("http://127.0.0.1:1/a.jpg"), Some(Miss::Line));
        let there = image_server(Some(vec![1, 2, 3]));
        assert_eq!(get(&there), None);
        assert!(Miss::Line.lasts() < Miss::Gone.lasts() / 10);
    }

    #[test]
    fn a_film_has_the_memory_of_the_pages() {
        let ctx = Context::default();
        let mut cache = Cache::default();
        let idle = Instant::now() - Duration::from_secs(10);
        let tex = ctx.load_texture(
            "a",
            ColorImage::filled([64, 64], C::RED),
            Default::default(),
        );
        cache.bytes += tex.byte_size();
        cache.insert(
            "https://example.invalid/a",
            300,
            Entry {
                at: idle,
                used: idle,
                asked: 0,
                art: Some((tex, C::RED)),
                pending: false,
                missing: None,
            },
        );
        cache.let_go();
        assert_eq!((cache.bytes(), cache.entries()), (0, 0));
    }
}
