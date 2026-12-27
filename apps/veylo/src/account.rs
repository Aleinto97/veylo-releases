//! Account & Sync for the native app: the state the Settings page draws, over the shared
//! backend (`backend::account`, the same `account.json`, `sync-key.json` and `sync-state.json`
//! the other clients keep). Nothing here writes those files itself; every change goes through
//! the backend's own calls so their schemas and migrations stay in one place.
//!
//! - Browser / QR sign-in (unified across Desktop, Android and TV): creates an ephemeral
//!   Firestore `/links/{id}` offer with a fresh 256-bit AES-GCM key placed in the URL fragment
//!   (`https://<project>.firebaseapp.com/sign-in.html#link=<id>&key=<key>`). On desktop and
//!   Android the system browser opens that page (supporting Google and Email/Password with real
//!   keyboards and password managers); on TV (or any device where you prefer your phone) you scan
//!   the QR code with a phone camera. No local `127.0.0.1` loopback server is used, so Android
//!   background freezing, HTTPS-Only mode, and mixed-content form blocks cannot break sign-in.
//! - Link from another Veylo device: shows a `veylo-link:1:...` QR code / code that a signed-in
//!   Veylo device approves to transfer both the session and the E2EE Recovery Key automatically.
//! - Direct Email/Password: stays available in-app for desktop keyboard sign-in.
//! - Sync: the backend syncs on its own while signed in; Sync now asks for one at once.
//!
//! Tokens, refresh tokens, the Sync Key and sign-in codes/links are never logged; secrets are
//! masked on screen until revealed.
use crate::backend::{self, Account, LinkOffer, PendingLink};
use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

/// How often the signed-in state is read again from the backend while the app runs.
const REFRESH: Duration = Duration::from_millis(1500);
/// How long a shown sign-in offer waits for the browser or other device.
const OFFER_LIFE: Duration = Duration::from_secs(600);
/// How often an active sign-in offer checks Firestore for its sealed answer.
const POLL_STEP: Duration = Duration::from_millis(1500);
const BULLETS: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

// ---------------------------------------------------------------- masking

/// An email with its local part hidden after the first letter: `a•••@example.com`.
pub fn mask_email(email: &str) -> String {
    let email = email.trim();
    match email.split_once('@') {
        Some((local, domain)) => {
            let first: String = local.chars().take(1).collect();
            format!("{first}\u{2022}\u{2022}\u{2022}@{domain}")
        }
        None if email.is_empty() => String::new(),
        None => {
            let first: String = email.chars().take(1).collect();
            format!("{first}\u{2022}\u{2022}\u{2022}")
        }
    }
}

/// A secret (Recovery Key, sign-in code, or relay sign-in URL) as shown before it is revealed:
/// its well-known prefix, a fixed run of bullets (so its length is not given away), and its last
/// four characters.
pub fn mask_secret(secret: &str) -> String {
    let secret = secret.trim();
    if secret.is_empty() {
        return String::new();
    }
    let prefix = if let Some((head, _)) = secret.split_once("#link=") {
        if browser_url_ok(head) {
            format!("{head}#")
        } else {
            String::new()
        }
    } else {
        ["VEYLO-", "veylo-link:1:"]
            .into_iter()
            .find(|p| secret.starts_with(p))
            .unwrap_or("")
            .to_owned()
    };
    let body: Vec<char> = secret[prefix.len()..].chars().collect();
    // Short secrets give nothing away at all.
    let tail: String = if body.len() >= 16 {
        body[body.len() - 4..].iter().collect()
    } else {
        String::new()
    };
    format!("{prefix}{BULLETS}{tail}")
}

/// "Synced just now", "Synced 4 min ago", … for the last finished sync (seconds since 1970).
pub fn synced_label(last: i64, now: i64) -> String {
    if last <= 0 {
        return tr!("Not synced yet").into();
    }
    let ago = (now - last).max(0);
    match ago {
        0..=59 => tr!("Synced just now").into(),
        60..=3599 => tr!("Synced {} min ago", ago / 60),
        3600..=86_399 => tr!("Synced {} h ago", ago / 3600),
        _ => tr!("Synced {} d ago", ago / 86_400),
    }
}

// ---------------------------------------------------------------- QR code

/// A QR code as modules: `width` × `width`, dark where true. Drawn by the view as crisp squares.
#[derive(Clone, Debug, PartialEq)]
pub struct QrMatrix {
    pub width: usize,
    dark: Vec<bool>,
}

impl QrMatrix {
    pub fn new(text: &str) -> Option<Self> {
        let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
        let width = code.width();
        let dark = code
            .to_colors()
            .into_iter()
            .map(|c| c == qrcode::Color::Dark)
            .collect();
        Some(Self { width, dark })
    }
    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.dark[y * self.width + x]
    }
    /// The dark modules of each row as runs `(row, first column, length)`: one rectangle each.
    pub fn runs(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        for y in 0..self.width {
            let mut x = 0;
            while x < self.width {
                if self.dark(x, y) {
                    let start = x;
                    while x < self.width && self.dark(x, y) {
                        x += 1;
                    }
                    out.push((y, start, x - start));
                } else {
                    x += 1;
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------- browser & QR relay

/// Whether `url` may be handed to the system browser: an absolute https address with a host, no
/// user name or password in it, and no spaces or control characters.
pub(crate) fn browser_url_ok(url: &str) -> bool {
    if url.len() > 4096 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| !h.is_empty())
            && u.username().is_empty()
            && u.password().is_none()
    })
}

/// The project's browser sign-in page for a Firestore link offer, with the ephemeral AES-256-GCM
/// key placed in the URL fragment (`#link=<id>&key=<key>`) so browsers never send it over HTTP.
pub fn relay_sign_in_url(project: &str, offer_code: &str) -> Option<String> {
    let project = project.trim();
    if project.is_empty()
        || !project
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    let rest = offer_code.trim().strip_prefix("veylo-link:1:")?;
    let (link, key) = rest.split_once(':')?;
    if link.is_empty()
        || link.len() > 64
        || !link.bytes().all(|b| b.is_ascii_alphanumeric())
        || key.len() != 43
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let url = format!("https://{project}.firebaseapp.com/sign-in.html#link={link}&key={key}");
    browser_url_ok(&url).then_some(url)
}

/// Hands the sign-in page to the system browser. Never silently falls back to a no-op: if the
/// browser cannot be opened, the caller reports it and keeps the QR code and copyable link up.
fn open_in_browser(url: &str) -> Result<()> {
    anyhow::ensure!(browser_url_ok(url), tr!("Not a web address"));
    #[cfg(target_os = "android")]
    {
        crate::android::open_url(url).context(tr!("Couldn't open the browser"))
    }
    #[cfg(not(target_os = "android"))]
    {
        open::that_detached(url).context(tr!("Couldn't open the browser"))
    }
}

/// Copy `text` to the system clipboard on both desktop and Android. False where that did not work,
/// or there is none (an LG).
pub(crate) fn copy_to_clipboard(ctx: &egui::Context, label: &str, text: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android::copy_text(label, text).is_ok()
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = label;
        ctx.copy_text(text.to_owned());
        !cfg!(feature = "webos")
    }
}

/// Read plain text from the Android clipboard (desktop uses standard Ctrl/Cmd+V in `TextEdit`).
#[cfg(target_os = "android")]
pub(crate) fn paste_from_clipboard() -> Option<String> {
    crate::android::paste_text()
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
}

// ---------------------------------------------------------------- state

/// What the account looks like right now, as read from the backend.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// This build was made with the account service's values.
    pub available: bool,
    pub google: bool,
    pub account: Option<Account>,
    /// The account's encrypted data needs another device's Recovery Key here.
    pub key_needed: bool,
    /// This device's key is known to be the account's.
    pub key_verified: bool,
    /// The library here is another account's: what becomes of it is asked first.
    pub library_question: bool,
    pub last_synced: i64,
    /// Goes up when a sync brought something here.
    pub revision: u64,
}

impl Snapshot {
    pub fn read() -> Self {
        let account = backend::account();
        Self {
            available: backend::accounts_available(),
            google: backend::google_available(),
            key_needed: account.is_some() && backend::sync_key_needed(),
            key_verified: account.is_some() && backend::sync_key_verified(),
            library_question: account.is_some() && backend::library_question(),
            last_synced: if account.is_some() {
                backend::last_synced()
            } else {
                0
            },
            revision: backend::library_revision(),
            account,
        }
    }
}

/// The sub-panel open under the account rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Panel {
    #[default]
    Choices,
    /// Unified browser + QR sign-in (works on Desktop, Android and TV without loopback).
    Web,
    /// Direct in-app Email/Password sign-in (mainly for desktop keyboards).
    Email,
    /// Link from an already signed-in Veylo device (transfers session + E2EE Recovery Key).
    Code,
    /// This signed-in device approves another's code or link.
    Sender,
}

/// The one thing in flight, named for the pill it relabels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Google,
    Web,
    SignIn,
    SignUp,
    Reset,
    Sync,
    Recovery,
    Offer,
    Answer,
    Delete,
    Others,
    Library,
}

/// An active sign-in offer (either a browser/phone QR relay or a Veylo device-link code), its
/// QR matrix, and the background wait for the sealed answer in Firestore.
pub struct Shown {
    offer: LinkOffer,
    /// When set, this offer is for `Panel::Web` (`https://<project>.firebaseapp.com/sign-in.html#...`).
    pub web_url: Option<String>,
    pub qr: Option<QrMatrix>,
    pub check: String,
    id: u64,
    stop: Arc<AtomicBool>,
    /// False once the offer was answered or already expired and cleaned up.
    take_down: bool,
}

/// An offer nobody answered is taken down with whatever stops showing it: a new offer, another
/// panel, another account, or the app closing.
impl Drop for Shown {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.take_down {
            backend::cancel_link_soon(self.offer.clone());
        }
    }
}

impl Shown {
    pub fn code(&self) -> &str {
        &self.offer.code
    }
    /// The text shown in the monospace box / copied to clipboard: the web URL for `Panel::Web`,
    /// or the `veylo-link:1:...` code for `Panel::Code`.
    pub fn share_text(&self) -> &str {
        self.web_url.as_deref().unwrap_or(&self.offer.code)
    }
}

/// Whether an offer whose wait ended must still be taken down when it stops showing: not once
/// the other side answered (the backend took it down) nor once it expired (the wait took it
/// down itself before saying so).
fn still_up(answered: bool, gone: bool) -> bool {
    !answered && !gone
}

enum Done {
    SignedIn(Result<Account>, &'static str),
    #[cfg(target_os = "android")]
    GoogleCancelled,
    #[cfg(target_os = "android")]
    GoogleFallback,
    Synced(Result<(usize, usize)>),
    Recovery(Result<(usize, usize)>),
    Reset(Result<()>),
    Offer {
        id: u64,
        web: bool,
        open_browser: bool,
        result: Result<LinkOffer>,
    },
    /// The wait for the browser or other device ended. `gone`: already taken down.
    Linked(u64, Result<Account>, bool),
    Waiting(u64, Option<String>),
    Answered(Result<()>),
    Deleted(Result<()>),
    /// The account's other sign-ins were to be ended.
    Others(Result<backend::Others>),
    /// The other account's library was put away.
    Apart(Result<()>),
}

/// What changed on the last `poll()`, so the app refreshes only what moved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollUpdate {
    /// Library / watched episodes may have changed (reload library and watched state).
    pub library: bool,
    /// Settings or add-ons arrived from sync (reload providers and refresh catalogs).
    pub config: bool,
    /// The whole library is another viewer's now: nothing of the last one stays on screen.
    pub viewer: bool,
}

pub struct AccountState {
    pub snap: Snapshot,
    read_at: Option<Instant>,
    pub panel: Panel,
    pub busy: Option<Busy>,
    pub problem: Option<String>,
    pub note: Option<String>,
    /// A passing hiccup while waiting for the browser or other device.
    pub waiting_note: Option<String>,
    pub email: String,
    pub password: String,
    pub recovery_input: String,
    pub link_input: String,
    pub show_email: bool,
    pub show_key: bool,
    pub show_code: bool,
    pub confirm_delete: bool,
    /// Somebody signs in once more, as this account, to end its other sign-ins.
    others_next: Option<String>,
    pub checked: Option<PendingLink>,
    pub shown: Option<Shown>,
    recovery: Option<(String, String)>,
    /// The last time the Recovery Key could not be read, and for which account: it is asked
    /// for again only after `REFRESH`, not on every frame.
    recovery_failed: Option<(String, Instant)>,
    offers: u64,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    ctx: Option<egui::Context>,
    /// Where the snapshot comes from: the backend in the app; nothing (kept as is) in tests.
    source: Option<fn() -> Snapshot>,
    /// Where the Recovery Key comes from (the backend; a stand-in in tests).
    recovery_source: fn() -> Option<String>,
}

impl Default for AccountState {
    fn default() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            snap: Snapshot::default(),
            read_at: None,
            panel: Panel::Choices,
            busy: None,
            problem: None,
            note: None,
            waiting_note: None,
            email: String::new(),
            password: String::new(),
            recovery_input: String::new(),
            link_input: String::new(),
            show_email: false,
            show_key: false,
            show_code: false,
            confirm_delete: false,
            others_next: None,
            checked: None,
            shown: None,
            recovery: None,
            recovery_failed: None,
            offers: 0,
            tx,
            rx,
            ctx: None,
            source: None,
            recovery_source: backend::sync_recovery_code,
        }
    }
}

/// Words for a failure, never carrying an address or a credential.
fn words(e: &anyhow::Error) -> String {
    let text = backend::redact_diagnostic(&e.to_string());
    if text.trim().is_empty() {
        tr!("Something went wrong. Try again.").into()
    } else {
        text
    }
}

impl AccountState {
    /// Read from the backend (which must be started).
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            snap: Snapshot::read(),
            read_at: Some(Instant::now()),
            ctx: Some(ctx.clone()),
            source: Some(Snapshot::read),
            ..Self::default()
        }
    }

    pub fn signed_in(&self) -> bool {
        self.snap.account.is_some()
    }

    /// The account's name for the hero row, masked until revealed when it is an email.
    pub fn display_name(&self) -> String {
        let Some(a) = &self.snap.account else {
            return String::new();
        };
        if !a.name.trim().is_empty() {
            return a.name.trim().to_owned();
        }
        self.display_email()
    }

    pub fn display_email(&self) -> String {
        let Some(a) = &self.snap.account else {
            return String::new();
        };
        if self.show_email {
            a.email.clone()
        } else {
            mask_email(&a.email)
        }
    }

    pub fn provider_label(&self) -> &'static str {
        match self.snap.account.as_ref().map(|a| a.provider.as_str()) {
            Some("google") => "Google",
            Some("password") => tr!("Email"),
            Some(_) => tr!("Linked device"),
            None => "",
        }
    }

    /// The Recovery Key of the signed-in account, fetched once per account (the backend makes it
    /// on first use). None while the account's data needs another device's key.
    pub fn recovery_code(&mut self) -> Option<String> {
        let uid = self.snap.account.as_ref()?.uid.clone();
        if self.snap.key_needed {
            return None;
        }
        if self.recovery.as_ref().is_none_or(|(u, _)| *u != uid) {
            if self
                .recovery_failed
                .as_ref()
                .is_some_and(|(u, at)| *u == uid && at.elapsed() < REFRESH)
            {
                return None;
            }
            let Some(code) = (self.recovery_source)() else {
                self.recovery_failed = Some((uid, Instant::now()));
                return None;
            };
            self.recovery_failed = None;
            self.recovery = Some((uid, code));
        }
        self.recovery.as_ref().map(|(_, c)| c.clone())
    }

    /// The Recovery Key as the row shows it: masked until revealed.
    pub fn recovery_shown(&mut self) -> Option<String> {
        let show = self.show_key;
        self.recovery_code()
            .map(|c| if show { c } else { mask_secret(&c) })
    }

    /// Called every frame: takes finished work in and reads the backend again now and then.
    pub fn poll(&mut self) -> PollUpdate {
        let mut update = PollUpdate::default();
        while let Ok(done) = self.rx.try_recv() {
            let u = self.apply(done);
            update.library |= u.library;
            update.config |= u.config;
            update.viewer |= u.viewer;
        }
        if self.read_at.is_none_or(|t| t.elapsed() >= REFRESH) {
            update.library |= self.reread();
        }
        if let Some(from) = backend::take_keys_arrived() {
            self.note = Some(if from.trim().is_empty() {
                tr!("Settings and add-ons arrived from your account.").into()
            } else {
                tr!("Settings and add-ons arrived from {from}.")
            });
            update.config = true;
            update.library = true;
        }
        if backend::take_sign_in_ended() {
            update.library |= self.reread();
            self.problem = Some(
                tr!("This device was signed out from another one. Your library stays here.").into(),
            );
        }
        if backend::take_keys_brought() {
            // (Home shows the shelves of an add-on another device installed.)
            (update.config, update.library) = (true, true);
        }
        update
    }

    /// Read the backend again. True when a sync brought something since the last read.
    fn reread(&mut self) -> bool {
        let next = self.source.map_or_else(|| self.snap.clone(), |read| read());
        self.read_at = Some(Instant::now());
        let changed = next.revision != self.snap.revision;
        if next.account.as_ref().map(|a| &a.uid) != self.snap.account.as_ref().map(|a| &a.uid) {
            self.account_changed();
        }
        if next.key_needed && !self.snap.key_needed {
            self.recovery = None;
        }
        self.snap = next;
        changed
    }

    /// Another account (or none): nothing typed or revealed for the last one stays.
    fn account_changed(&mut self) {
        self.show_key = false;
        self.show_email = false;
        self.confirm_delete = false;
        self.password.clear();
        self.recovery_input.clear();
        self.link_input.clear();
        self.checked = None;
        self.recovery = None;
        self.recovery_failed = None;
        self.panel = Panel::Choices;
        self.stop_offer();
    }

    fn apply(&mut self, done: Done) -> PollUpdate {
        let mut update = PollUpdate::default();
        let done_kind = match &done {
            Done::Recovery(_) => Some(Busy::Recovery),
            Done::Synced(_) => Some(Busy::Sync),
            _ => None,
        };
        match done {
            Done::SignedIn(result, how) => {
                self.busy = None;
                match result {
                    Ok(_) => {
                        self.password.clear();
                        self.problem = None;
                        self.note = Some(how.into());
                        self.panel = Panel::Choices;
                        self.reread();
                        self.go_on_ending_others();
                        update.library = true;
                        update.config = true;
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            #[cfg(target_os = "android")]
            Done::GoogleCancelled => {
                self.busy = None;
                self.note = Some(tr!("Sign-in cancelled.").into());
            }
            #[cfg(target_os = "android")]
            Done::GoogleFallback => {
                self.busy = None;
                self.start_web_sign_in(true);
            }
            Done::Synced(result) | Done::Recovery(result) => {
                // Which one finished is the answer's own kind, not whatever is busy now.
                let recovering = matches!(done_kind, Some(Busy::Recovery));
                self.busy = None;
                match result {
                    Ok((took, sent)) => {
                        self.problem = None;
                        if recovering {
                            self.recovery_input.clear();
                            self.recovery = None;
                            self.recovery_failed = None;
                            self.note = Some(tr!("Recovery Key applied ({took} in, {sent} out)."));
                            update.config = true;
                        } else {
                            self.note = Some(if took + sent == 0 {
                                tr!("Everything is up to date.").into()
                            } else {
                                tr!("Synced: {took} in, {sent} out.")
                            });
                        }
                        self.reread();
                        update.library = true;
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Reset(result) => {
                self.busy = None;
                match result {
                    Ok(()) => {
                        self.problem = None;
                        self.note = Some(
                            tr!("Check your email for a link to choose a new password.").into(),
                        );
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Offer {
                id,
                web,
                open_browser,
                result,
            } => {
                let want_panel = if web { Panel::Web } else { Panel::Code };
                if id != self.offers || self.panel != want_panel {
                    // Asked for and then left: the offer goes again.
                    if let Ok(offer) = result {
                        backend::cancel_link_soon(offer);
                    }
                    return update;
                }
                self.busy = None;
                match result {
                    Ok(offer) => {
                        if web {
                            let url = backend::config()
                                .and_then(|c| relay_sign_in_url(c.project, &offer.code));
                            let Some(url) = url else {
                                backend::cancel_link_soon(offer);
                                self.problem = Some(
                                    tr!("Sign-in isn't set up correctly in this build.").into(),
                                );
                                return update;
                            };
                            self.show_offer(id, offer, Some(url.clone()));
                            if open_browser {
                                if let Err(e) = open_in_browser(&url) {
                                    self.problem = Some(tr!(
                                        "{}. Scan the QR code or copy the link instead.",
                                        words(&e)
                                    ));
                                } else {
                                    self.note = Some(
                                        tr!("Finish signing in in your browser — Veylo will pick it up automatically.")
                                            .into(),
                                    );
                                }
                            }
                        } else {
                            self.show_offer(id, offer, None);
                        }
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Waiting(id, hiccup) => {
                if self.shown.as_ref().is_some_and(|s| s.id == id) {
                    self.waiting_note = hiccup;
                }
            }
            Done::Linked(id, result, gone) => {
                let was_web = match self.shown.as_mut() {
                    Some(s) if s.id == id => {
                        s.take_down = still_up(result.is_ok(), gone);
                        s.web_url.is_some()
                    }
                    _ => return update,
                };
                self.shown = None;
                self.waiting_note = None;
                match result {
                    Ok(_) => {
                        self.problem = None;
                        self.note = Some(if was_web {
                            tr!("Signed in.").into()
                        } else {
                            tr!("Device linked and signed in.").into()
                        });
                        self.panel = Panel::Choices;
                        self.reread();
                        self.go_on_ending_others();
                        update.library = true;
                        update.config = true;
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Answered(result) => {
                self.busy = None;
                match result {
                    Ok(()) => {
                        self.problem = None;
                        self.checked = None;
                        self.link_input.clear();
                        self.panel = Panel::Choices;
                        self.note = Some(tr!("Sign-in approved. Check the other device.").into());
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Apart(result) => {
                self.busy = None;
                match result {
                    Ok(()) => {
                        self.problem = None;
                        self.note = Some(tr!("Your own library is here now.").into());
                        (update.library, update.config, update.viewer) = (true, true, true);
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
                self.reread();
            }
            Done::Others(result) => {
                self.busy = None;
                let waited = self.others_next.take();
                match result {
                    Ok(backend::Others::Ended) => {
                        self.problem = None;
                        self.recovery = None;
                        self.reread();
                        self.note = Some(
                            tr!("Every other device is signed out. Your Recovery Key is a new one: keep a copy of it.")
                                .into(),
                        );
                    }
                    // Signed in once more, but with what another device handed over.
                    Ok(backend::Others::SignInFirst) if waited.is_some() => {
                        self.problem = Some(
                            tr!("That sign-in is another device's. Sign out, then sign in here with Google or your email, and try again.")
                                .into(),
                        );
                    }
                    Ok(backend::Others::SignInFirst) => {
                        let me = self.snap.account.as_ref().map(|a| a.uid.clone());
                        backend::sign_out();
                        self.reread();
                        self.account_changed();
                        self.others_next = me;
                        self.problem = None;
                        self.note = Some(
                            tr!("Sign in once more: then every other device is signed out.").into(),
                        );
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
            Done::Deleted(result) => {
                self.busy = None;
                self.confirm_delete = false;
                match result {
                    Ok(()) => {
                        self.problem = None;
                        self.note = Some(tr!("Account deleted.").into());
                        self.reread();
                    }
                    Err(e) => self.problem = Some(words(&e)),
                }
            }
        }
        update
    }

    /// Run `work` on the backend's runtime; its answer comes back through `poll`.
    fn spawn<F>(&mut self, busy: Option<Busy>, work: F)
    where
        F: std::future::Future<Output = Done> + Send + 'static,
    {
        let runtime = match backend::runtime() {
            Ok(r) => r,
            Err(e) => {
                self.problem = Some(words(&e));
                return;
            }
        };
        if busy.is_some() {
            self.busy = busy;
        }
        self.problem = None;
        self.note = None;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        runtime.spawn(async move {
            let _ = tx.send(work.await);
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
    }

    fn idle(&self) -> bool {
        self.busy.is_none()
    }

    // ------------------------------------------------------------ actions

    pub fn open(&mut self, panel: Panel) {
        let next = if self.panel == panel {
            Panel::Choices
        } else {
            panel
        };
        if next != self.panel {
            self.stop_offer();
        }
        self.panel = next;
        self.problem = None;
        self.note = None;
        self.checked = None;
        match next {
            Panel::Web if self.shown.is_none() => self.start_web_sign_in(!crate::is_tv()),
            Panel::Code if self.shown.is_none() => self.new_code(),
            _ => {}
        }
    }

    /// Android: open the native Credential Manager Google account sheet in-app (no browser).
    /// Falls back automatically to the unified browser/QR relay on Android <14 or when no
    /// Google credential provider is available.
    #[cfg(target_os = "android")]
    pub fn google_native(&mut self) {
        if !self.idle() {
            return;
        }
        let Some(client) = backend::config().and_then(|c| c.web_client) else {
            self.problem = Some(tr!("Google sign-in isn't set up in this build.").into());
            return;
        };
        self.stop_offer();
        self.panel = Panel::Choices;
        if crate::android::google_id_token(client).is_err() {
            self.start_web_sign_in(true);
            return;
        }
        self.spawn(Some(Busy::Google), async move {
            for _ in 0..1200 {
                tokio::time::sleep(Duration::from_millis(150)).await;
                match crate::android::account_result() {
                    Some(r) if r.starts_with("token:") => {
                        let token = r["token:".len()..].to_owned();
                        return Done::SignedIn(
                            backend::sign_in_google_token(token).await,
                            tr!("Signed in with Google."),
                        );
                    }
                    Some(r) if r.starts_with("cancel:") => return Done::GoogleCancelled,
                    Some(r) if r.starts_with("fallback:") => return Done::GoogleFallback,
                    Some(r) if r.starts_with("error:") => {
                        let msg = r["error:".len()..].trim();
                        let err = if msg.is_empty() {
                            tr!("Google sign-in didn't work. Try again.").to_owned()
                        } else {
                            tr!("Google sign-in didn't work: {msg}")
                        };
                        return Done::SignedIn(
                            Err(anyhow::anyhow!(err)),
                            tr!("Signed in with Google."),
                        );
                    }
                    _ => {}
                }
            }
            Done::SignedIn(
                Err(anyhow::anyhow!(tr!("Sign-in took too long. Try again."))),
                tr!("Signed in with Google."),
            )
        });
    }

    /// Start the unified browser / QR sign-in flow. When `open_browser` is true (desktop and
    /// Android), opens the system browser as soon as the Firestore offer is created; on TV it
    /// simply shows the QR code for a phone camera.
    pub fn start_web_sign_in(&mut self, open_browser: bool) {
        if self
            .busy
            .is_some_and(|b| !matches!(b, Busy::Web | Busy::Offer))
        {
            return;
        }
        self.stop_offer();
        self.panel = Panel::Web;
        self.offers += 1;
        let id = self.offers;
        self.show_code = false;
        self.spawn(Some(Busy::Web), async move {
            Done::Offer {
                id,
                web: true,
                open_browser,
                result: backend::offer_link().await,
            }
        });
    }

    /// Open the active web sign-in link in the system browser again (for example, if the tab
    /// was closed or blocked).
    pub fn reopen_web_sign_in(&mut self) {
        let Some(url) = self.shown.as_ref().and_then(|s| s.web_url.clone()) else {
            return;
        };
        match open_in_browser(&url) {
            Ok(()) => {
                self.problem = None;
                self.note = Some(
                    tr!("Browser opened — finish signing in there and Veylo will pick it up.")
                        .into(),
                );
            }
            Err(e) => {
                self.problem = Some(tr!(
                    "{}. Scan the QR code or copy the link instead.",
                    words(&e)
                ));
            }
        }
    }

    /// Stop an active browser/QR or device-link wait and return to the sign-in choices.
    pub fn cancel_offer(&mut self) {
        self.stop_offer();
        self.panel = Panel::Choices;
        self.problem = None;
        self.note = Some(tr!("Sign-in cancelled.").into());
    }

    pub fn email_sign_in(&mut self, create: bool) {
        let (email, password) = (self.email.trim().to_owned(), self.password.clone());
        if !self.idle() || email.is_empty() || password.is_empty() {
            return;
        }
        if create {
            self.spawn(Some(Busy::SignUp), async move {
                Done::SignedIn(
                    backend::sign_up(email, password).await,
                    tr!("Account created."),
                )
            });
        } else {
            self.spawn(Some(Busy::SignIn), async move {
                Done::SignedIn(backend::sign_in(email, password).await, tr!("Signed in."))
            });
        }
    }

    pub fn reset_password(&mut self) {
        let email = self.email.trim().to_owned();
        if !self.idle() {
            return;
        }
        if email.is_empty() {
            self.problem = Some(tr!("Type your email first.").into());
            return;
        }
        self.spawn(Some(Busy::Reset), async move {
            Done::Reset(backend::reset_password(email).await)
        });
    }

    /// The library on this device, another account's, joins this one.
    pub fn join_library(&mut self) {
        if self.idle() {
            backend::join_library();
            self.reread();
            self.sync_now();
        }
    }
    /// It is put away, and this account's own takes its place.
    pub fn keep_libraries_apart(&mut self) {
        if self.idle() {
            self.spawn(Some(Busy::Library), async {
                Done::Apart(backend::keep_libraries_apart().await)
            });
        }
    }

    pub fn sync_now(&mut self) {
        if !self.idle() || !self.signed_in() || self.snap.library_question {
            return;
        }
        self.spawn(Some(Busy::Sync), async {
            Done::Synced(backend::sync_now().await)
        });
    }

    pub fn apply_recovery(&mut self) {
        let code = self.recovery_input.trim().to_owned();
        if !self.idle() || code.is_empty() {
            return;
        }
        // Checked here first, so a typo is answered without a round trip.
        if let Err(e) = backend::parse_recovery_code(&code) {
            self.problem = Some(words(&e));
            return;
        }
        self.spawn(Some(Busy::Recovery), async move {
            Done::Recovery(backend::set_sync_recovery_code(&code).await)
        });
    }

    pub fn sign_out(&mut self) {
        if !self.idle() {
            return;
        }
        backend::sign_out();
        self.reread();
        self.account_changed();
        self.problem = None;
        self.note = Some(tr!("Signed out. Your library stays on this device.").into());
    }

    /// Ends the account's sign-ins on every other device. That takes a sign-in of the last
    /// minutes: without one this device is signed out first, and it goes on by itself once
    /// somebody has signed in again.
    pub fn end_others(&mut self) {
        if self.idle() && self.signed_in() && !self.snap.library_question {
            self.spawn(Some(Busy::Others), async {
                Done::Others(backend::end_other_sessions().await)
            });
        }
    }

    fn go_on_ending_others(&mut self) {
        let me = self.snap.account.as_ref().map(|a| &a.uid);
        if self.others_next.is_some() && self.others_next.as_ref() == me {
            self.end_others();
        } else {
            self.others_next = None;
        }
    }

    /// First press arms, second deletes.
    pub fn delete_account(&mut self) {
        if !self.idle() {
            return;
        }
        if !self.confirm_delete {
            self.confirm_delete = true;
            return;
        }
        self.spawn(Some(Busy::Delete), async {
            Done::Deleted(backend::delete_account().await)
        });
    }

    /// A fresh Veylo device-link code (and QR code) for a signed-in Veylo device to answer
    /// (transfers both session and E2EE Recovery Key).
    pub fn new_code(&mut self) {
        if self
            .busy
            .is_some_and(|b| !matches!(b, Busy::Web | Busy::Offer))
        {
            return;
        }
        self.stop_offer();
        self.panel = Panel::Code;
        self.offers += 1;
        let id = self.offers;
        self.show_code = false;
        self.spawn(Some(Busy::Offer), async move {
            Done::Offer {
                id,
                web: false,
                open_browser: false,
                result: backend::offer_link().await,
            }
        });
    }

    fn show_offer(&mut self, id: u64, offer: LinkOffer, web_url: Option<String>) {
        let stop = Arc::new(AtomicBool::new(false));
        let qr_payload = web_url.as_deref().unwrap_or(&offer.code);
        self.shown = Some(Shown {
            qr: QrMatrix::new(qr_payload),
            check: offer.check_code(),
            web_url,
            offer: offer.clone(),
            id,
            stop: stop.clone(),
            take_down: true,
        });
        self.waiting_note = None;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let repaint = move || {
            if let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
        };
        let Ok(runtime) = backend::runtime() else {
            return;
        };
        runtime.spawn(async move {
            let started = Instant::now();
            loop {
                tokio::time::sleep(POLL_STEP).await;
                if stop.load(Ordering::Acquire) {
                    return;
                }
                if started.elapsed() > OFFER_LIFE {
                    backend::cancel_link(&offer).await;
                    let _ = tx.send(Done::Linked(
                        id,
                        Err(anyhow::anyhow!(tr!(
                            "That sign-in request expired. Try again."
                        ))),
                        true,
                    ));
                    repaint();
                    return;
                }
                match backend::take_link(&offer).await {
                    Ok(None) => {}
                    Ok(Some(account)) => {
                        let _ = tx.send(Done::Linked(id, Ok(account), true));
                        repaint();
                        return;
                    }
                    Err(e) if backend::is_transient(&e) => {
                        let _ = tx.send(Done::Waiting(id, Some(words(&e))));
                        repaint();
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        let _ = tx.send(Done::Waiting(id, None));
                    }
                    Err(e) => {
                        let _ = tx.send(Done::Linked(id, Err(e), false));
                        repaint();
                        return;
                    }
                }
            }
        });
    }

    /// Take down an offer nobody answered (its request and the passing account it waited with).
    fn stop_offer(&mut self) {
        // Dropping it stops the wait and takes the offer down.
        self.shown = None;
        self.waiting_note = None;
        if matches!(self.busy, Some(Busy::Offer | Busy::Web)) {
            self.busy = None;
        }
    }

    /// Check another device's code or sign-in link locally and show its verification code;
    /// nothing is sent yet.
    pub fn check_code(&mut self) {
        match backend::parse_pending_link(&self.link_input) {
            Ok(pending) => {
                self.problem = None;
                self.checked = Some(pending);
            }
            Err(e) => {
                self.checked = None;
                self.problem = Some(words(&e));
            }
        }
    }

    /// Send this account's session and Sync Key, sealed for the checked code's device.
    pub fn confirm_code(&mut self) {
        let Some(pending) = self.checked.clone() else {
            return;
        };
        if !self.idle() {
            return;
        }
        self.spawn(Some(Busy::Answer), async move {
            Done::Answered(backend::answer_link(&pending.code).await)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store folder of the test's own, named for VEYLO_DX_DATA (never the owner's store).
    fn isolated_store() -> tempfile::TempDir {
        let dir = tempfile::Builder::new()
            .prefix("veylo-account-test-")
            .tempdir()
            .unwrap();
        assert!(!dir.path().join("library.db").exists());
        dir
    }

    fn signed_in(uid: &str, provider: &str) -> Snapshot {
        Snapshot {
            available: true,
            google: true,
            account: Some(Account {
                uid: uid.into(),
                email: "alex@example.com".into(),
                name: String::new(),
                provider: provider.into(),
            }),
            key_needed: false,
            key_verified: true,
            library_question: false,
            last_synced: 100,
            revision: 0,
        }
    }

    #[test]
    fn emails_are_masked_until_revealed() {
        assert_eq!(
            mask_email("alex@example.com"),
            "a\u{2022}\u{2022}\u{2022}@example.com"
        );
        assert_eq!(mask_email("  é@x.io "), "é\u{2022}\u{2022}\u{2022}@x.io");
        assert_eq!(mask_email("nobody"), "n\u{2022}\u{2022}\u{2022}");
        assert_eq!(mask_email(""), "");
        let mut st = AccountState {
            snap: signed_in("u1", "password"),
            ..AccountState::default()
        };
        assert!(!st.display_name().contains("alex"));
        st.show_email = true;
        assert_eq!(st.display_email(), "alex@example.com");
        assert_eq!(st.provider_label(), "Email");
    }

    #[test]
    fn secrets_keep_only_their_prefix_and_last_four() {
        let key = backend::format_recovery_code(&[7u8; 32]);
        let masked = mask_secret(&key);
        assert!(masked.starts_with("VEYLO-\u{2022}"));
        assert!(masked.ends_with(&key[key.len() - 4..]));
        assert!(!masked.contains(&key[6..key.len() - 4]));
        // Two keys of different lengths look the same length masked.
        let code =
            "veylo-link:1:abcdefghijklmnopqrstuvwx:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let m = mask_secret(code);
        assert!(m.starts_with("veylo-link:1:\u{2022}"));
        assert!(!m.contains("abcdefgh"));
        // A browser relay link keeps the public page path and masks the secret fragment.
        let url = "https://proj-1.firebaseapp.com/sign-in.html#link=abcdefghijklmnopqrstuvwx&key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let mu = mask_secret(url);
        assert!(mu.starts_with("https://proj-1.firebaseapp.com/sign-in.html#\u{2022}"));
        assert!(!mu.contains("abcdefgh"));
        assert_eq!(mask_secret("short"), BULLETS);
        assert_eq!(mask_secret("  "), "");
    }

    #[test]
    fn synced_label_reads_naturally() {
        assert_eq!(synced_label(0, 1000), "Not synced yet");
        assert_eq!(synced_label(990, 1000), "Synced just now");
        assert_eq!(synced_label(1000 - 4 * 60, 1000), "Synced 4 min ago");
        assert_eq!(synced_label(10_000 - 7200, 10_000), "Synced 2 h ago");
        assert_eq!(synced_label(1, 1 + 3 * 86_400), "Synced 3 d ago");
        assert_eq!(synced_label(2000, 1000), "Synced just now");
    }

    #[test]
    fn qr_matrix_is_square_with_finder_patterns() {
        let url = "https://my-project-1.firebaseapp.com/sign-in.html#link=abcdefghijklmnopqrstuvwx&key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let qr = QrMatrix::new(url).unwrap();
        assert!(
            qr.width >= 21 && (qr.width - 21).is_multiple_of(4),
            "{}",
            qr.width
        );
        assert_eq!(qr.dark.len(), qr.width * qr.width);
        let w = qr.width;
        // The three finder patterns: dark 7×7 rings with a dark 3×3 middle and a light ring.
        for (ox, oy) in [(0, 0), (w - 7, 0), (0, w - 7)] {
            for i in 0..7 {
                assert!(qr.dark(ox + i, oy) && qr.dark(ox + i, oy + 6));
                assert!(qr.dark(ox, oy + i) && qr.dark(ox + 6, oy + i));
            }
            assert!(!qr.dark(ox + 1, oy + 1));
            assert!(qr.dark(ox + 3, oy + 3));
        }
        assert!(!(0..7).all(|i| qr.dark(w - 7 + i, w - 7)));
        assert!(!qr.dark(w, 0) && !qr.dark(0, w));
        let covered: usize = qr.runs().iter().map(|r| r.2).sum();
        assert_eq!(covered, qr.dark.iter().filter(|d| **d).count());
        assert_eq!(QrMatrix::new(url), QrMatrix::new(url));
    }

    #[test]
    fn sign_in_results_move_the_state_on() {
        let mut st = AccountState {
            busy: Some(Busy::SignIn),
            password: "secret".into(),
            ..AccountState::default()
        };
        st.apply(Done::SignedIn(
            Err(anyhow::anyhow!("Wrong email or password.")),
            "Signed in.",
        ));
        assert_eq!(st.busy, None);
        assert_eq!(st.problem.as_deref(), Some("Wrong email or password."));
        assert_eq!(st.password, "secret", "kept for another try");

        st.busy = Some(Busy::Sync);
        st.apply(Done::Synced(Ok((0, 0))));
        assert_eq!(st.note.as_deref(), Some("Everything is up to date."));
        st.busy = Some(Busy::Sync);
        st.apply(Done::Synced(Ok((3, 1))));
        assert_eq!(st.note.as_deref(), Some("Synced: 3 in, 1 out."));
        assert_eq!(st.problem, None);

        st.busy = Some(Busy::Recovery);
        st.recovery_input = "VEYLO-x".into();
        st.apply(Done::Recovery(Ok((2, 0))));
        assert!(st.recovery_input.is_empty());
        assert_eq!(
            st.note.as_deref(),
            Some("Recovery Key applied (2 in, 0 out).")
        );

        st.busy = Some(Busy::Answer);
        st.checked = Some(PendingLink {
            code: "c".into(),
            check_code: "123-456".into(),
        });
        st.link_input = "c".into();
        st.panel = Panel::Sender;
        st.apply(Done::Answered(Ok(())));
        assert_eq!(st.checked, None);
        assert!(st.link_input.is_empty());
        assert_eq!(st.panel, Panel::Choices);

        st.busy = Some(Busy::Delete);
        st.confirm_delete = true;
        st.apply(Done::Deleted(Err(anyhow::anyhow!("Not signed in"))));
        assert!(!st.confirm_delete);
        assert_eq!(st.problem.as_deref(), Some("Not signed in"));
    }

    #[test]
    fn a_stale_offer_answer_is_ignored() {
        let mut st = AccountState {
            panel: Panel::Code,
            offers: 2,
            busy: Some(Busy::Offer),
            ..AccountState::default()
        };
        st.apply(Done::Offer {
            id: 1,
            web: false,
            open_browser: false,
            result: Err(anyhow::anyhow!("old")),
        });
        assert_eq!(
            st.problem, None,
            "an older request's answer changes nothing"
        );
        assert_eq!(st.busy, Some(Busy::Offer));
        st.apply(Done::Offer {
            id: 2,
            web: false,
            open_browser: false,
            result: Err(anyhow::anyhow!(
                "Couldn't create a sign-in code. Try again."
            )),
        });
        assert_eq!(st.busy, None);
        assert!(st.problem.is_some());
        assert!(
            !st.apply(Done::Linked(2, Err(anyhow::anyhow!("x")), false))
                .library
        );
    }

    #[test]
    fn switching_panels_cancels_a_pending_offer_instead_of_locking_out() {
        let mut st = AccountState {
            panel: Panel::Web,
            busy: Some(Busy::Web),
            ..AccountState::default()
        };
        st.open(Panel::Email);
        assert_eq!(st.panel, Panel::Email);
        assert_eq!(
            st.busy, None,
            "leaving Web clears Busy::Web so Email works immediately"
        );
        st.cancel_offer();
        assert_eq!(st.panel, Panel::Choices);
    }

    #[test]
    fn another_account_forgets_what_was_typed_and_revealed() {
        let mut st = AccountState {
            snap: signed_in("u1", "google"),
            ..AccountState::default()
        };
        st.show_key = true;
        st.show_email = true;
        st.confirm_delete = true;
        st.recovery_input = "VEYLO-abc".into();
        st.link_input = "veylo-link:1:x:y".into();
        st.panel = Panel::Sender;
        st.recovery = Some(("u1".into(), "VEYLO-k".into()));
        st.account_changed();
        assert!(!st.show_key && !st.show_email && !st.confirm_delete);
        assert!(st.recovery_input.is_empty() && st.link_input.is_empty());
        assert_eq!(st.panel, Panel::Choices);
        assert_eq!(st.recovery, None);
    }

    #[test]
    fn panels_toggle_and_codes_and_links_are_checked_locally() {
        let mut st = AccountState::default();
        st.open(Panel::Email);
        assert_eq!(st.panel, Panel::Email);
        st.open(Panel::Email);
        assert_eq!(st.panel, Panel::Choices);
        st.open(Panel::Sender);
        st.link_input = "hello".into();
        st.check_code();
        assert_eq!(st.checked, None);
        assert_eq!(
            st.problem.as_deref(),
            Some("That isn't a Veylo sign-in code.")
        );
        let key = "A".repeat(43);
        st.link_input = format!("veylo-link:1:abc123:{key}");
        st.check_code();
        let checked = st.checked.clone().unwrap();
        assert_eq!(checked.check_code.len(), 7);
        assert_eq!(&checked.check_code[3..4], "-");
        assert_eq!(st.problem, None);
        // The web relay URL produces the exact same verification code.
        st.link_input =
            format!("https://proj-1.firebaseapp.com/sign-in.html#link=abc123&key={key}");
        st.check_code();
        assert_eq!(st.checked.as_ref().unwrap().check_code, checked.check_code);
        // Email sign-in needs both fields and stays idle without them.
        st.email = "a@b.c".into();
        st.email_sign_in(false);
        assert_eq!(st.busy, None);
        st.email.clear();
        st.reset_password();
        assert_eq!(st.problem.as_deref(), Some("Type your email first."));
    }

    #[test]
    fn a_recovery_answer_is_read_as_one_whatever_is_busy() {
        let mut st = AccountState {
            recovery_input: "VEYLO-x".into(),
            ..AccountState::default()
        };
        st.apply(Done::Recovery(Ok((1, 0))));
        assert!(
            st.recovery_input.is_empty(),
            "the applied key is not kept on screen"
        );
        assert_eq!(
            st.note.as_deref(),
            Some("Recovery Key applied (1 in, 0 out).")
        );
        st.busy = Some(Busy::Recovery);
        st.recovery_input = "VEYLO-y".into();
        st.apply(Done::Synced(Ok((0, 0))));
        assert_eq!(
            st.recovery_input, "VEYLO-y",
            "a background sync answer leaves the typed key"
        );
        assert_eq!(st.note.as_deref(), Some("Everything is up to date."));
    }

    #[test]
    fn an_offer_is_taken_down_once() {
        assert!(
            still_up(false, false),
            "a failure that left the request up takes it down"
        );
        assert!(!still_up(false, true), "expired: already taken down");
        assert!(!still_up(true, true), "answered: the backend took it down");
    }

    #[test]
    fn an_unreadable_recovery_key_is_not_asked_for_every_frame() {
        thread_local!(static ASKED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        fn none() -> Option<String> {
            ASKED.with(|c| c.set(c.get() + 1));
            None
        }
        fn key() -> Option<String> {
            ASKED.with(|c| c.set(c.get() + 1));
            Some("VEYLO-KEY".into())
        }
        let mut st = AccountState {
            snap: signed_in("u1", "google"),
            recovery_source: none,
            ..AccountState::default()
        };
        for _ in 0..5 {
            assert_eq!(st.recovery_code(), None);
        }
        assert_eq!(ASKED.with(|c| c.get()), 1);
        st.snap = signed_in("u2", "google");
        assert_eq!(st.recovery_code(), None);
        assert_eq!(ASKED.with(|c| c.get()), 2);
        st.recovery_failed = None;
        st.recovery_source = key;
        assert_eq!(st.recovery_code().as_deref(), Some("VEYLO-KEY"));
        assert_eq!(st.recovery_code().as_deref(), Some("VEYLO-KEY"));
        assert_eq!(ASKED.with(|c| c.get()), 3);
    }

    #[test]
    fn a_bad_recovery_key_is_refused_before_any_request() {
        let mut st = AccountState {
            snap: signed_in("u1", "google"),
            ..AccountState::default()
        };
        st.recovery_input = "VEYLO-tooshort".into();
        st.apply_recovery();
        assert_eq!(st.busy, None);
        assert!(st.problem.unwrap().contains("wrong length"));
    }

    #[test]
    fn the_session_file_keeps_its_schema() {
        let store = isolated_store();
        let path = store.path().join("account.json");
        let saved = serde_json::json!({"uid":"u1","email":"alex@example.com","name":"","provider":"google","refresh":"r"}).to_string();
        std::fs::write(&path, &saved).unwrap();
        let mut st = AccountState {
            snap: signed_in("u1", "google"),
            ..AccountState::default()
        };
        st.apply(Done::Synced(Err(anyhow::anyhow!(
            "Could not reach the sync service"
        ))));
        st.account_changed();
        drop(st);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        let v: serde_json::Value = serde_json::from_str(&saved).unwrap();
        for k in ["uid", "email", "name", "provider", "refresh"] {
            assert!(v.get(k).is_some(), "{k}");
        }
    }

    #[test]
    fn only_plain_https_addresses_reach_the_browser() {
        assert!(browser_url_ok(
            "https://example-1.firebaseapp.com/sign-in.html#link=abc123&key=AAA"
        ));
        for bad in [
            "http://example.com/",
            "intent://x#Intent;end",
            "javascript:alert(1)",
            "file:///sdcard/x.html",
            "https://user:pw@example.com/",
            "https://",
            "https:",
            "https://example.com/a b",
            "https://example.com/\n",
            " https://example.com/",
            "",
        ] {
            assert!(!browser_url_ok(bad), "{bad:?}");
        }
        assert!(!browser_url_ok(&format!(
            "https://example.com/{}",
            "a".repeat(5000)
        )));
    }

    #[test]
    fn relay_url_puts_ephemeral_key_in_fragment_and_validates_inputs() {
        let key = "A".repeat(43);
        let code = format!("veylo-link:1:abc123XYZ:{key}");
        let url = relay_sign_in_url("my-project-1", &code).unwrap();
        assert_eq!(
            url,
            format!("https://my-project-1.firebaseapp.com/sign-in.html#link=abc123XYZ&key={key}")
        );
        assert!(browser_url_ok(&url));
        assert!(
            !url.contains('?'),
            "key stays in #fragment, never query string"
        );
        assert_eq!(
            relay_sign_in_url(" my-project-1\n", &code).as_deref(),
            Some(url.as_str())
        );
        for bad_proj in ["", "\"quoted\"", "evil.com/x", "a b", "x@y", "proj?x=1"] {
            assert!(relay_sign_in_url(bad_proj, &code).is_none(), "{bad_proj:?}");
        }
        for bad_code in [
            "",
            "hello",
            "veylo-link:1:bad/id:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "veylo-link:1:abc:short",
            "veylo-link:2:abc:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ] {
            assert!(
                relay_sign_in_url("my-project-1", bad_code).is_none(),
                "{bad_code:?}"
            );
        }
    }

    #[test]
    fn a_sync_that_brought_nothing_reloads_nothing() {
        fn later() -> Snapshot {
            Snapshot {
                last_synced: 500,
                ..signed_in("u1", "password")
            }
        }
        fn with_news() -> Snapshot {
            Snapshot {
                revision: 1,
                ..later()
            }
        }
        let mut st = AccountState {
            snap: signed_in("u1", "password"),
            source: Some(later),
            ..AccountState::default()
        };
        assert!(!st.reread());
        st.source = Some(with_news);
        assert!(st.reread());
        assert!(!st.reread(), "once");
    }
}
