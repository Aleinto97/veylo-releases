//! Your Veylo account and the sync between your devices, through Firebase (Authentication and
//! Firestore, called over REST). Every sign-in happens in the app:
//! - email and password;
//! - Google: Android's own account sheet on Android;
//! - the project's sign-in page (firebase/hosting/sign-in.html), in this device's browser or on a
//!   phone that reads the QR code: it answers a request this device made, sealed with a key that
//!   only the code holds;
//! - from another Veylo that is signed in, which answers the same kind of request.
//!
//! What syncs: titles with history (saved, watched, rated, progress), each episode's record
//! (`sync_changes` / `sync_apply`: a title's marks and the place in it each by its own time), and
//! your languages, preferences and add-ons (`users/{uid}/config/keys`).
//!
//! Zero-knowledge E2EE (v3): both watch-history items and `config/keys` are encrypted on-device
//! with AES-256-GCM using a randomly generated 256-bit Sync Key that never leaves your devices
//! in plaintext, and the items' documents are named by a hash made with that key, so that their
//! names do not tell the titles either. QR device linking transfers the Sync Key inside its
//! ephemeral encrypted handshake; email/Google sign-ins on additional devices can enter the
//! Recovery Key once in Settings. Documents that are not sealed with it are nobody's word.
//! The session (refresh token) and Sync Key are kept in the app's private folder (`0600` on Unix)
//! and are never logged. The Sync Key file says which account it belongs to: signing out keeps
//! it, so the same account signing in again finds its data; another account never uses it (the
//! old one is parked under its own name), and only deleting the account deletes its key.
use super::*;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{AcqRel, Acquire},
};

// ---------------------------------------------------------------- configuration

/// The Firebase project and Google sign-in clients a build is made with: release builds get them
/// from the release workflow's secrets, a local build from the environment. Without them, a build
/// has no Account.
pub struct Config {
    pub api_key: &'static str,
    pub project: &'static str,
    /// Google's "web" client: Android's account sheet and the computer's sign-in page ask for a
    /// token for it.
    pub web_client: Option<&'static str>,
}

pub fn config() -> Option<Config> {
    let set = |v: Option<&'static str>| v.filter(|v| !v.trim().is_empty());
    Some(Config {
        api_key: set(option_env!("VEYLO_FIREBASE_API_KEY"))?,
        project: set(option_env!("VEYLO_FIREBASE_PROJECT"))?,
        web_client: set(option_env!("VEYLO_GOOGLE_WEB_CLIENT")),
    })
}

/// Whether this build can sign in at all.
pub fn accounts_available() -> bool {
    config().is_some()
}

/// Google sign-in this device offers: Android's account sheet, or the browser on a computer.
pub fn google_available() -> bool {
    config().is_some_and(|c| c.web_client.is_some())
}

// ---------------------------------------------------------------- session

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Account {
    pub uid: String,
    pub email: String,
    pub name: String,
    pub provider: String,
}

#[derive(Clone, Default)]
struct Session {
    account: Account,
    refresh: String,
    id_token: String,
    expires: i64,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static SESSION_IO: Mutex<()> = Mutex::new(());
static LOADED: OnceLock<()> = OnceLock::new();
static LAST_SYNCED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static SYNC_KEY_NEEDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// This device's key has opened the account's data, or began it.
static KEY_VERIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the library here is another account's, and what becomes of it is still to be said:
/// until then nothing is synced.
static LIBRARY_QUESTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STATE_LOCK: Mutex<()> = Mutex::new(());
static SYNC_KEY_LOCK: Mutex<()> = Mutex::new(());
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Bumped whenever the signed-in session changes (sign-in, sign-out, deletion): a sync that began
/// under an earlier one must not write its progress or take anything in afterwards.
static SESSION_GEN: AtomicU64 = AtomicU64::new(0);
static FORGOTTEN: Mutex<Vec<Value>> = Mutex::new(Vec::new());
/// Counts the syncs that changed something here (see `library_revision`).
static LIBRARY_REVISION: AtomicU64 = AtomicU64::new(0);

fn session_path() -> PathBuf {
    backend().data_dir.join("account.json")
}
const SYNC_KEY_FILE: &str = "sync-key.json";
const STATE_FILE: &str = "sync-state.json";

/// Encode a 32-byte E2EE sync key as a human-copyable recovery code (`VEYLO-...`).
pub fn format_recovery_code(key: &[u8; 32]) -> String {
    format!(
        "VEYLO-{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key)
    )
}

/// Parse a `VEYLO-...` (or raw base64url) 256-bit recovery key.
pub fn parse_recovery_code(raw: &str) -> Result<[u8; 32]> {
    let clean: String = raw.trim().chars().filter(|c| !c.is_whitespace()).collect();
    let body = clean
        .strip_prefix("VEYLO-")
        .or_else(|| clean.strip_prefix("veylo-"))
        .unwrap_or(&clean);
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| anyhow!(tr!("That doesn't look like a valid Veylo recovery key.")))?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!(tr!("That recovery key is the wrong length.")))?;
    Ok(key)
}

/// A Sync Key file as found on disk. A missing file and one that cannot be read are different
/// things: only a missing one may be replaced by a new key.
#[derive(Debug, PartialEq)]
enum KeyFile {
    Found { key: [u8; 32], uid: Option<String> },
    Missing,
    Unreadable(String),
}

fn read_key_file(path: &Path) -> KeyFile {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return KeyFile::Missing,
        Err(e) => return KeyFile::Unreadable(format!("{:?}", e.kind())),
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return KeyFile::Unreadable("not valid JSON".into());
    };
    match v["key"].as_str().and_then(|k| parse_recovery_code(k).ok()) {
        Some(key) => KeyFile::Found {
            key,
            uid: v["uid"]
                .as_str()
                .filter(|u| !u.is_empty())
                .map(str::to_owned),
        },
        None => KeyFile::Unreadable("no valid key in it".into()),
    }
}

/// The key and the account it belongs to (files from before accounts were recorded have none:
/// they belong to whoever was signed in, see `ensure_sync_key_in`).
fn write_key_file(path: &Path, key: &[u8; 32], uid: &str) -> Result<()> {
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key);
    let data = json!({"v": 3, "key": encoded, "uid": uid}).to_string();
    write_private_file(path, data.as_bytes()).context(tr!("Couldn't save the encryption key"))
}

pub(super) fn uid_tag(uid: &str) -> String {
    crate::hex(&Sha256::digest(
        format!("veylo-sync-key-owner\0{uid}").as_bytes(),
    ))[..16]
        .to_owned()
}
/// Where the key of an account that is not the active one waits.
fn parked_key_path(dir: &Path, uid: &str) -> PathBuf {
    dir.join(format!("sync-key.{}.json", uid_tag(uid)))
}
/// The key an account had before a Recovery Key replaced it.
fn previous_key_path(dir: &Path) -> PathBuf {
    dir.join("sync-key.prev.json")
}

/// This account's Sync Key in `dir`. The active file's key if the file is this account's (or
/// from before files recorded their account); else one parked for the account earlier; else a
/// new one, which an account with encrypted cloud data asks to replace with its Recovery Key.
/// A file that cannot be read is an error, never replaced: it may hold the only copy of the key.
fn ensure_sync_key_in(dir: &Path, uid: &str) -> Result<[u8; 32]> {
    let active = dir.join(SYNC_KEY_FILE);
    match read_key_file(&active) {
        KeyFile::Unreadable(why) => anyhow::bail!(tr!(
            "Couldn't read this device's encryption key ({why}). It was left untouched."
        )),
        KeyFile::Found { key, uid: owner } => {
            match owner {
                None => {
                    let _ = write_key_file(&active, &key, uid);
                    return Ok(key);
                }
                Some(o) if o == uid => return Ok(key),
                // Another account's key is parked under its own name, never overwritten.
                Some(o) => write_key_file(&parked_key_path(dir, &o), &key, &o)?,
            }
        }
        KeyFile::Missing => {}
    }
    let parked = parked_key_path(dir, uid);
    match read_key_file(&parked) {
        KeyFile::Found { key, .. } => {
            write_key_file(&active, &key, uid)?;
            let _ = std::fs::remove_file(&parked);
            return Ok(key);
        }
        KeyFile::Unreadable(why) => anyhow::bail!(tr!(
            "Couldn't read this account's saved encryption key ({why}). It was left untouched."
        )),
        KeyFile::Missing => {}
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|_| anyhow!(tr!("Couldn't generate an encryption key")))?;
    write_key_file(&active, &key, uid)?;
    Ok(key)
}

/// Make `key` this account's Sync Key (a Recovery Key from another device, or the one a linked
/// device handed over). The key it replaces is backed up first, so a wrong entry loses nothing.
fn replace_sync_key_in(dir: &Path, key: &[u8; 32], uid: &str) -> Result<()> {
    let active = dir.join(SYNC_KEY_FILE);
    match read_key_file(&active) {
        KeyFile::Found {
            key: old,
            uid: owner,
        } => {
            let owner = owner.unwrap_or_else(|| uid.to_owned());
            if old == *key && owner == uid {
                return write_key_file(&active, key, uid);
            }
            let backup = if owner == uid {
                previous_key_path(dir)
            } else {
                parked_key_path(dir, &owner)
            };
            write_key_file(&backup, &old, &owner)
                .context(tr!("Couldn't back up the current encryption key first"))?;
        }
        KeyFile::Unreadable(_) => {
            // Keep whatever is there too, as bytes, before it is replaced.
            if let Ok(raw) = std::fs::read(&active) {
                let _ = write_private_file(&dir.join("sync-key.unreadable.json"), &raw);
            }
        }
        KeyFile::Missing => {}
    }
    write_key_file(&active, key, uid)
}

/// Delete everything kept of an account's Sync Key (only when the account itself is deleted).
fn remove_sync_key_in(dir: &Path, uid: &str) {
    if let KeyFile::Found { uid: owner, .. } = read_key_file(&dir.join(SYNC_KEY_FILE)) {
        if owner.as_deref().is_none_or(|o| o == uid) {
            let _ = std::fs::remove_file(dir.join(SYNC_KEY_FILE));
        }
    }
    let _ = std::fs::remove_file(parked_key_path(dir, uid));
    if let KeyFile::Found { uid: owner, .. } = read_key_file(&previous_key_path(dir)) {
        if owner.as_deref().is_none_or(|o| o == uid) {
            let _ = std::fs::remove_file(previous_key_path(dir));
        }
    }
}

fn ensure_sync_key(uid: &str) -> Result<[u8; 32]> {
    let _guard = SYNC_KEY_LOCK.lock();
    ensure_sync_key_in(&backend().data_dir, uid)
}

/// Tells one key from another without telling anything of it.
fn key_tag(key: &[u8; 32]) -> String {
    let mut told = Sha256::new();
    told.update(b"veylo-sync-key-tag\0");
    told.update(key);
    crate::hex(&told.finalize())[..16].to_owned()
}

/// The key the account goes on with: `old`, or a new one when that is the key of the sign-ins
/// that were ended (`State::renewing`).
fn key_to_go_on_with(
    dir: &Path,
    uid: &str,
    old: [u8; 32],
    renewing: Option<&str>,
) -> Result<[u8; 32]> {
    if renewing != Some(key_tag(&old).as_str()) {
        return Ok(old);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|_| anyhow!(tr!("Couldn't generate an encryption key")))?;
    replace_sync_key_in(dir, &key, uid)?;
    Ok(key)
}

/// The current device's E2EE Recovery Key (generated on first use when signed in). None while
/// the account's encrypted data needs another key, and until this one was tried on it: a key made
/// here that opens nothing would be the wrong one to write down or to hand on.
pub fn sync_recovery_code() -> Option<String> {
    let uid = account()?.uid;
    if sync_key_needed() || !sync_key_verified() {
        return None;
    }
    ensure_sync_key(&uid).ok().map(|k| format_recovery_code(&k))
}

/// True when the account has v3 encrypted cloud data that this device's current key couldn't open.
pub fn sync_key_needed() -> bool {
    SYNC_KEY_NEEDED.load(std::sync::atomic::Ordering::Relaxed)
}
/// Whether this device's key is known to be the account's.
pub fn sync_key_verified() -> bool {
    KEY_VERIFIED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Replace this device's local Sync Key with a Recovery Key from another device and trigger sync.
/// Verifies the candidate key against existing v3 cloud data BEFORE replacing `sync-key.json`, and
/// backs the old key up.
pub async fn set_sync_recovery_code(code: &str) -> Result<(usize, usize)> {
    let key = parse_recovery_code(code)?;
    let _one = SYNCING.lock().await;
    let gen = SESSION_GEN.load(Acquire);
    let (token, uid) = id_token().await?;
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    if let Some(doc) = get_doc(&token, format!("{base}/users/{uid}/config/keys")).await? {
        if matches!(open_keys_payload(&key, &doc["fields"]), KeysOpen::WrongKey) {
            anyhow::bail!(tr!(
                "That Recovery Key doesn't match this account's encrypted data."
            ));
        }
    }
    let sample = list_items(&token, &uid, None, None, 1).await?;
    if sample
        .iter()
        .any(|(_, fields)| open_item_fields(fields, &key) == ItemOpen::WrongKey)
    {
        anyhow::bail!(tr!(
            "That Recovery Key doesn't match this account's encrypted data."
        ));
    }
    anyhow::ensure!(
        SESSION_GEN.load(Acquire) == gen,
        tr!("You were signed out.")
    );
    {
        let _k = SYNC_KEY_LOCK.lock();
        replace_sync_key_in(&backend().data_dir, &key, &uid)?;
    }
    SYNC_KEY_NEEDED.store(false, std::sync::atomic::Ordering::Relaxed);
    // Reset sync cursors atomically while holding SYNCING so encrypted cloud items and keys are re-read with the new key.
    let mut st = state_for(&uid);
    st.taken_until = None;
    st.taken_doc = None;
    st.keys_hash.clear();
    st.keys_updated = 0;
    st.keys_addons = None;
    st.keys_prefs = None;
    st.key_verified = false;
    anyhow::ensure!(
        save_state_checked(&state_path(), gen, &st),
        tr!("You were signed out.")
    );
    sync_now_locked().await
}

fn load_session() {
    LOADED.get_or_init(|| {
        let v: Value = std::fs::read_to_string(session_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let refresh = s(&v, "refresh");
        if !refresh.is_empty() && config().is_some() {
            let account = Account {
                uid: s(&v, "uid"),
                email: s(&v, "email"),
                name: s(&v, "name"),
                provider: s(&v, "provider"),
            };
            let uid = account.uid.clone();
            look_at_library(&uid);
            if let Ok(mut slot) = SESSION.lock() {
                *slot = Some(Session {
                    account,
                    refresh,
                    ..Session::default()
                });
            }
            let st = load_state();
            if st.uid.is_empty() || st.uid == uid {
                LAST_SYNCED.store(st.last, std::sync::atomic::Ordering::Relaxed);
                KEY_VERIFIED.store(st.key_verified, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
}

fn save_session(session: Option<&Session>) {
    let path = session_path();
    match session {
        Some(x) => {
            let a = &x.account;
            let data = json!({"uid":a.uid,"email":a.email,"name":a.name,"provider":a.provider,"refresh":x.refresh}).to_string();
            let _ = write_private_file(&path, data.as_bytes());
        }
        // Signing out forgets the session and the sync progress, never the Sync Key: the same
        // account signing in again needs it to open its data. Only deleting the account removes it.
        None => clear_session_files(path.parent().unwrap_or(Path::new("."))),
    }
}

fn clear_session_files(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("account.json"));
    let _ = std::fs::remove_file(dir.join(STATE_FILE));
}

/// The signed-in account, if any.
pub fn account() -> Option<Account> {
    load_session();
    SESSION.lock().ok()?.as_ref().map(|x| x.account.clone())
}

/// The library on this device was last another account's: whoever signed in is asked whether it
/// joins theirs (`join_library`) or is put away (`keep_libraries_apart`).
pub fn library_question() -> bool {
    LIBRARY_QUESTION.load(std::sync::atomic::Ordering::Relaxed)
}
/// (Versions before 0.26 did not write whose it is: the Sync Key they left says so.)
fn library_owner(dir: &Path) -> Option<String> {
    libraries::owner_in(dir).or_else(|| match read_key_file(&dir.join(SYNC_KEY_FILE)) {
        KeyFile::Found { uid, .. } => uid,
        _ => None,
    })
}
/// Notes whether `uid` finds somebody else's library here. Before their key takes the place of
/// the one that tells.
fn look_at_library(uid: &str) -> bool {
    let dir = &backend().data_dir;
    let other = library_owner(dir).filter(|owner| owner != uid);
    if let Some(owner) = &other {
        libraries::set_owner_in(dir, owner);
    }
    LIBRARY_QUESTION.store(other.is_some(), std::sync::atomic::Ordering::Relaxed);
    other.is_some()
}

/// What is on this device goes into the account that is signed in now.
pub fn join_library() {
    let Some(me) = account() else { return };
    libraries::set_owner_in(&backend().data_dir, &me.uid);
    LIBRARY_QUESTION.store(false, std::sync::atomic::Ordering::Relaxed);
    sync_soon();
}

/// The other account's library, add-ons and taste are put away until it is back; this one starts
/// with its own.
pub async fn keep_libraries_apart() -> Result<()> {
    let me = account().context(tr!("Not signed in"))?;
    let _one = SYNCING.lock().await;
    flush_progress().await;
    let done = on_runtime(async move {
        tokio::task::spawn_blocking(move || -> Result<()> {
            let dir = &backend().data_dir;
            let Some(owner) = library_owner(dir).filter(|owner| *owner != me.uid) else {
                return Ok(());
            };
            flush_writes();
            backend()
                .core
                .reopen(dir, || libraries::swap_in(dir, &owner, &me.uid))?;
            forget_personal();
            libraries::set_owner_in(dir, &me.uid);
            Ok(())
        })
        .await?
    })
    .await?;
    done?;
    LIBRARY_QUESTION.store(false, std::sync::atomic::Ordering::Relaxed);
    library_changed();
    sync_soon();
    Ok(())
}
/// What is held in memory of the files that just changed hands.
fn forget_personal() {
    forget_track_prefs();
    forget_aside();
    trail_reload();
    clear_title_meta_cache();
    forget_sources();
}

fn set_session(session: Session) -> Account {
    let account = session.account.clone();
    look_at_library(&account.uid);
    {
        let _io = SESSION_IO.lock();
        // Anything still running for the earlier session must not touch this one's files.
        SESSION_GEN.fetch_add(1, AcqRel);
        LAST_SYNCED.store(0, std::sync::atomic::Ordering::Relaxed);
        KEY_VERIFIED.store(false, std::sync::atomic::Ordering::Relaxed);
        save_session(Some(&session));
        if let Ok(mut slot) = SESSION.lock() {
            *slot = Some(session);
        }
    }
    start_sync();
    sync_soon();
    // Pull synced library, API keys and add-ons right away on sign-in.
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(async {
            if let Err(e) = sync_now().await {
                dev_log(&format!("sync: {e}"));
            }
        });
    }
    account
}

// ---------------------------------------------------------------- Firebase Authentication

/// What Firebase's errors mean, in the app's words.
fn auth_error(code: &str) -> String {
    let code = code.split([' ', ':']).next().unwrap_or(code);
    match code {
        "EMAIL_EXISTS" => tr!("An account with this email already exists. Sign in instead."),
        "INVALID_LOGIN_CREDENTIALS" | "INVALID_PASSWORD" | "EMAIL_NOT_FOUND" => {
            tr!("Wrong email or password.")
        }
        "INVALID_EMAIL" => tr!("That email address doesn't look right."),
        "WEAK_PASSWORD" => tr!("Choose a password of at least 6 characters."),
        "MISSING_PASSWORD" => tr!("Type a password."),
        "USER_DISABLED" => tr!("This account has been disabled."),
        "TOO_MANY_ATTEMPTS_TRY_LATER" => tr!("Too many attempts. Try again in a few minutes."),
        "TOKEN_EXPIRED" | "USER_NOT_FOUND" | "INVALID_REFRESH_TOKEN" | "INVALID_ID_TOKEN" => {
            tr!("You were signed out. Sign in again.")
        }
        "CREDENTIAL_TOO_OLD_LOGIN_AGAIN" => tr!("For security, sign in again first, then retry."),
        "OPERATION_NOT_ALLOWED" | "CONFIGURATION_NOT_FOUND" => {
            tr!("This sign-in method isn't turned on for Veylo's accounts yet.")
        }
        _ => tr!("Couldn't reach Veylo's accounts. Check your connection and try again."),
    }
    .to_owned()
}

/// The service was not reached, or its answer broke off. `slow`: there was no more time, which a
/// smaller request may cure.
#[derive(Debug)]
struct Unreached {
    slow: bool,
}
impl std::fmt::Display for Unreached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&auth_error(""))
    }
}
impl std::error::Error for Unreached {}
fn unreached(e: &reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(Unreached {
        slow: e.is_timeout(),
    })
}
fn was_slow(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Unreached>().is_some_and(|u| u.slow)
}

/// The service says what time it is in every answer. A device whose own clock is far off stamps
/// its changes by that, or they would lose to older ones made elsewhere (or win over newer).
fn note_clock(headers: &reqwest::header::HeaderMap) {
    let date = headers.get(reqwest::header::DATE);
    let date = date.and_then(|d| httpdate::parse_http_date(d.to_str().ok()?).ok());
    let secs = date.and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok());
    if let Some(secs) = secs {
        Core::set_server_time(secs.as_secs() as i64);
    }
}

/// A request that must be over within so long, headers and body together.
const SHORT: Duration = Duration::from_secs(20);
/// A page of titles, or a batch of them on its way up, on a slow line.
const LONG: Duration = Duration::from_secs(60);

/// One POST: its status and answer. Failing to reach the service is an error here, and so is an
/// answer that says it went well and cannot be read: taken for an empty one, a page of titles
/// that broke off would count as "nothing new".
async fn post_raw(url: String, body: Value, token: Option<String>) -> Result<(u16, Value)> {
    post_within(url, body, token, SHORT).await
}
async fn post_within(
    url: String,
    body: Value,
    token: Option<String>,
    limit: Duration,
) -> Result<(u16, Value)> {
    on_runtime(async move {
        let mut req = backend().http.post(url).json(&body).timeout(limit);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let response = req.send().await.map_err(|e| unreached(&e))?;
        note_clock(response.headers());
        let status = response.status();
        match response.json().await {
            Ok(v) => Ok((status.as_u16(), v)),
            Err(e) if status.is_success() => Err(unreached(&e)),
            Err(_) => Ok((status.as_u16(), Value::Null)),
        }
    })
    .await?
}

fn answer(status: u16, v: Value) -> Result<Value> {
    if (200..300).contains(&status) {
        Ok(v)
    } else {
        Err(anyhow!(
            "{}",
            v["error"]["message"]
                .as_str()
                .or(v[0]["error"]["message"].as_str())
                .unwrap_or("")
                .to_owned()
        ))
    }
}

async fn post(url: String, body: Value, token: Option<String>) -> Result<Value> {
    let (status, v) = post_raw(url, body, token).await?;
    answer(status, v)
}

/// After a 401 the cached ID token is dropped (revoked, or past its time by the server's clock)
/// and a fresh one asked for. None if the token is not the session's, or none could be had.
async fn token_after_401(refused: &str) -> Option<String> {
    {
        let mut slot = SESSION.lock().ok()?;
        let session = slot.as_mut()?;
        if session.id_token == refused {
            session.expires = 0;
        }
    }
    id_token()
        .await
        .ok()
        .map(|(t, _)| t)
        .filter(|t| t != refused)
}

/// A POST with the session's token: refused with 401, it is made once more with a fresh token.
async fn post_session_raw(
    url: String,
    body: Value,
    token: &str,
    limit: Duration,
) -> Result<(u16, Value)> {
    let own = Some(token.to_owned());
    let (status, v) = post_within(url.clone(), body.clone(), own, limit).await?;
    if status == 401 {
        if let Some(fresh) = token_after_401(token).await {
            return post_within(url, body, Some(fresh), limit).await;
        }
    }
    Ok((status, v))
}

async fn post_session(url: String, body: Value, token: &str, limit: Duration) -> Result<Value> {
    let (status, v) = post_session_raw(url, body, token, limit).await?;
    answer(status, v)
}

async fn identity(method: &str, body: Value) -> Result<Value> {
    let c = config().context(tr!("Accounts aren't set up in this build"))?;
    post(
        format!(
            "https://identitytoolkit.googleapis.com/v1/accounts:{method}?key={}",
            c.api_key
        ),
        body,
        None,
    )
    .await
    .map_err(|e| anyhow!(auth_error(&e.to_string())))
}

/// A session from an Authentication answer (sign-up, sign-in or Google).
fn session_from(v: &Value, provider: &str) -> Result<Session> {
    let refresh = s(v, "refreshToken");
    anyhow::ensure!(!refresh.is_empty(), auth_error(""));
    Ok(Session {
        account: Account {
            uid: s(v, "localId"),
            email: s(v, "email"),
            name: s(v, "displayName"),
            provider: provider.into(),
        },
        refresh,
        id_token: s(v, "idToken"),
        expires: now_secs()
            + v["expiresIn"]
                .as_str()
                .and_then(|x| x.parse().ok())
                .unwrap_or(3600)
            - 60,
    })
}

/// Create an account with email and password, signed in.
pub async fn sign_up(email: String, password: String) -> Result<Account> {
    let v = identity(
        "signUp",
        json!({"email":email.trim(),"password":password,"returnSecureToken":true}),
    )
    .await?;
    Ok(set_session(session_from(&v, "password")?))
}

/// Sign in with email and password.
pub async fn sign_in(email: String, password: String) -> Result<Account> {
    let v = identity(
        "signInWithPassword",
        json!({"email":email.trim(),"password":password,"returnSecureToken":true}),
    )
    .await?;
    Ok(set_session(session_from(&v, "password")?))
}

/// Email a link to choose a new password.
pub async fn reset_password(email: String) -> Result<()> {
    identity(
        "sendOobCode",
        json!({"requestType":"PASSWORD_RESET","email":email.trim()}),
    )
    .await
    .map(|_| ())
}

/// Sign in with a Google ID token, which Android's account sheet gives.
#[cfg(target_os = "android")]
pub async fn sign_in_google_token(id_token: String) -> Result<Account> {
    let post_body: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("id_token", &id_token)
        .append_pair("providerId", "google.com")
        .finish();
    let v = identity(
        "signInWithIdp",
        json!({"postBody":post_body,
        "requestUri":"http://localhost","returnIdpCredential":true,"returnSecureToken":true}),
    )
    .await?;
    Ok(set_session(session_from(&v, "google")?))
}

fn random_text(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    let _ = getrandom::fill(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// A fresh ID token for the session (refreshed when it is about to expire).
async fn id_token() -> Result<(String, String)> {
    load_session();
    let current = SESSION
        .lock()
        .ok()
        .and_then(|x| x.clone())
        .context(tr!("Not signed in"))?;
    if !current.id_token.is_empty() && current.expires > now_secs() {
        return Ok((current.id_token, current.account.uid));
    }
    let _refreshing = REFRESH_LOCK.lock().await;
    let current = SESSION
        .lock()
        .ok()
        .and_then(|x| x.clone())
        .context(tr!("Not signed in"))?;
    if !current.id_token.is_empty() && current.expires > now_secs() {
        return Ok((current.id_token, current.account.uid));
    }
    let c = config().context(tr!("Accounts aren't set up in this build"))?;
    let refresh = current.refresh.clone();
    let expected_uid = current.account.uid.clone();
    let api = c.api_key;
    let v: Result<Value> = on_runtime(async move {
        let response = backend()
            .http
            .post(format!(
                "https://securetoken.googleapis.com/v1/token?key={api}"
            ))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh.as_str()),
            ])
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|_| anyhow!(tr!("Could not reach the account service")))?;
        let ok = response.status().is_success();
        let v: Value = response.json().await.unwrap_or_default();
        if ok {
            Ok(v)
        } else {
            Err(anyhow!("{}", v["error"]["message"].as_str().unwrap_or("")))
        }
    })
    .await?;
    let v = match v {
        Ok(v) => v,
        Err(e) => {
            // Refused for good (the account was deleted, or signed out everywhere): signed out here,
            // only if the session hasn't already changed to another account.
            let code = e.to_string();
            if [
                "TOKEN_EXPIRED",
                "USER_NOT_FOUND",
                "INVALID_REFRESH_TOKEN",
                "USER_DISABLED",
            ]
            .iter()
            .any(|c| code.starts_with(c))
            {
                let _io = SESSION_IO.lock();
                let same_session = SESSION
                    .lock()
                    .ok()
                    .and_then(|s| {
                        s.as_ref()
                            .map(|x| x.account.uid == expected_uid && x.refresh == current.refresh)
                    })
                    .unwrap_or(false);
                if same_session {
                    forget_session_locked();
                }
            }
            anyhow::bail!(auth_error(&code));
        }
    };
    let mut next = current.clone();
    next.id_token = s(&v, "id_token");
    next.refresh = Some(s(&v, "refresh_token"))
        .filter(|r| !r.is_empty())
        .unwrap_or(next.refresh);
    next.expires = now_secs()
        + v["expires_in"]
            .as_str()
            .and_then(|x| x.parse().ok())
            .unwrap_or(3600)
        - 60;
    let out = (next.id_token.clone(), next.account.uid.clone());
    // Never resurrect a session that was signed out or replaced while the refresh request was in flight.
    // Hold SESSION_IO across both the memory update and save_session so sign-out cannot race the disk write.
    let updated = {
        let _io = SESSION_IO.lock();
        let still_same = if let Ok(mut slot) = SESSION.lock() {
            let matches = slot
                .as_ref()
                .is_some_and(|s| s.account.uid == expected_uid && s.refresh == current.refresh);
            if matches {
                *slot = Some(next.clone());
                true
            } else {
                false
            }
        } else {
            false
        };
        if still_same {
            save_session(Some(&next));
        }
        still_same
    };
    anyhow::ensure!(updated, "Not signed in");
    Ok(out)
}

fn forget_session_locked() {
    // First, so a sync in flight sees it before anything else changes: its progress and what it
    // took are not for the next session.
    SESSION_GEN.fetch_add(1, AcqRel);
    if let Ok(mut slot) = SESSION.lock() {
        *slot = None;
    }
    if let Ok(mut f) = FORGOTTEN.lock() {
        f.clear();
    }
    LAST_SYNCED.store(0, std::sync::atomic::Ordering::Relaxed);
    SYNC_KEY_NEEDED.store(false, std::sync::atomic::Ordering::Relaxed);
    KEY_VERIFIED.store(false, std::sync::atomic::Ordering::Relaxed);
    LIBRARY_QUESTION.store(false, std::sync::atomic::Ordering::Relaxed);
    save_session(None);
}

fn forget_session() {
    let _io = SESSION_IO.lock();
    forget_session_locked();
}

/// Sign out on this device (the account and the other devices stay).
pub fn sign_out() {
    forget_session();
}

/// What an ID token says: when its sign-in was made (`auth_time`), when it was issued and ends.
fn claims(id_token: &str) -> Option<Value> {
    let part = id_token.split('.').nth(1)?.trim_end_matches('=');
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part)
        .ok()?;
    serde_json::from_slice(&claims).ok()
}
/// When the sign-in behind an ID token was made, by the service's clock.
pub(super) fn signed_in_at(id_token: &str) -> Option<i64> {
    claims(id_token)?["auth_time"].as_i64()
}

/// How long ago (seconds) the sign-in behind an ID token was made, None when it doesn't say.
/// `expires` is when this device renews the token (a minute before its end). The service's
/// times and this device's are each compared only with their own, so a wrong clock here is no
/// matter.
fn sign_in_age(id_token: &str, expires: i64, now: i64) -> Option<i64> {
    let claims = claims(id_token)?;
    let at = |k: &str| claims[k].as_i64();
    let (signed_in, issued, ends) = (at("auth_time")?, at("iat")?, at("exp")?);
    let received = expires + 60 - (ends - issued);
    Some((issued - signed_in) + (now - received).max(0))
}
/// When this device renews the session's token.
fn token_expires() -> i64 {
    let slot = SESSION.lock().ok();
    slot.and_then(|s| s.as_ref().map(|x| x.expires))
        .unwrap_or(0)
}

/// Firebase deletes an account only within five minutes of a sign-in; clearing the account's
/// data first takes some of them.
const DELETE_WITHIN_SECS: i64 = 240;

/// What came of ending the account's other sign-ins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Others {
    Ended,
    /// The sign-in here is not of the last minutes: it has to be the newest there is.
    SignInFirst,
}

/// Ends every other sign-in of the account, wherever it is: a television that was sold, a
/// computer that was lost, whoever got hold of a session. The rules refuse sign-ins older than
/// this device's from then on, and everything in the account is sealed anew with a key none of
/// them has (its Recovery Key is another one then). They keep what they had.
pub async fn end_other_sessions() -> Result<Others> {
    let gen = SESSION_GEN.load(Acquire);
    let (token, uid) = id_token().await?;
    let age = sign_in_age(&token, token_expires(), now_secs());
    if !age.is_some_and(|age| age <= DELETE_WITHIN_SECS) {
        return Ok(Others::SignInFirst);
    }
    // (Signing in began a sync, which may take a while.)
    let _one = SYNCING.lock().await;
    still_signed_in(gen)?;
    // Everything comes here first: what is in the account goes, and is sent again from here.
    sync_now_locked().await?;
    still_signed_in(gen)?;
    let (token, _) = id_token().await?;
    let signed_in = signed_in_at(&token).context(auth_error(""))?;
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    commit(&token, vec![access_write(&base, &uid, signed_in)]).await?;
    // Whatever stops it from here on, the next sync goes on with it.
    let mut st = state_for(&uid);
    st.send_all_again();
    st.renewing = Some(key_tag(&ensure_sync_key(&uid)?));
    anyhow::ensure!(
        save_state_checked(&state_path(), gen, &st),
        tr!("You were signed out.")
    );
    sync_now_locked().await?;
    Ok(Others::Ended)
}

/// Sign-ins made before `signed_in` are over (`firestore.rules` goes by this document).
fn access_write(base: &str, uid: &str, signed_in: i64) -> Value {
    json!({"update": {
        "name": access_path(base, uid),
        "fields": {"valid_after": {"integerValue": signed_in.to_string()}},
    }})
}
fn access_path(base: &str, uid: &str) -> String {
    format!("{base}/users/{uid}/config/access")
}
/// Whether that document (its fields) ends a sign-in made at `signed_in`.
fn ends_sign_in(access: &Value, signed_in: i64) -> bool {
    let after = access["valid_after"]["integerValue"].as_str();
    after
        .and_then(|t| t.parse::<i64>().ok())
        .is_some_and(|after| signed_in < after)
}

/// This device's sign-in was ended from another one.
static ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether that happened, told once.
pub fn take_sign_in_ended() -> bool {
    ENDED.swap(false, std::sync::atomic::Ordering::Relaxed)
}
/// A sync failed for another reason than the line: another device may have ended this sign-in.
/// Then it is over here too, and true.
async fn was_ended() -> bool {
    let asked = async {
        let (token, uid) = id_token().await.ok()?;
        let access = get_doc(&token, access_path(&documents()?, &uid))
            .await
            .ok()??;
        Some(ends_sign_in(&access["fields"], signed_in_at(&token)?))
    };
    let ended = asked.await.unwrap_or(false);
    if ended {
        forget_session();
        ENDED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    ended
}

/// Delete the account and everything synced to it, then sign out. This device's library stays.
/// Waits for a sync in progress first, so nothing is written to the account while it is deleted;
/// this is also the only place the Sync Key is deleted.
pub async fn delete_account() -> Result<()> {
    let _one = SYNCING.lock().await;
    let gen = SESSION_GEN.load(Acquire);
    let (token, uid) = id_token().await?;
    // Asked before anything is deleted: refused at the end, the account would stay, emptied.
    anyhow::ensure!(
        sign_in_age(&token, token_expires(), now_secs())
            .is_none_or(|age| age <= DELETE_WITHIN_SECS),
        tr!("For security, sign out and sign in again, then delete the account within a few minutes. Nothing was deleted.")
    );
    // Whatever stops this half way (no connection, the app closed), the next sync puts this
    // device's library back in the account: it is still there, and other devices count on it.
    let mut st = state_for(&uid);
    st.send_all_again();
    anyhow::ensure!(
        save_state_checked(&state_path(), gen, &st),
        tr!("You were signed out.")
    );
    // The synced titles first: a deleted account can't reach them any more.
    delete_items(&token, &uid).await?;
    if let Some(base) = documents() {
        // Synced keys & add-ons config document (Firestore delete is idempotent if absent).
        commit(
            &token,
            vec![json!({"delete": format!("{base}/users/{uid}/config/keys")})],
        )
        .await?;
        // (Not there as a rule, and nothing of anybody's.)
        let _ = commit(&token, vec![json!({"delete": access_path(&base, &uid)})]).await;
        // Diagnostic reports are the account's too, but clearing them is best effort: whatever
        // is refused or unreachable here must never stop the account itself from being deleted.
        // (The rules know no other collections; the old key hand-off requests are gone.)
        'reports: loop {
            let Ok(Some(list)) = get_doc(
                &token,
                format!("{base}/users/{uid}/diagnostics?pageSize=300"),
            )
            .await
            else {
                break;
            };
            let writes: Vec<Value> = list["documents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["name"].as_str())
                .map(|n| json!({"delete": n}))
                .collect();
            if writes.is_empty() || commit(&token, writes).await.is_err() {
                break 'reports;
            }
        }
    }
    // A fresh token: the clean-up above may have taken a while.
    let (token, _) = id_token().await?;
    identity("delete", json!({"idToken":token})).await?;
    forget_session();
    {
        let _k = SYNC_KEY_LOCK.lock();
        remove_sync_key_in(&backend().data_dir, &uid);
    }
    Ok(())
}

/// Every synced title and episode of the account goes.
async fn delete_items(token: &str, uid: &str) -> Result<()> {
    loop {
        let docs = list_items(token, uid, None, None, 300).await?;
        if docs.is_empty() {
            return Ok(());
        }
        let gone = docs.iter().map(|(name, _)| json!({"delete": name}));
        commit(token, gone.collect()).await?;
    }
}

// ---------------------------------------------------------------- Firestore

fn documents() -> Option<String> {
    config().map(|c| format!("projects/{}/databases/(default)/documents", c.project))
}

pub(super) fn documents_pub() -> Option<String> {
    documents()
}
pub(super) async fn id_token_pub() -> Result<(String, String)> {
    id_token().await
}
pub(super) async fn commit_pub(token: &str, writes: Vec<Value>) -> Result<()> {
    commit(token, writes).await
}
pub(super) fn random_id_pub(bytes: usize) -> String {
    random_text(bytes).replace(['-', '_'], "x")
}
pub(super) async fn anon_sign_up_pub() -> Result<Value> {
    identity("signUp", json!({"returnSecureToken": true})).await
}
pub(super) async fn anon_delete_pub(token: &str) -> Result<Value> {
    identity("delete", json!({"idToken": token})).await
}

/// Firestore refuses a request past 10 MiB (and past 500 writes): batches stay far below both.
const COMMIT_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Strictly below list_items' 300-doc page size, so a batch sharing one server REQUEST_TIME
/// never spans across a GREATER_THAN pagination boundary.
const COMMIT_MAX_WRITES: usize = 200;
/// The rules refuse a sealed field past 256 KiB, and one refused write fails its whole commit
/// (the same rows would then be retried for ever): a row sealing to more than this is left out.
const MAX_SEALED_BYTES: usize = 240 * 1024;

/// How many of the writes that are left go in the next batch: at most `most`, and about
/// `COMMIT_MAX_BYTES * most / COMMIT_MAX_WRITES` bytes. One write bigger than that goes alone.
fn next_batch<'a>(left: impl Iterator<Item = &'a Value>, most: usize) -> usize {
    let room = COMMIT_MAX_BYTES * most / COMMIT_MAX_WRITES;
    let (mut count, mut bytes) = (0, 0);
    for w in left.take(most) {
        bytes += w.to_string().len();
        if count > 0 && bytes > room {
            break;
        }
        count += 1;
    }
    count
}

/// Writes that go in one request now: fewer after one took too long, more again after a quick one.
static BATCH: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(COMMIT_MAX_WRITES);
const BATCH_MIN: usize = 5;

/// Sends `writes` in batches the line can carry, in order. `sent` hears of each batch that is in
/// the account (so many writes): what comes after an interruption goes on from there.
async fn commit_each(
    token: &str,
    writes: &[Value],
    mut sent: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    let url = format!("https://firestore.googleapis.com/v1/{base}:commit");
    let mut left = writes;
    while !left.is_empty() {
        let most = BATCH.load(Relaxed);
        let (now, later) = left.split_at(next_batch(left.iter(), most));
        let began = std::time::Instant::now();
        match post_session(url.clone(), json!({"writes":now}), token, LONG).await {
            Ok(_) => {}
            // (What the service took although the answer was late is written again, the same.)
            Err(e) if was_slow(&e) && now.len() > BATCH_MIN => {
                BATCH.store((now.len() / 3).max(BATCH_MIN), Relaxed);
                continue;
            }
            Err(e) => return Err(e),
        }
        if began.elapsed() < LONG / 10 {
            BATCH.store((most * 2).min(COMMIT_MAX_WRITES), Relaxed);
        }
        sent(now.len())?;
        left = later;
    }
    Ok(())
}
async fn commit(token: &str, writes: Vec<Value>) -> Result<()> {
    commit_each(token, &writes, |_| Ok(())).await
}

/// Build the Firestore structuredQuery for paginated item listing using a composite
/// `(synced, __name__)` cursor so equal server timestamps across a page boundary are never skipped.
fn items_query(since: Option<&str>, after_doc: Option<&str>, limit: usize) -> Value {
    let mut query = json!({
        "from": [{"collectionId": "items"}],
        "orderBy": [
            {"field": {"fieldPath": "synced"}},
            {"field": {"fieldPath": "__name__"}},
        ],
        "limit": limit,
    });
    match (since, after_doc) {
        (Some(t), Some(doc)) => {
            query["startAt"] = json!({
                "values": [{"timestampValue": t}, {"referenceValue": doc}],
                "before": false,
            });
        }
        (Some(t), None) => {
            query["where"] = json!({"fieldFilter":{"field":{"fieldPath":"synced"},"op":"GREATER_THAN","value":{"timestampValue":t}}});
        }
        _ => {}
    }
    query
}

/// The account's synced documents changed after `(since, after_doc)` (the server's time), oldest
/// first: (document name, its fields).
async fn list_items(
    token: &str,
    uid: &str,
    since: Option<&str>,
    after_doc: Option<&str>,
    limit: usize,
) -> Result<Vec<(String, Value)>> {
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    let query = items_query(since, after_doc, limit);
    let v = post_session(
        format!("https://firestore.googleapis.com/v1/{base}/users/{uid}:runQuery"),
        json!({"structuredQuery":query}),
        token,
        LONG,
    )
    .await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let doc = &r["document"];
            Some((doc["name"].as_str()?.to_owned(), doc["fields"].clone()))
        })
        .collect())
}

/// Documents asked for at once: fewer on a line that did not bring a page in its time.
static PAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(PAGE_MAX);
const PAGE_MAX: usize = 300;
const PAGE_MIN: usize = 20;

/// The next page after `(since, after_doc)`, as big as the line lets it be; true with the last one.
async fn next_page(
    token: &str,
    uid: &str,
    since: Option<&str>,
    after_doc: Option<&str>,
) -> Result<(Vec<(String, Value)>, bool)> {
    use std::sync::atomic::Ordering::Relaxed;
    loop {
        let size = PAGE.load(Relaxed);
        match list_items(token, uid, since, after_doc, size).await {
            Ok(docs) => {
                let last = docs.len() < size;
                return Ok((docs, last));
            }
            Err(e) if was_slow(&e) && size > PAGE_MIN => {
                PAGE.store((size / 3).max(PAGE_MIN), Relaxed);
            }
            Err(e) => return Err(e),
        }
    }
}

/// An already sealed row as a document write, plus the server's timestamp.
fn sealed_write(base: &str, uid: &str, id: &str, sealed: String) -> Value {
    json!({
        "update": {
            "name": format!("{base}/users/{uid}/items/{id}"),
            "fields": {
                "sealed": {"stringValue": sealed},
                "v": {"integerValue": "3"},
            }
        },
        "updateTransforms": [{"fieldPath": "synced", "setToServerValue": "REQUEST_TIME"}]
    })
}

/// A synced row as an end-to-end encrypted document write (AES-256-GCM with the user's 256-bit
/// Sync Key), plus the server's timestamp. A row too big for the rules to accept is an error.
#[cfg(test)]
fn item_write(base: &str, uid: &str, id: &str, data: &Value, sync_key: &[u8; 32]) -> Result<Value> {
    let sealed = seal(sync_key, data.to_string().as_bytes())?;
    anyhow::ensure!(
        sealed.len() <= MAX_SEALED_BYTES,
        "A synced row is too large"
    );
    Ok(sealed_write(base, uid, id, sealed))
}

/// The write for one row, or None when even without its bulkiest parts (synopsis, episode
/// list) it seals to more than the rules accept: such a row is left out, so that it cannot make
/// every commit that carries it fail.
fn fitting_item_write(
    base: &str,
    uid: &str,
    id: &str,
    data: &Value,
    sync_key: &[u8; 32],
) -> Result<Option<Value>> {
    let mut data = data.clone();
    for attempt in 0..2 {
        let sealed = seal(sync_key, data.to_string().as_bytes())?;
        if sealed.len() <= MAX_SEALED_BYTES {
            return Ok(Some(sealed_write(base, uid, id, sealed)));
        }
        match data.get_mut("meta").and_then(Value::as_object_mut) {
            Some(meta) if attempt == 0 => {
                meta.remove("videos");
                meta.remove("description");
            }
            _ => break,
        }
    }
    Ok(None)
}

#[derive(Debug, PartialEq)]
enum ItemOpen {
    Ok(Value),
    WrongKey,
    /// Not sealed with the account's key: plain text, or marked with the version before it (0.13,
    /// November 2026). Whoever holds a session could have put it there: nobody's word.
    Empty,
}

fn version_of(fields: &Value) -> Option<i64> {
    fields["v"]["integerValue"].as_str()?.parse().ok()
}

fn open_item_fields(fields: &Value, sync_key: &[u8; 32]) -> ItemOpen {
    let sealed = fields["sealed"]["stringValue"].as_str();
    let Some(sealed) = sealed.filter(|_| version_of(fields).unwrap_or(3) >= 3) else {
        return ItemOpen::Empty;
    };
    match open_sealed(sync_key, sealed).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        Some(v) => ItemOpen::Ok(v),
        None => ItemOpen::WrongKey,
    }
}

/// The name of a row's document: a hash made with the account's key. Made from the title alone,
/// as earlier versions did, anybody who sees the names could tell the titles by hashing a public
/// list of them.
fn item_name(sync_key: &[u8; 32], row_key: &str) -> String {
    use ring::hmac::{sign, Key, HMAC_SHA256};
    // A key of its own, so that the one that seals is used for nothing else.
    let naming = sign(&Key::new(HMAC_SHA256, sync_key), b"veylo-item-names-v4");
    let name = sign(&Key::new(HMAC_SHA256, naming.as_ref()), row_key.as_bytes());
    crate::hex(name.as_ref())[..40].to_owned()
}
/// How the documents of an account are named: 0 as earlier versions did, 4 as `item_name` does.
const ITEM_NAMES: i64 = 4;

// ---------------------------------------------------------------- sync

/// Where sync is up to: the last local change sent (seconds, this device's clock), the last
/// server change taken, the (key, time) of rows exchanged lately so none is sent back, and the
/// hash/timestamp of the last keys & add-ons snapshot synced with the account. It belongs to one
/// account (`uid`): progress made for another is never used.
#[derive(Default)]
struct State {
    /// The account this progress is for (empty in files from before it was recorded).
    uid: String,
    sent_until: i64,
    media_sent_until: i64,
    playback_sent_until: i64,
    taken_until: Option<String>,
    taken_doc: Option<String>,
    seen: BTreeMap<String, i64>,
    known: std::collections::BTreeSet<String>,
    forgotten: Vec<Value>,
    last: i64,
    keys_hash: String,
    keys_updated: i64,
    /// The add-ons (`addons::link_tag`) in the last keys & add-ons snapshot synced; None when
    /// an earlier version synced it.
    keys_addons: Option<Vec<String>>,
    /// The languages and preferences in it: what differs from them was changed on this device.
    keys_prefs: Option<Value>,
    /// Add-ons of the account this device could not install yet.
    addons_pending: Vec<String>,
    key_verified: bool,
    /// Rows of which this device had something newer than the account when it took them (their
    /// key, and what names them to the core): what came of the two goes back.
    again: BTreeMap<String, Value>,
    /// Documents still named as earlier versions did (`ITEM_NAMES`), to be taken down.
    old_names: std::collections::BTreeSet<String>,
    names: i64,
    /// The other sign-ins were ended while the key of this tag (`key_tag`) was the account's:
    /// what it holds goes, and comes back sealed with a new one.
    renewing: Option<String>,
}

impl State {
    /// This progress as account `uid`'s: a file from before accounts were recorded is taken as
    /// the signed-in account's own; progress made for another account starts over.
    fn bound_to(mut self, uid: &str) -> State {
        if !self.uid.is_empty() && self.uid != uid {
            return State {
                uid: uid.to_owned(),
                ..State::default()
            };
        }
        self.uid = uid.to_owned();
        self
    }

    /// `snapshot` is now both here and in the account, saved at `updated`.
    fn keys_synced(&mut self, snapshot: &Value, updated: i64) {
        self.keys_hash = keys_digest(snapshot);
        self.keys_updated = updated;
        self.keys_prefs = Some(json!({
            "stream_language": snapshot["stream_language"],
            "prefs": snapshot["prefs"],
        }));
        self.keys_addons = Some(
            snapshot["addons"]["urls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|u| u.as_str().map(crate::addons::link_tag))
                .collect(),
        );
    }

    /// Everything here is to be sent (again): the account's copy of it is going.
    fn send_all_again(&mut self) {
        self.sent_until = 0;
        self.media_sent_until = 0;
        self.playback_sent_until = 0;
        self.taken_until = None;
        self.taken_doc = None;
        self.seen.clear();
        self.again.clear();
        self.old_names.clear();
        self.keys_hash.clear();
        self.keys_updated = 0;
        self.keys_addons = None;
        self.keys_prefs = None;
    }

    /// `row` (as `sync_apply` names it) is to be sent whatever the cursors say.
    fn send_again(&mut self, row: &Value) {
        let video = row["video_id"].as_str();
        let mut name = json!({"type":row["type"],"id":row["id"],"addon_url":row["addon_url"]});
        let kind = if let Some(video) = video {
            name["video_id"] = json!(video);
            "p"
        } else {
            "m"
        };
        name["t"] = json!(kind);
        self.again.insert(row_key(&name), name);
    }
}

fn state_path() -> PathBuf {
    backend().data_dir.join(STATE_FILE)
}

/// Sync progress from its saved form. A device clock that was ahead once must never freeze
/// sending for good, so the cursors are never later than now.
fn parse_state(v: &Value, now: i64) -> State {
    let last = v["last"].as_i64().unwrap_or(0);
    let keys_hash = s(v, "keys_hash");
    let sent_until = v["sent_until"].as_i64().unwrap_or(0).min(now);
    // Legacy state files stored one shared `sent_until` cursor; if upgrading from that format,
    // rescan both tables from 0 once (deduplicated against `seen`) so rows skipped by a newer
    // playback timestamp are recovered.
    let split_cursors =
        v.get("media_sent_until").is_some() && v.get("playback_sent_until").is_some();
    let media_sent_until = if split_cursors {
        v["media_sent_until"].as_i64().unwrap_or(0).min(now)
    } else {
        0
    };
    let playback_sent_until = if split_cursors {
        v["playback_sent_until"].as_i64().unwrap_or(0).min(now)
    } else {
        0
    };
    let texts = |k: &str| -> Vec<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    };
    State {
        uid: s(v, "uid"),
        sent_until,
        media_sent_until,
        playback_sent_until,
        taken_until: v["taken_until"].as_str().map(str::to_owned),
        taken_doc: v["taken_doc"].as_str().map(str::to_owned),
        seen: v["seen"]
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, t)| Some((k.clone(), t.as_i64()?)))
                    .collect()
            })
            .unwrap_or_default(),
        known: v["known"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|k| k.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        forgotten: v["forgotten"].as_array().cloned().unwrap_or_default(),
        last,
        key_verified: v["key_verified"].as_bool().unwrap_or(!keys_hash.is_empty()),
        keys_hash,
        keys_updated: v["keys_updated"].as_i64().unwrap_or(0),
        keys_addons: v["keys_addons"].is_array().then(|| texts("keys_addons")),
        keys_prefs: Some(&v["keys_prefs"]).filter(|p| p.is_object()).cloned(),
        addons_pending: texts("addons_pending"),
        again: v["again"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, row)| (k.clone(), row.clone()))
            .collect(),
        old_names: texts("old_names").into_iter().collect(),
        names: v["names"].as_i64().unwrap_or(0),
        renewing: v["renewing"].as_str().map(str::to_owned),
    }
}

/// (A file that cannot be read is progress lost, no more: everything is compared again.)
fn load_state_unlocked() -> State {
    let v = read_json(&state_path()).ok().flatten().unwrap_or_default();
    parse_state(&v, Core::now())
}

fn load_state() -> State {
    let _guard = STATE_LOCK.lock();
    load_state_unlocked()
}

/// The saved progress as account `uid`'s.
fn state_for(uid: &str) -> State {
    load_state().bound_to(uid)
}

fn state_json(st: &State, forgotten: &[Value]) -> Value {
    // Only the newest exchanged rows are worth remembering.
    let mut seen: Vec<(&String, &i64)> = st.seen.iter().collect();
    seen.sort_by_key(|(_, t)| std::cmp::Reverse(**t));
    let seen: serde_json::Map<String, Value> = seen
        .into_iter()
        .take(5000)
        .map(|(k, t)| (k.clone(), json!(t)))
        .collect();
    json!({
        "uid": st.uid,
        "sent_until": st.media_sent_until.min(st.playback_sent_until),
        "media_sent_until": st.media_sent_until,
        "playback_sent_until": st.playback_sent_until,
        "taken_until": st.taken_until,
        "taken_doc": st.taken_doc,
        "seen": seen,
        "known": st.known,
        "forgotten": forgotten,
        "last": st.last,
        "keys_hash": st.keys_hash,
        "keys_updated": st.keys_updated,
        "keys_addons": st.keys_addons,
        "keys_prefs": st.keys_prefs,
        "addons_pending": st.addons_pending,
        "key_verified": st.key_verified,
        "again": st.again,
        "old_names": st.old_names,
        "names": st.names,
        "renewing": st.renewing,
    })
}

/// What was last written where, but for the time of the sync, and that time: a sync that changed
/// nothing else writes nothing (hundreds of kilobytes every two minutes, on a television's
/// flash), and only now and then the time.
static STATE_WRITTEN: Mutex<Option<(PathBuf, String, i64)>> = Mutex::new(None);
const STATE_TIME_SECS: i64 = 3600;

fn write_state_to(path: &Path, st: &State) {
    // Merge any tombstones queued while a sync was in flight so they are never clobbered.
    let mut forgotten = st.forgotten.clone();
    if let Ok(pending) = FORGOTTEN.lock() {
        for item in pending.iter() {
            if !forgotten.contains(item) {
                forgotten.push(item.clone());
            }
        }
    }
    LAST_SYNCED.store(st.last, std::sync::atomic::Ordering::Relaxed);
    KEY_VERIFIED.store(st.key_verified, std::sync::atomic::Ordering::Relaxed);
    let mut state = state_json(st, &forgotten);
    state["last"].take();
    let mark = keys_digest(&state);
    let mut written = STATE_WRITTEN.lock().unwrap_or_else(|p| p.into_inner());
    let same = |(p, m, last): &(PathBuf, String, i64)| {
        p == path && *m == mark && (st.last - last).abs() < STATE_TIME_SECS && path.exists()
    };
    if written.as_ref().is_some_and(same) {
        return;
    }
    state["last"] = json!(st.last);
    if write_private_file(path, state.to_string().as_bytes()).is_ok() {
        *written = Some((path.to_owned(), mark, st.last));
    }
}

fn save_state_unlocked(st: &State) {
    write_state_to(&state_path(), st);
}

/// Save sync progress, unless the session changed since `gen` (sign-out, another sign-in,
/// deletion): a sync still running after that must not bring the old account's progress back.
/// The check and the write happen under the session lock that sign-out also takes.
fn save_state_checked(path: &Path, gen: u64, st: &State) -> bool {
    let _io = SESSION_IO.lock();
    if SESSION_GEN.load(Acquire) != gen {
        return false;
    }
    let _guard = STATE_LOCK.lock();
    write_state_to(path, st);
    true
}

/// Err if the session changed since `gen`.
fn still_signed_in(gen: u64) -> Result<()> {
    anyhow::ensure!(
        SESSION_GEN.load(Acquire) == gen,
        tr!("You were signed out.")
    );
    Ok(())
}

/// The fields of a title's metadata worth syncing (the rest comes back from its add-on).
fn slim_meta(meta: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in [
        "name",
        "poster",
        "background",
        "logo",
        "releaseInfo",
        "year",
        "genres",
        "imdbRating",
        "runtime",
        "imdb_id",
    ] {
        if let Some(v) = meta.get(k).filter(|v| !v.is_null()) {
            out.insert(k.into(), v.clone());
        }
    }
    if let Some(d) = meta["description"].as_str() {
        out.insert(
            "description".into(),
            json!(d.chars().take(600).collect::<String>()),
        );
    }
    // Episodes as their number and the day they came out: where you are in a series reads
    // "S2 E5", and one that is still to come is not offered.
    if let Some(videos) = meta["videos"].as_array() {
        let day = |e: &Value| -> Option<String> { Some(e["released"].as_str()?.get(..10)?.into()) };
        let slim: Vec<Value> = videos
            .iter()
            .take(3000)
            .map(|e| json!({"id":e["id"],"season":e["season"],"episode":e["episode"],"released":day(e)}))
            .collect();
        out.insert("videos".into(), json!(slim));
    }
    Value::Object(out)
}

/// What a row says as one number, to know it again: when it last changed, and in the low bits what
/// tells apart two states of the same second (its two halves changed at different times).
fn stamp_of(row: &Value) -> i64 {
    let updated = row["updated"].as_i64().unwrap_or(0);
    let half = |k: &str| row[k].as_i64().unwrap_or(updated) as u64;
    let marks = if row_key(row).starts_with("p|") {
        half("mark_at")
    } else {
        half("marks_at")
    };
    let mixed = marks.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ half("place_at").wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    (updated << 20) | (mixed >> 44) as i64
}

/// A synced row's identity: "m|…" a title, "p|…|video" one episode's (or film's) record. Rows
/// stored on the server say which they are ("t"); the core's own lists tell titles by "history".
fn row_key(row: &Value) -> String {
    let episode = match row["t"].as_str() {
        Some(t) => t == "p",
        None => row.get("history").is_none(),
    };
    if episode {
        format!(
            "p|{}|{}|{}|{}",
            s(row, "type"),
            s(row, "id"),
            s(row, "addon_url"),
            s(row, "video_id")
        )
    } else {
        format!(
            "m|{}|{}|{}",
            s(row, "type"),
            s(row, "id"),
            s(row, "addon_url")
        )
    }
}

static SYNCING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// When the last sync finished (seconds), 0 if never.
pub fn last_synced() -> i64 {
    if account().is_some() {
        LAST_SYNCED.load(std::sync::atomic::Ordering::Relaxed)
    } else {
        0
    }
}

/// Goes up when a sync brought something here: only then is there anything to load again.
pub fn library_revision() -> u64 {
    LIBRARY_REVISION.load(Acquire)
}

fn library_changed() {
    LIBRARY_REVISION.fetch_add(1, AcqRel);
}

/// Take the other devices' changes, then send this one's. Returns how many rows changed something
/// here, and how many went.
pub async fn sync_now() -> Result<(usize, usize)> {
    let _one = SYNCING.lock().await;
    let done = sync_now_locked().await;
    if let Err(e) = &done {
        if e.downcast_ref::<Unreached>().is_none() && was_ended().await {
            anyhow::bail!(auth_error("TOKEN_EXPIRED"));
        }
    }
    done
}

/// Match SQLite's MAX_REMOTE_SKEW_SECS so clamped remote timestamps stored locally match `st.seen`.
const MAX_REMOTE_SKEW_SECS: i64 = 300;

/// Apply the same clock-skew clamp that SQLite uses on pulled rows before recording `st.seen`
/// so a far-future remote stamp never causes endless re-pushes. False for a row already
/// exchanged, such as this device's own last upload coming back: it holds nothing new, and what
/// it says may have been undone here since.
fn record_pulled_row(key: &str, row: &mut Value, horizon: i64, st: &mut State) -> bool {
    if row["deleted"] == true {
        st.known.remove(key);
    } else {
        st.known.insert(key.to_owned());
    }
    for time in [
        "updated",
        "marks_at",
        "place_at",
        "mark_at",
        "watched_at",
        "deleted_at",
    ] {
        if row[time].as_i64().is_some_and(|t| t > horizon) {
            row[time] = json!(horizon);
        }
    }
    if row["updated"].is_i64() {
        let stamp = stamp_of(row);
        return st.seen.insert(key.to_owned(), stamp) != Some(stamp);
    }
    true
}

/// A page of the account's documents, opened: what is news here, ready for the core.
#[derive(Default)]
struct Taken {
    media: Vec<Value>,
    playback: Vec<Value>,
    wrong_key: bool,
}

/// Opens a page. A document that is named the old way is noted to be taken down, and its row to
/// be sent under its own name.
fn open_page(docs: &[(String, Value)], sync_key: &[u8; 32], horizon: i64, st: &mut State) -> Taken {
    let mut page = Taken::default();
    for (name, fields) in docs {
        let mut row = match open_item_fields(fields, sync_key) {
            ItemOpen::Ok(row) => row,
            ItemOpen::WrongKey => {
                page.wrong_key = true;
                continue;
            }
            ItemOpen::Empty => continue,
        };
        let key = row_key(&row);
        let news = record_pulled_row(&key, &mut row, horizon, st);
        if name.rsplit('/').next() != Some(item_name(sync_key, &key).as_str()) {
            st.old_names.insert(name.clone());
            st.seen.remove(&key);
            if row["deleted"] == true {
                st.forgotten.push(row.clone());
            } else {
                st.send_again(&row);
            }
        }
        if !news {
            continue;
        }
        if key.starts_with("p|") {
            page.playback.push(row)
        } else {
            page.media.push(row)
        }
    }
    page
}

/// What the core said of a page it took: rows of which this device had something newer.
fn note_merged(done: &Value, st: &mut State) {
    for list in ["again_media", "again_playback"] {
        for row in done[list].as_array().into_iter().flatten() {
            st.send_again(row);
        }
    }
}

/// A changed row as it is sent: its key, its stamp and its content; None when it was exchanged
/// already, or when it is a cleared title the account never had.
fn row_to_send(row: &Value, st: &State) -> Option<(String, i64, Value)> {
    let key = row_key(row);
    let stamp = stamp_of(row);
    if st.seen.get(&key) == Some(&stamp) || (row["history"] == false && !st.known.contains(&key)) {
        return None;
    }
    let mut data = row.clone();
    if let Some(o) = data.as_object_mut() {
        o.remove("key");
        o.remove("history");
        for unsaid in ["watched_at", "deleted_at"] {
            if o.get(unsaid).is_some_and(Value::is_null) {
                o.remove(unsaid);
            }
        }
    }
    data["t"] = json!(if key.starts_with("p|") { "p" } else { "m" });
    if row.get("meta").is_some() {
        data["meta"] = slim_meta(&row["meta"]);
    }
    Some((key, stamp, data))
}

/// Where sending goes on next time. A second's changes may still be coming, so that second is
/// looked at again. And never past the moment the changes were read (`read_at`): a row stamped
/// by a clock that was ahead would otherwise move the cursor past what changed here while the
/// upload ran, and that would never be sent.
fn next_cursor(previous: i64, newest: i64, read_at: i64) -> i64 {
    (newest - 1).max(previous).min(read_at - 1)
}

/// The tombstones of titles removed here, the newest of each, by their row's key.
fn newest_forgotten(forgotten: &[Value]) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    let when = |v: &Value| v["updated"].as_i64().unwrap_or(0);
    for gone in forgotten {
        let key = row_key(gone);
        if out.get(&key).is_none_or(|prev| when(prev) <= when(gone)) {
            out.insert(key, gone.clone());
        }
    }
    out
}

/// One row on its way to the account.
struct Outgoing {
    key: String,
    stamp: i64,
    write: Value,
    /// It is gone, not there.
    deleted: bool,
    /// Where its table has been read to once it is sent; None for a row out of order.
    until: Option<i64>,
}
impl Outgoing {
    /// It is in the account: known, and never sent again as it is.
    fn sent(&self, st: &mut State, read_at: i64) {
        st.seen.insert(self.key.clone(), self.stamp);
        st.again.remove(&self.key);
        if self.deleted {
            st.known.remove(&self.key);
        } else {
            st.known.insert(self.key.clone());
        }
        if let Some(until) = self.until {
            let cursor = if self.key.starts_with("p|") {
                &mut st.playback_sent_until
            } else {
                &mut st.media_sent_until
            };
            *cursor = next_cursor(*cursor, until, read_at);
        }
    }
}

/// These rows (as `sync_changes` lists them, in its order), sealed. A row too big for the rules to
/// accept is left out (and said so, without its name), never allowed to fail the whole commit it
/// would travel in. Rows of a title that was removed after them stay behind, for its tombstone;
/// one that changed after the removal takes the tombstone's place.
fn outgoing(
    rows: &[Value],
    in_order: bool,
    place: (&str, &str),
    sync_key: &[u8; 32],
    st: &State,
    gone: &mut BTreeMap<String, Value>,
) -> Result<Vec<Outgoing>> {
    let mut out = Vec::new();
    for row in rows {
        let updated = row["updated"].as_i64().unwrap_or(0);
        let key = row_key(row);
        if let Some(removed) = gone.get(&key) {
            if row["history"] == true && updated >= removed["updated"].as_i64().unwrap_or(0) {
                gone.remove(&key);
            } else {
                continue;
            }
        }
        let Some((key, stamp, data)) = row_to_send(row, st) else {
            continue;
        };
        let name = item_name(sync_key, &key);
        let Some(write) = fitting_item_write(place.0, place.1, &name, &data, sync_key)? else {
            dev_log("sync: a row was too large to sync and was left out");
            continue;
        };
        out.push(Outgoing {
            key,
            stamp,
            write,
            deleted: false,
            until: in_order.then_some(updated),
        });
    }
    Ok(out)
}

/// One session's sync: its token, its account and the key it seals with.
struct Pass {
    gen: u64,
    token: String,
    uid: String,
    base: String,
    sync_key: [u8; 32],
}
impl Pass {
    /// Keep the progress, unless the session ended meanwhile.
    fn save(&self, st: &State) -> Result<()> {
        anyhow::ensure!(
            save_state_checked(&state_path(), self.gen, st),
            tr!("You were signed out.")
        );
        Ok(())
    }

    /// Whether this device's key opens the account, asked of one document before hundreds are
    /// read. (A television signed in with the phone waits here for the Recovery Key.)
    async fn check_key(&self) -> Result<()> {
        let path = format!("{}/users/{}/config/keys", self.base, self.uid);
        let Some(doc) = get_doc(&self.token, path).await? else {
            return Ok(());
        };
        if open_keys_payload(&self.sync_key, &doc["fields"]) == KeysOpen::WrongKey {
            SYNC_KEY_NEEDED.store(true, std::sync::atomic::Ordering::Relaxed);
            anyhow::bail!(wrong_key_words());
        }
        Ok(())
    }

    /// What was sealed with the key of the sign-ins that were ended goes; everything is here, and
    /// sent again (`end_other_sessions`).
    async fn clear_out(&self, st: &mut State) -> Result<()> {
        delete_items(&self.token, &self.uid).await?;
        let keys = format!("{}/users/{}/config/keys", self.base, self.uid);
        commit(&self.token, vec![json!({"delete": keys})]).await?;
        st.renewing = None;
        self.save(st)
    }

    /// Take: every document the server changed since the last time, in pages. How many rows
    /// changed something here.
    async fn take(&self, st: &mut State) -> Result<usize> {
        let mut taken = 0;
        loop {
            let (docs, last) = next_page(
                &self.token,
                &self.uid,
                st.taken_until.as_deref(),
                st.taken_doc.as_deref(),
            )
            .await?;
            if docs.is_empty() {
                return Ok(taken);
            }
            let horizon = Core::now().saturating_add(MAX_REMOTE_SKEW_SECS);
            let page = open_page(&docs, &self.sync_key, horizon, st);
            if page.wrong_key {
                SYNC_KEY_NEEDED.store(true, std::sync::atomic::Ordering::Relaxed);
                anyhow::bail!(wrong_key_words());
            }
            still_signed_in(self.gen)?;
            if !page.media.is_empty() || !page.playback.is_empty() {
                let op = json!({"op":"sync_apply","media":page.media,"playback":page.playback});
                let done = exec(op).await?;
                note_merged(&done, st);
                let applied = done["applied"].as_u64().unwrap_or(0) as usize;
                if applied > 0 {
                    taken += applied;
                    library_changed();
                }
            }
            if let Some((name, fields)) = docs.last() {
                if let Some(ts) = fields["synced"]["timestampValue"].as_str() {
                    st.taken_until = Some(ts.to_owned());
                    st.taken_doc = Some(name.clone());
                }
            }
            self.save(st)?;
            if last {
                return Ok(taken);
            }
        }
    }

    /// Sends these, keeping count of what arrived: an upload that breaks off goes on from there.
    async fn send(&self, rows: Vec<Outgoing>, st: &mut State, read_at: i64) -> Result<usize> {
        still_signed_in(self.gen)?;
        let writes: Vec<Value> = rows.iter().map(|r| r.write.clone()).collect();
        let mut waiting = rows.iter();
        commit_each(&self.token, &writes, |count| {
            for row in waiting.by_ref().take(count) {
                row.sent(st, read_at);
            }
            self.save(st)
        })
        .await?;
        Ok(writes.len())
    }

    /// Send: the titles removed here, then what changed, oldest first.
    async fn give(&self, st: &mut State) -> Result<usize> {
        let place = (self.base.as_str(), self.uid.as_str());
        // A clock that was ahead must not hold back what changes now.
        let now = Core::now();
        st.media_sent_until = st.media_sent_until.min(now);
        st.playback_sent_until = st.playback_sent_until.min(now);
        // Persisted tombstones, and those queued since: they stay in the state until they are in
        // the account.
        if let Ok(mut queued) = FORGOTTEN.lock() {
            for item in queued.drain(..) {
                if !st.forgotten.contains(&item) {
                    st.forgotten.push(item);
                }
            }
        }
        let mut gone = newest_forgotten(&st.forgotten);
        let mut total = 0;

        // The changed rows page by page, media and playback each by its own (updated, key)
        // cursor, so that a newer playback row never moves past unread media rows.
        let mut req = json!({
            "op": "sync_changes",
            "media_since": st.media_sent_until,
            "playback_since": st.playback_sent_until,
        });
        const DONE: i64 = i64::MAX - 1;
        loop {
            let changes = exec(req.clone()).await?;
            let read_at = changes["now"].as_i64().unwrap_or(now);
            let rows = |list: &str| changes[list].as_array().cloned().unwrap_or_default();
            let (media, playback) = (rows("media"), rows("playback"));
            let mut out = outgoing(&media, true, place, &self.sync_key, st, &mut gone)?;
            out.extend(outgoing(
                &playback,
                true,
                place,
                &self.sync_key,
                st,
                &mut gone,
            )?);
            total += self.send(out, st, read_at).await?;
            // Everything up to the page's last row was looked at, sent or not.
            for (rows, cursor) in [
                (&media, &mut st.media_sent_until),
                (&playback, &mut st.playback_sent_until),
            ] {
                let newest = rows.last().and_then(|r| r["updated"].as_i64());
                *cursor = next_cursor(*cursor, newest.unwrap_or(0), read_at);
            }
            req["media_since"] = json!(DONE);
            req["playback_since"] = json!(DONE);
            if let Some(last) = media.last().filter(|_| changes["media_more"] == true) {
                req["media_since"] = last["updated"].clone();
                req["media_after_key"] = last["key"].clone();
            }
            if let Some(last) = playback.last().filter(|_| changes["playback_more"] == true) {
                req["playback_since"] = last["updated"].clone();
                req["playback_after_media"] = last["key"].clone();
                req["playback_after_video"] = last["video_id"].clone();
            }
            if req["media_since"] == json!(DONE) && req["playback_since"] == json!(DONE) {
                break;
            }
        }

        // Rows that were merged on the way in, or go under their new name: whenever they changed.
        while !st.again.is_empty() {
            let some: Vec<(String, Value)> = (st.again.iter().take(500))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let named = |of_video: bool| -> Vec<&Value> {
                let rows = some.iter().map(|(_, row)| row);
                rows.filter(|r| r["video_id"].is_string() == of_video)
                    .collect()
            };
            let changes = exec(
                json!({"op":"sync_changes","media_since":DONE,"playback_since":DONE,
                "also_media":named(false),"also_playback":named(true)}),
            )
            .await?;
            let mut out = Vec::new();
            for list in ["media", "playback"] {
                let rows = changes[list].as_array().cloned().unwrap_or_default();
                out.extend(outgoing(
                    &rows,
                    false,
                    place,
                    &self.sync_key,
                    st,
                    &mut gone,
                )?);
            }
            total += self.send(out, st, now).await?;
            for (key, _) in &some {
                st.again.remove(key);
            }
        }

        let mut out = Vec::new();
        for (key, row) in &gone {
            let name = item_name(&self.sync_key, key);
            if let Some(write) = fitting_item_write(place.0, place.1, &name, row, &self.sync_key)? {
                out.push(Outgoing {
                    key: key.clone(),
                    stamp: stamp_of(row),
                    write,
                    deleted: true,
                    until: None,
                });
            }
        }
        total += self.send(out, st, now).await?;
        st.forgotten.clear();

        // Everything has its new name now: the old documents go.
        if !st.old_names.is_empty() {
            let writes: Vec<Value> = (st.old_names.iter())
                .map(|n| json!({"delete": n}))
                .collect();
            commit(&self.token, writes).await?;
            st.old_names.clear();
        }
        Ok(total)
    }
}

fn wrong_key_words() -> &'static str {
    tr!("Your synced data is encrypted with another device's Recovery Key. Enter it under Settings › Account.")
}

async fn sync_now_locked() -> Result<(usize, usize)> {
    anyhow::ensure!(
        !library_question(),
        tr!("First say what becomes of the library on this device.")
    );
    // Everything below is for the session at this moment: if it changes (sign-out, another
    // account), the sync stops and writes nothing more of its own.
    let gen = SESSION_GEN.load(Acquire);
    let (token, uid) = id_token().await?;
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    let sync_key = ensure_sync_key(&uid)?;
    let mut st = state_for(&uid);
    let sync_key = {
        let _guard = SYNC_KEY_LOCK.lock();
        key_to_go_on_with(&backend().data_dir, &uid, sync_key, st.renewing.as_deref())?
    };
    let pass = Pass {
        gen,
        token,
        uid,
        base,
        sync_key,
    };
    if st.renewing.is_some() {
        pass.clear_out(&mut st).await?;
    }
    if !st.key_verified {
        pass.check_key().await?;
    }
    if st.names < ITEM_NAMES {
        // Once: every document is looked at again, for those named as earlier versions did.
        st.taken_until = None;
        st.taken_doc = None;
        st.names = ITEM_NAMES;
    }
    let taken = pass.take(&mut st).await?;
    still_signed_in(gen)?;
    // Sync encrypted keys & add-ons before pushing so we detect a mismatched key before overwriting.
    // On an unverified local key, abort rather than pushing items encrypted under an unchecked key.
    if let Err(e) = sync_keys(&pass, &mut st).await {
        if sync_key_needed() || !st.key_verified {
            return Err(e);
        }
        dev_log(&format!("keys: {e}"));
    } else {
        st.key_verified = true;
        SYNC_KEY_NEEDED.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    let total_sent = pass.give(&mut st).await?;
    st.sent_until = st.media_sent_until.min(st.playback_sent_until);
    st.last = now_secs();
    pass.save(&st)?;
    libraries::set_owner_in(&backend().data_dir, &pass.uid);
    Ok((taken, total_sent))
}

/// Send again what this device has that the account may not: after an import, whose rows keep
/// their own (old) times and would lie behind the cursors.
pub(super) async fn resend_library() {
    let Some(me) = account() else { return };
    let _one = SYNCING.lock().await;
    let gen = SESSION_GEN.load(Acquire);
    let mut st = state_for(&me.uid);
    st.media_sent_until = 0;
    st.playback_sent_until = 0;
    save_state_checked(&state_path(), gen, &st);
    sync_soon();
}

/// A title forgotten here (at `at`, the core's time for it) is forgotten on the other devices too.
pub fn sync_forgotten(media: &Media, at: i64) {
    let Some(me) = account() else { return };
    let entry = json!({"t":"m","type":media.kind,"id":media.id,"addon_url":media.addon_url,"updated":at,"deleted":true});
    if let Ok(mut queued) = FORGOTTEN.lock() {
        queued.push(entry);
    }
    // Persist immediately under the session and state locks so a crash before the next sync keeps
    // the tombstone, without racing against sync_now or a sign-out in between.
    {
        let _io = SESSION_IO.lock();
        let current = SESSION
            .lock()
            .ok()
            .and_then(|s| s.as_ref().map(|x| x.account.uid.clone()));
        if current.as_deref() == Some(me.uid.as_str()) {
            let _guard = STATE_LOCK.lock();
            let st = load_state_unlocked().bound_to(&me.uid);
            save_state_unlocked(&st);
        }
    }
    sync_soon();
}

static WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sync a few seconds from now (after a change here).
pub fn sync_soon() {
    WANTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// While waiting after failures: 30 s, doubling to a quarter of an hour.
fn backoff_secs(failures: u32) -> u64 {
    (30u64 << failures.saturating_sub(1).min(5)).min(900)
}

/// Whether to sync now, asked every five seconds: something changed here or two minutes went by,
/// and a failure before this one was waited out. A device that needs the Recovery Key, or an
/// answer, can do nothing until somebody gives it (which syncs at once).
fn is_due(wanted: bool, idle: u32, rested: bool, waits: bool) -> bool {
    (wanted || idle >= 24) && rested && !waits
}

/// The app is closing, or goes to the background: what changed since the last sync goes now, for
/// the device it goes on with. Gives up after `limit`; true when it all went.
pub async fn sync_before_leaving(limit: Duration) -> bool {
    if account().is_none()
        || sync_key_needed()
        || library_question()
        || !WANTED.swap(false, std::sync::atomic::Ordering::Relaxed)
    {
        return true;
    }
    let done = tokio::time::timeout(limit, sync_now()).await;
    let went = done.is_ok_and(|d| d.is_ok());
    if !went {
        sync_soon();
    }
    went
}

/// While signed in: sync at launch, a few seconds after each change here, and every two minutes.
/// After a failed sync the next try waits longer each time, so an outage or a refusal is not
/// asked again every few seconds.
pub fn start_sync() {
    if account().is_none() {
        return;
    }
    let Some(runtime) = RUNTIME.get() else { return };
    if STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    sync_soon();
    runtime.spawn(async {
        let mut idle = 0u32;
        let mut failures = 0u32;
        let mut retry_at = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            // Check session and clear STARTED atomically under SESSION lock so a sign-in racing
            // with sign-out can never leave STARTED=true with no background loop alive.
            let signed_in = SESSION.lock().ok().is_some_and(|slot| {
                if slot.is_none() {
                    STARTED.store(false, std::sync::atomic::Ordering::Release);
                    false
                } else {
                    true
                }
            });
            if !signed_in {
                return;
            }
            idle += 1;
            let wanted = WANTED.load(std::sync::atomic::Ordering::Relaxed);
            let rested = std::time::Instant::now() >= retry_at;
            if is_due(
                wanted,
                idle,
                rested,
                sync_key_needed() || library_question(),
            ) {
                WANTED.store(false, std::sync::atomic::Ordering::Relaxed);
                idle = 0;
                match sync_now().await {
                    Ok((took, sent)) => {
                        failures = 0;
                        if took + sent > 0 {
                            dev_log(&format!("sync: took {took}, sent {sent}"));
                        }
                    }
                    Err(e) => {
                        failures += 1;
                        retry_at =
                            std::time::Instant::now() + Duration::from_secs(backoff_secs(failures));
                        // What was wanted still is: tried again once the wait is over.
                        WANTED.store(true, std::sync::atomic::Ordering::Relaxed);
                        dev_log(&format!("sync: {e}"));
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------- encrypted settings & add-ons sync
// Your audio language, preferences and add-ons sync through your account's private
// Firestore document (`users/{uid}/config/keys`), end-to-end encrypted with your 256-bit Sync Key.

/// The device the synced settings came from, once they arrived here (shown once).
static ARRIVED: Mutex<Option<String>> = Mutex::new(None);

/// Generic platform label in sync metadata (never sends computer hostnames or device serials).
fn device_name() -> String {
    #[cfg(target_os = "android")]
    {
        if crate::is_tv() {
            "Android TV".into()
        } else {
            "Android".into()
        }
    }
    #[cfg(windows)]
    {
        "Windows".into()
    }
    #[cfg(target_os = "macos")]
    {
        "macOS".into()
    }
    #[cfg(all(not(target_os = "android"), not(windows), not(target_os = "macos")))]
    {
        if cfg!(feature = "webos") {
            return "LG TV".into();
        }
        "Linux".into()
    }
}

/// The settings this device can hand over during QR linking.
fn keys_here() -> Value {
    let s = load_settings();
    json!({"stream_language": s.stream_language})
}

/// A merge brought settings or add-ons this device did not have.
static BROUGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn take_keys_brought() -> bool {
    BROUGHT.swap(false, std::sync::atomic::Ordering::AcqRel)
}
/// The device your synced settings just came from (once).
pub fn take_keys_arrived() -> Option<String> {
    ARRIVED.lock().ok()?.take()
}

/// One GET: its status and, when it succeeded, its answer.
async fn get_raw(token: String, path: String) -> Result<(reqwest::StatusCode, Option<Value>)> {
    on_runtime(async move {
        let r = backend()
            .http
            .get(format!("https://firestore.googleapis.com/v1/{path}"))
            .bearer_auth(token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| anyhow!(tr!("Could not reach the sync service")))?;
        let status = r.status();
        if !status.is_success() {
            return Ok((status, None));
        }
        r.json::<Value>()
            .await
            .map(|v| (status, Some(v)))
            .map_err(|_| anyhow!(tr!("Sync service returned an unreadable response")))
    })
    .await?
}

/// A document, None if there is none. Refused with 401, the request is made once more with a
/// fresh token.
async fn get_doc(token: &str, path: String) -> Result<Option<Value>> {
    let (mut status, mut doc) = get_raw(token.to_owned(), path.clone()).await?;
    if status == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(fresh) = token_after_401(token).await {
            (status, doc) = get_raw(fresh, path).await?;
        }
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    anyhow::ensure!(status.is_success(), "Firestore answered {status}");
    Ok(doc)
}

fn keys_digest(payload: &Value) -> String {
    crate::hex(&Sha256::digest(payload.to_string().as_bytes()))
}

fn has_any_sync_config(payload: &Value) -> bool {
    payload["addons"]["urls"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
        || payload["addons"]["others"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
enum KeysSyncAction {
    Adopt,
    Push,
    /** Both sides changed: combine them, then push the result. */
    Merge,
    KeepSynced,
    Noop,
}

struct KeysSyncInput<'a> {
    local_has_keys: bool,
    local_hash: &'a str,
    last_synced_hash: &'a str,
    last_synced_updated: i64,
    remote_has_keys: bool,
    remote_hash: Option<&'a str>,
    remote_updated: i64,
}

/// Decide whether this device should pull remote config, push local config, combine the two, or
/// do nothing. Pushing never silently replaces a configuration another device saved since this
/// one last synced (or one this device has never seen): that is a merge.
fn decide_keys_sync(i: &KeysSyncInput<'_>) -> KeysSyncAction {
    let local_changed = !i.last_synced_hash.is_empty() && i.local_hash != i.last_synced_hash;
    // Another device saved something this one has not taken yet.
    let remote_is_newer = i.remote_has_keys
        && i.remote_updated > i.last_synced_updated
        && i.remote_hash
            .is_some_and(|rh| rh != i.last_synced_hash && rh != i.local_hash);
    // A newly signed-in device without keys/add-ons adopts the account's config automatically.
    if !i.local_has_keys && i.remote_has_keys && !local_changed {
        return KeysSyncAction::Adopt;
    }
    // Local settings or add-ons were edited on this device since last sync: push them, with what
    // another device saved meanwhile.
    if local_changed {
        return if remote_is_newer {
            KeysSyncAction::Merge
        } else {
            KeysSyncAction::Push
        };
    }
    // First sync on a device that already has keys/add-ons configured.
    if i.last_synced_hash.is_empty() && i.local_has_keys {
        return match i.remote_hash {
            Some(rh) if rh == i.local_hash => KeysSyncAction::KeepSynced,
            Some(_) if i.remote_has_keys => KeysSyncAction::Merge,
            _ => KeysSyncAction::Push,
        };
    }
    // Another device pushed a newer configuration.
    if let Some(rh) = i.remote_hash {
        if i.remote_updated > i.last_synced_updated && rh != i.local_hash {
            return KeysSyncAction::Adopt;
        }
        if rh == i.local_hash && i.last_synced_hash != i.local_hash {
            return KeysSyncAction::KeepSynced;
        }
    }
    KeysSyncAction::Noop
}

/// What both devices saved, combined. A language or a preference this device changed since the
/// last snapshot both had (`last`) is its own; every other one is the account's, and on a first
/// sync, with no such snapshot, all of them are: what a device that is just signing in has are
/// mostly defaults, which nobody chose. Add-ons of both are kept, and of each title's tracks the
/// choice made last. (`synced_addons`: those in the last snapshot, to tell a removed one from a
/// new one.)
fn merge_keys(
    local: &Value,
    remote: &Value,
    synced_addons: Option<&[String]>,
    last: Option<&Value>,
) -> Value {
    let pick = |mine: Option<&Value>, theirs: Option<&Value>, last: Option<&Value>| -> Value {
        match (mine, theirs) {
            (Some(mine), Some(theirs)) => {
                let changed = last.is_some_and(|l| l != mine);
                if changed { mine } else { theirs }.clone()
            }
            (one, other) => one.or(other).cloned().unwrap_or_default(),
        }
    };
    let said = |v: &'_ Value| -> Option<Value> { Some(v.clone()).filter(|v| !v.is_null()) };
    let mut out = remote.clone();
    let language = "stream_language";
    out[language] = pick(
        said(&local[language]).as_ref(),
        said(&remote[language]).as_ref(),
        last.and_then(|l| l.get(language)),
    );
    let mut prefs = serde_json::Map::new();
    let names = [&local["prefs"], &remote["prefs"]];
    for name in names
        .iter()
        .filter_map(|p| p.as_object())
        .flat_map(|p| p.keys())
    {
        let value = pick(
            local["prefs"].get(name),
            remote["prefs"].get(name),
            last.and_then(|l| l["prefs"].get(name)),
        );
        prefs.insert(name.clone(), value);
    }
    out["prefs"] = Value::Object(prefs);
    let mut tracks = remote["track_prefs"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let chosen = |v: Option<&Value>| v.map_or(-1, |v| v["at"].as_i64().unwrap_or(0));
    for (title, mine) in local["track_prefs"].as_object().into_iter().flatten() {
        if chosen(Some(mine)) >= chosen(tracks.get(title)) {
            tracks.insert(title.clone(), mine.clone());
        }
    }
    out["track_prefs"] = Value::Object(tracks);
    out["addons"] =
        crate::addons::merge_handoffs(&local["addons"], &remote["addons"], synced_addons);
    out
}

/// The settings document's content, sealed. It says itself when it was saved: the time beside the
/// seal can be written by whoever holds a session, who could else bring an old snapshot back.
fn seal_keys_payload(sync_key: &[u8; 32], payload: &Value, updated: i64) -> Result<String> {
    let mut payload = payload.clone();
    payload["at"] = json!(updated);
    seal(sync_key, payload.to_string().as_bytes())
}

#[derive(Debug, PartialEq)]
enum KeysOpen {
    V3(Value),
    WrongKey,
    /// Not sealed with the account's key, or an old snapshot under a new time: nobody's word.
    Empty,
}

fn open_keys_payload(sync_key: &[u8; 32], fields: &Value) -> KeysOpen {
    let sealed = fields["sealed"]["stringValue"].as_str();
    let Some(sealed) = sealed.filter(|_| version_of(fields).unwrap_or(1) >= 3) else {
        return KeysOpen::Empty;
    };
    let opened =
        open_sealed(sync_key, sealed).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let Some(mut payload) = opened else {
        return KeysOpen::WrongKey;
    };
    let at = payload.as_object_mut().and_then(|o| o.remove("at"));
    let beside = fields["updated"]["integerValue"].as_str();
    // (Versions before 0.26 say no time inside.)
    if at.is_some_and(|at| at.as_i64() != beside.and_then(|t| t.parse().ok())) {
        return KeysOpen::Empty;
    }
    KeysOpen::V3(payload)
}

/// This device's settings, add-ons and track choices as they are synced. (Not the bitrate cap:
/// that is about a device's line, and one set for a train ride would hold the television back.)
async fn keys_snapshot(st: &State) -> Result<Value> {
    let addons = crate::addons::for_handoff(&st.addons_pending).await?;
    let settings = load_settings();
    let last = st.keys_prefs.as_ref();
    Ok(json!({
        "stream_language": settings.stream_language,
        "addons": addons,
        "prefs": prefs_snapshot(&settings, last.map(|l| &l["prefs"])),
        "track_prefs": export_track_prefs_value(),
    }))
}

fn prefs_snapshot(settings: &Settings, last: Option<&Value>) -> Value {
    let mut prefs = json!({
        "better_posters": settings.better_posters,
        "picks_hide_watched": settings.picks_hide_watched,
        "subtitle_language": settings.subtitle_language,
        "sub_scale": settings.sub_scale,
        "sub_pos": settings.sub_pos,
        "sub_bg": settings.sub_bg,
        "sub_color": settings.sub_color,
        "audio_night_mode": settings.audio_night_mode,
        "audio_passthrough": settings.audio_passthrough,
        "auto_next": settings.auto_next,
        "auto_skip_intro": settings.auto_skip_intro,
        "say_again": settings.say_again,
    });
    // Only a language someone chose travels: a device that follows its system says nothing. Once
    // the account has one, going back to the system's is a choice too.
    if settings.app_language.is_some() || last.is_some_and(|l| l.get("app_language").is_some()) {
        prefs["app_language"] = json!(settings.app_language);
    }
    prefs
}

fn is_create_precondition_failure(status: u16, v: &Value) -> bool {
    status == 409
        || matches!(
            v["error"]["status"].as_str(),
            Some("FAILED_PRECONDITION" | "ALREADY_EXISTS")
        )
        || v["error"]["message"].as_str().is_some_and(|m| {
            m.contains("ALREADY_EXISTS")
                || m.contains("FAILED_PRECONDITION")
                || m.contains("already exists")
        })
}

/// Write the keys document (sealed) with a time later than whatever is there; returns `Some(updated)`,
/// or `None` when `create_only` lost a concurrent first-creation race on `config/keys`.
async fn try_push_keys(
    token: &str,
    doc_path: &str,
    sync_key: &[u8; 32],
    snapshot: &Value,
    remote_updated: i64,
    create_only: bool,
) -> Result<Option<i64>> {
    let updated = Core::now().max(remote_updated + 1);
    let sealed = seal_keys_payload(sync_key, snapshot, updated)?;
    let mut write = json!({
        "update": {
            "name": doc_path,
            "fields": {
                "sealed": {"stringValue": sealed},
                "v": {"integerValue": "3"},
                "updated": {"integerValue": updated.to_string()},
                "device": {"stringValue": device_name()},
            }
        },
        "updateTransforms": [{"fieldPath": "synced", "setToServerValue": "REQUEST_TIME"}],
    });
    if create_only {
        write["currentDocument"] = json!({"exists": false});
    }
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    let (status, v) = post_session_raw(
        format!("https://firestore.googleapis.com/v1/{base}:commit"),
        json!({"writes": [write]}),
        token,
        LONG,
    )
    .await?;
    if create_only && is_create_precondition_failure(status, &v) {
        return Ok(None);
    }
    answer(status, v)?;
    Ok(Some(updated))
}

async fn push_keys(
    token: &str,
    doc_path: &str,
    sync_key: &[u8; 32],
    snapshot: &Value,
    remote_updated: i64,
) -> Result<i64> {
    try_push_keys(token, doc_path, sync_key, snapshot, remote_updated, false)
        .await?
        .ok_or_else(|| anyhow!("Unexpected precondition failure updating keys"))
}

/// The account's add-ons still to be installed here: those that just failed, and earlier ones
/// the account's list lacks without saying they were removed.
fn still_pending(before: &[String], failed: Vec<String>, adopted: &Value) -> Vec<String> {
    let listed = |list: &str, x: &str| {
        adopted["addons"][list]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == x))
    };
    let mut out = failed;
    for url in before {
        if !listed("urls", url)
            && !listed("removed", &crate::addons::link_tag(url))
            && !out.contains(url)
        {
            out.push(url.clone());
        }
    }
    out
}

/// Try the account's add-ons that could not be installed again, now and then: a server that
/// was slow or down when this device signed in is no reason to go without it.
async fn retry_pending_addons(st: &mut State) {
    static TRIED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if st.addons_pending.is_empty() {
        return;
    }
    if let Ok(mut tried) = TRIED.lock() {
        if tried.is_some_and(|t| t.elapsed() < Duration::from_secs(600)) {
            return;
        }
        *tried = Some(std::time::Instant::now());
    }
    let left = crate::addons::install_pending(&st.addons_pending).await;
    if left.len() < st.addons_pending.len() {
        library_changed();
    }
    st.addons_pending = left;
}

/// The ID token made anew. Err, and signed out, when the account is no more: another device
/// deleted it.
async fn renewed_token() -> Result<String> {
    if let Ok(mut slot) = SESSION.lock() {
        if let Some(session) = slot.as_mut() {
            session.expires = 0;
        }
    }
    id_token().await.map(|(token, _)| token)
}

/// Automatically sync audio language, preferences and add-ons through
/// `users/{uid}/config/keys` using real zero-knowledge v3 AES-256-GCM encryption.
async fn sync_keys(pass: &Pass, st: &mut State) -> Result<()> {
    let (gen, sync_key) = (pass.gen, &pass.sync_key);
    let mut token = pass.token.clone();
    let doc_path = format!("{}/users/{}/config/keys", pass.base, pass.uid);
    if settings_lost() {
        // The settings on this device could not be read: what it has are defaults, and they must
        // not become everybody's.
        return pass.check_key().await;
    }

    retry_pending_addons(st).await;
    for attempt in 0..2 {
        let local = keys_snapshot(st).await?;
        let local_hash = keys_digest(&local);
        let local_has_keys = has_any_sync_config(&local);

        let remote_doc = get_doc(&token, doc_path.clone()).await?;
        still_signed_in(gen)?;
        if remote_doc.is_none() && !st.keys_hash.is_empty() {
            // It was there. Either somebody cleared it, or the account was deleted on another
            // device: then nothing may be written into it again, and this one is signed out.
            token = renewed_token().await?;
            still_signed_in(gen)?;
        }
        let remote_fields = remote_doc.as_ref().map(|d| &d["fields"]);
        let remote_data = match remote_fields.map(|f| open_keys_payload(sync_key, f)) {
            Some(KeysOpen::V3(v)) => Some(v),
            Some(KeysOpen::WrongKey) => {
                SYNC_KEY_NEEDED.store(true, std::sync::atomic::Ordering::Relaxed);
                anyhow::bail!(tr!("Your synced settings are encrypted with another device's Recovery Key. Enter it under Settings › Account."));
            }
            Some(KeysOpen::Empty) | None => None,
        };
        let remote_updated = remote_fields
            .and_then(|f| f["updated"]["integerValue"].as_str())
            .and_then(|t| t.parse::<i64>().ok())
            .unwrap_or(0);
        let remote_device = remote_fields
            .and_then(|f| f["device"]["stringValue"].as_str())
            .unwrap_or_default()
            .to_owned();
        let remote_hash = remote_data.as_ref().map(keys_digest);
        let remote_has_keys = remote_data.as_ref().is_some_and(has_any_sync_config);

        let mut action = decide_keys_sync(&KeysSyncInput {
            local_has_keys,
            local_hash: &local_hash,
            last_synced_hash: &st.keys_hash,
            last_synced_updated: st.keys_updated,
            remote_has_keys,
            remote_hash: remote_hash.as_deref(),
            remote_updated,
        });
        // A document that says nothing to be believed is written over by one that does; and on
        // an empty account the key anchor is created, atomically, so that concurrent first syncs
        // can never seal items under two incompatible keys.
        if remote_data.is_none() && action == KeysSyncAction::Noop {
            action = KeysSyncAction::Push;
        }

        match action {
            KeysSyncAction::Adopt => {
                if let Some(remote) = remote_data {
                    let failed = adopt_keys(&remote).await;
                    still_signed_in(gen)?;
                    st.addons_pending = still_pending(&st.addons_pending, failed, &remote);
                    // (What the account says of the app's language counts from here on.)
                    st.keys_prefs = Some(json!({"prefs": remote["prefs"]}));
                    let adopted = keys_snapshot(st).await?;
                    st.keys_synced(&adopted, remote_updated);
                    if has_any_sync_config(&remote) {
                        if let Ok(mut a) = ARRIVED.lock() {
                            *a = Some(remote_device);
                        }
                    }
                    dev_log("keys: synced automatically from account");
                }
            }
            KeysSyncAction::Push => {
                let create_only = remote_doc.is_none();
                let pushed = try_push_keys(
                    &token,
                    &doc_path,
                    sync_key,
                    &local,
                    remote_updated,
                    create_only,
                );
                let Some(updated) = pushed.await? else {
                    anyhow::ensure!(
                        attempt == 0,
                        tr!("Settings changed on another device while syncing; retrying.")
                    );
                    continue;
                };
                st.keys_synced(&local, updated);
                dev_log("keys: saved (E2EE v3) to account");
            }
            KeysSyncAction::Merge => {
                if let Some(remote) = remote_data {
                    // Both sides have something the other lacks: nothing of either is thrown away.
                    let last = st.keys_prefs.clone();
                    let merged =
                        merge_keys(&local, &remote, st.keys_addons.as_deref(), last.as_ref());
                    let failed = adopt_keys(&merged).await;
                    still_signed_in(gen)?;
                    st.addons_pending = still_pending(&st.addons_pending, failed, &merged);
                    st.keys_prefs = Some(json!({"prefs": merged["prefs"]}));
                    let merged = keys_snapshot(st).await?;
                    let updated =
                        push_keys(&token, &doc_path, sync_key, &merged, remote_updated).await?;
                    st.keys_synced(&merged, updated);
                    library_changed();
                    if keys_digest(&merged) != local_hash {
                        BROUGHT.store(true, std::sync::atomic::Ordering::Release);
                    }
                    dev_log("keys: merged with the account's newer settings");
                }
            }
            KeysSyncAction::KeepSynced => {
                st.keys_synced(&local, remote_updated);
            }
            KeysSyncAction::Noop => {}
        }
        return Ok(());
    }
    Ok(())
}

/// A subtitle colour as the settings keep it: `#` and six hexadecimal digits, nothing else.
fn valid_sub_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Settings and add-ons from your account or another device: saved here, then add-ons adopted.
/// Returns the add-ons that could not be installed.
async fn adopt_keys(v: &Value) -> Vec<String> {
    let text = |k: &str| {
        v[k].as_str()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
    };
    let language = text("stream_language");
    update_settings(|s| {
        if let Some(l) = language
            .clone()
            .filter(|l| crate::addons::language(l).is_some())
        {
            s.stream_language = Some(l);
        }
        if let Some(p) = v.get("prefs") {
            if p["app_language"].is_null() && p.get("app_language").is_some() {
                s.app_language = None; // "Automatic", chosen on another device
            } else if let Some(l) = app_language(&p["app_language"]) {
                s.app_language = Some(l);
            }
            if let Some(l) = p.get("subtitle_language") {
                s.subtitle_language = spoken(l);
            }
            if let Some(b) = p["auto_skip_intro"].as_bool() {
                s.auto_skip_intro = b;
            }
            if let Some(b) = p["say_again"].as_bool() {
                s.say_again = b;
            }
            if let Some(b) = p["better_posters"].as_bool() {
                s.better_posters = b;
            }
            if let Some(b) = p["picks_hide_watched"].as_bool() {
                s.picks_hide_watched = b;
            }
            if let Some(f) = p["sub_scale"].as_f64() {
                s.sub_scale = f.clamp(0.6, 2.0);
            }
            if let Some(n) = p["sub_pos"].as_i64() {
                s.sub_pos = n.clamp(70, 100) as i32;
            }
            if let Some(b) = p["sub_bg"].as_bool() {
                s.sub_bg = b;
            }
            if let Some(c) = p["sub_color"].as_str().filter(|c| valid_sub_color(c)) {
                s.sub_color = c.to_owned();
            }
            if let Some(b) = p["audio_night_mode"].as_bool() {
                s.audio_night_mode = b;
            }
            if let Some(b) = p["audio_passthrough"].as_bool() {
                s.audio_passthrough = b;
            }
            if let Some(b) = p["auto_next"].as_bool() {
                s.auto_next = b;
            }
        }
    });
    if let Some(tp) = v.get("track_prefs") {
        merge_track_prefs_value(tp);
    }
    crate::addons::adopt(&v["addons"]).await
}

// ---------------------------------------------------------------- linking a computer

/// The computer's half: what its QR code says, and its wait for the phone's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkOffer {
    pub code: String,
    link: String,
    key: Vec<u8>,
    token: String,
}

impl LinkOffer {
    /// Short 6-digit visual pairing code (`XXX-XXX`) shown on both devices so the phone user can
    /// confirm they are approving their own screen before transferring the session and E2EE key.
    pub fn check_code(&self) -> String {
        link_sas(&self.link, &self.key)
    }
}

/// A scanned QR link awaiting explicit confirmation on the phone before credentials are sent.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingLink {
    pub code: String,
    pub check_code: String,
}

fn link_sas(link: &str, key: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b"veylo-link-sas-v1\0");
    h.update(link.as_bytes());
    h.update(b"\0");
    h.update(key);
    let digest = h.finalize();
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", n / 1000, n % 1000)
}

/// The six digits both screens show, which people take for the code itself.
fn is_check_code(text: &str) -> bool {
    text.chars().filter(char::is_ascii_digit).count() == 6
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == ' ')
}

fn parse_link_code(code: &str) -> Result<(String, Vec<u8>)> {
    let trimmed = code.trim();
    anyhow::ensure!(
        !is_check_code(trimmed),
        tr!("Those six digits only confirm that both screens match. Scan the other device's QR code with your phone's camera and sign in there, or paste the link it opens here.")
    );
    let (link, key_b64): (String, String) =
        if let Some(rest) = trimmed.strip_prefix("veylo-link:1:") {
            let Some((link, key)) = rest.split_once(':') else {
                anyhow::bail!(tr!("That isn't a Veylo sign-in code."))
            };
            (link.to_owned(), key.to_owned())
        } else if trimmed.starts_with("https://") {
            let parsed = url::Url::parse(trimmed)
                .map_err(|_| anyhow!(tr!("That isn't a Veylo sign-in code.")))?;
            let host = parsed.host_str().unwrap_or_default();
            let host_ok = host.ends_with(".firebaseapp.com") || host.ends_with(".web.app");
            anyhow::ensure!(
                parsed.scheme() == "https" && host_ok && parsed.path() == "/sign-in.html",
                tr!("That isn't a Veylo sign-in code.")
            );
            let frag = parsed
                .fragment()
                .context(tr!("That isn't a Veylo sign-in code."))?;
            let params: HashMap<String, String> = url::form_urlencoded::parse(frag.as_bytes())
                .into_owned()
                .collect();
            let link = params
                .get("link")
                .cloned()
                .context(tr!("That isn't a Veylo sign-in code."))?;
            let key = params
                .get("key")
                .cloned()
                .context(tr!("That isn't a Veylo sign-in code."))?;
            (link, key)
        } else {
            anyhow::bail!(tr!("That isn't a Veylo sign-in code."));
        };
    anyhow::ensure!(
        !link.is_empty() && link.len() <= 64 && link.bytes().all(|b| b.is_ascii_alphanumeric()),
        tr!("That isn't a Veylo sign-in code.")
    );
    let key = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&key_b64)
        .ok()
        .filter(|k| k.len() == 32)
        .context(tr!("That isn't a Veylo sign-in code."))?;
    Ok((link, key))
}

/// Validate a scanned Veylo link code and compute its 6-digit visual confirmation code.
pub fn parse_pending_link(code: &str) -> Result<PendingLink> {
    let (link, key) = parse_link_code(code)?;
    Ok(PendingLink {
        code: code.trim().to_owned(),
        check_code: link_sas(&link, &key),
    })
}

/// Show a QR code to scan with a signed-in phone or tablet: this computer signs in for a moment
/// without an account and leaves a request only it (and the phone holding the code) can answer.
/// An offer nobody answers is taken down with `cancel_link`.
pub async fn offer_link() -> Result<LinkOffer> {
    let v = identity("signUp", json!({"returnSecureToken":true})).await?;
    let (token, uid) = (s(&v, "idToken"), s(&v, "localId"));
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    let link = random_text(18).replace(['-', '_'], "x");
    let mut key = vec![0u8; 32];
    getrandom::fill(&mut key).map_err(|_| anyhow!("No randomness"))?;
    let offer_written = post(
        format!("https://firestore.googleapis.com/v1/{base}:commit"),
        json!({"writes":[{
        "update":{"name":format!("{base}/links/{link}"),"fields":{"asker":{"stringValue":uid}}},
        "updateTransforms":[{"fieldPath":"created","setToServerValue":"REQUEST_TIME"}],
        "currentDocument":{"exists":false}}]}),
        Some(token.clone()),
    )
    .await;
    if offer_written.is_err() {
        // The passing account was made for nothing: it goes again.
        let _ = identity("delete", json!({"idToken":token})).await;
        anyhow::bail!(tr!("Couldn't create a sign-in code. Try again."));
    }
    let code = format!(
        "veylo-link:1:{link}:{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&key)
    );
    Ok(LinkOffer {
        code,
        link,
        key,
        token,
    })
}

/// Take down an offer that was never answered: its request, and the passing account that waited
/// with it. Best effort, and harmless after the offer was answered (both are gone by then).
pub async fn cancel_link(offer: &LinkOffer) {
    if let Some(base) = documents() {
        let _ = post(
            format!("https://firestore.googleapis.com/v1/{base}:commit"),
            json!({"writes":[{"delete":format!("{base}/links/{}", offer.link)}]}),
            Some(offer.token.clone()),
        )
        .await;
    }
    let _ = identity("delete", json!({"idToken":offer.token})).await;
}

/// `cancel_link` on its own, for a screen that is closing and cannot wait for it.
pub fn cancel_link_soon(offer: LinkOffer) {
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(async move {
            cancel_link(&offer).await;
        });
    }
}

/// A failure that waiting may cure (no connection, the service busy): polling for the phone's
/// answer goes on after one; any other failure ends it.
#[derive(Debug)]
pub struct Transient(String);
impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Transient {}

/// Whether `take_link` failed only for now (see `Transient`).
pub fn is_transient(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Transient>().is_some()
}

/// Wait (polling) until the phone answers the link; then this computer is signed in as its
/// account. None while unanswered. An `Err` that `is_transient` is only a hiccup: ask again.
pub async fn take_link(offer: &LinkOffer) -> Result<Option<Account>> {
    let base = documents().context("Accounts aren't set up in this build")?;
    let (url, token) = (
        format!(
            "https://firestore.googleapis.com/v1/{base}/links/{}",
            offer.link
        ),
        offer.token.clone(),
    );
    let doc: Value = on_runtime(async move {
        let blip = |what: &str| {
            anyhow::Error::new(Transient(tr!(
                "Couldn't check for the other device ({what}). Trying again…"
            )))
        };
        let r = backend()
            .http
            .get(url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| blip(tr!("no connection")))?;
        let status = r.status();
        if status.is_server_error()
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::REQUEST_TIMEOUT
        {
            return Err(blip(tr!("the service is busy")));
        }
        // Anything else that is not an answer (the request is gone, or not ours) reads as unanswered.
        r.json::<Value>()
            .await
            .map_err(|_| blip(tr!("unreadable answer")))
    })
    .await??;
    let Some(sealed) = doc["fields"]["sealed"]["stringValue"].as_str() else {
        return Ok(None);
    };
    let opened = open_sealed(&offer.key, sealed).context(tr!(
        "The code didn't match. Show a new one and scan it again."
    ))?;
    let v: Value = serde_json::from_slice(&opened)?;
    // The request goes, and so does the passing account the computer waited with.
    cancel_link(offer).await;
    let session = Session {
        account: Account {
            uid: s(&v, "uid"),
            email: s(&v, "email"),
            name: s(&v, "name"),
            provider: s(&v, "provider"),
        },
        refresh: s(&v, "refresh"),
        ..Session::default()
    };
    anyhow::ensure!(
        !session.refresh.is_empty() && !session.account.uid.is_empty(),
        tr!("The code didn't match. Show a new one and scan it again.")
    );
    let others = look_at_library(&session.account.uid);
    // Transfer the E2EE Sync Key before starting sync so encrypted history & add-ons open immediately.
    // The key this device had is backed up first, never overwritten.
    if let Some(code) = v["sync_key"].as_str() {
        if let Ok(k) = parse_recovery_code(code) {
            {
                let _k = SYNC_KEY_LOCK.lock();
                replace_sync_key_in(&backend().data_dir, &k, &session.account.uid)?;
            }
            SYNC_KEY_NEEDED.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
    // (Into somebody else's library nothing is put: the account's own come with its first sync.)
    let keys = v.get("keys").filter(|k| k.is_object() && !others);
    if let Some(mut keys) = keys.cloned() {
        // A device being linked keeps its own add-ons, whatever was once removed on the other.
        if let Some(addons) = keys["addons"].as_object_mut() {
            addons.remove("removed");
        }
        // One that can't be installed now comes with the account's own list at the first sync.
        adopt_keys(&keys).await;
    }
    let account = set_session(session);
    // The link has been used up either way: a refresh that only fails for now is not the code's fault.
    if let Err(e) = id_token().await {
        if self::account().is_none() {
            return Err(e);
        }
    }
    Ok(Some(account))
}

/// The phone's half: answer a computer's QR code with this account's session and E2EE Sync Key,
/// sealed with the code's ephemeral key (only that computer can open it).
pub async fn answer_link(code: &str) -> Result<()> {
    let (link, key) = parse_link_code(code)?;
    // A device that cannot open the account's data holds the wrong key; handing it on would spread it.
    anyhow::ensure!(
        !sync_key_needed(),
        tr!("Enter this account's Recovery Key first: this device can't open its encrypted data yet.")
    );
    if !sync_key_verified() {
        // Not known yet: the first sync tells.
        sync_now().await?;
    }
    let (token, _) = id_token().await?;
    let session = SESSION
        .lock()
        .ok()
        .and_then(|x| x.clone())
        .context(tr!("Not signed in"))?;
    let sync_key = ensure_sync_key(&session.account.uid)?;
    let a = &session.account;
    // Your settings, add-ons and E2EE Sync Key travel inside the ephemeral encrypted QR handshake.
    let mut keys = keys_here();
    keys["addons"] = crate::addons::for_handoff(&[]).await?;
    let mut plain = json!({
        "uid": a.uid, "email": a.email, "name": a.name, "provider": a.provider,
        "refresh": session.refresh,
        "sync_key": format_recovery_code(&sync_key),
        "keys": keys,
    });
    let mut sealed = seal(&key, plain.to_string().as_bytes())?;
    if sealed.len() > MAX_LINK_BYTES {
        // Long add-on links: they come with the first sync instead.
        plain["keys"] = keys_here();
        sealed = seal(&key, plain.to_string().as_bytes())?;
    }
    let base = documents().context(tr!("Accounts aren't set up in this build"))?;
    // (Not reaching the service says so by itself.)
    let (status, v) = post_session_raw(
        format!("https://firestore.googleapis.com/v1/{base}:commit"),
        json!({"writes":[{
        "update":{"name":format!("{base}/links/{link}"),"fields":{"sealed":{"stringValue":sealed}}},
        "updateMask":{"fieldPaths":["sealed"]},"currentDocument":{"exists":true}}]}),
        &token,
        SHORT,
    )
    .await?;
    answer(status, v).map_err(|_| anyhow!(link_refused(status)))?;
    Ok(())
}
/// The rules take no longer answer than this.
const MAX_LINK_BYTES: usize = 65_536;

/// Why the other device's request could not be answered: it is gone or too old, or the service
/// has its own trouble.
fn link_refused(status: u16) -> String {
    match status {
        400 | 403 | 404 | 409 => tr!("That code has expired. Show a new one on the other device."),
        _ => tr!("Veylo's accounts are busy. Try again in a moment."),
    }
    .to_owned()
}

fn seal(key: &[u8], plain: &[u8]) -> Result<String> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let sealing =
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow!("bad key"))?);
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| anyhow!("No randomness"))?;
    let mut data = plain.to_vec();
    sealing
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data)
        .map_err(|_| anyhow!("seal"))?;
    let mut out = nonce.to_vec();
    out.extend(data);
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

fn open_sealed(key: &[u8], sealed: &str) -> Option<Vec<u8>> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let raw = base64::engine::general_purpose::STANDARD
        .decode(sealed)
        .ok()?;
    let (nonce, data) = raw.split_at_checked(12)?;
    let opening = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let mut data = data.to_vec();
    let plain = opening
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).ok()?,
            Aad::empty(),
            &mut data,
        )
        .ok()?;
    Some(plain.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_keys_sync_decision_covers_cross_os_flows() {
        // Fresh device on a different OS (no keys): adopts automatically from account.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: false,
                local_hash: "h0",
                last_synced_hash: "",
                last_synced_updated: 0,
                remote_has_keys: true,
                remote_hash: Some("h1"),
                remote_updated: 100,
            }),
            KeysSyncAction::Adopt
        );
        // First device with keys, empty account: pushes automatically.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h1",
                last_synced_hash: "",
                last_synced_updated: 0,
                remote_has_keys: false,
                remote_hash: None,
                remote_updated: 0,
            }),
            KeysSyncAction::Push
        );
        // Local edit after syncing: pushes new keys.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h2",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h1"),
                remote_updated: 100,
            }),
            KeysSyncAction::Push
        );
        // Another device pushed newer keys: adopts automatically.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h1",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h2"),
                remote_updated: 200,
            }),
            KeysSyncAction::Adopt
        );
        // Already in sync: noop.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h1",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h1"),
                remote_updated: 100,
            }),
            KeysSyncAction::Noop
        );
        // Key removed locally after syncing: pushes removal.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: false,
                local_hash: "h_empty",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h1"),
                remote_updated: 100,
            }),
            KeysSyncAction::Push
        );
    }

    #[test]
    fn a_sealed_session_opens_only_with_its_key() {
        let key = [7u8; 32];
        let sealed = seal(&key, b"{\"refresh\":\"r\"}").unwrap();
        assert_eq!(open_sealed(&key, &sealed).unwrap(), b"{\"refresh\":\"r\"}");
        assert_eq!(open_sealed(&[8u8; 32], &sealed), None);
        assert_eq!(open_sealed(&key, "bm9wZQ"), None);
    }

    #[test]
    fn e2ee_sync_key_protects_both_config_and_watch_history_items() {
        let key_a = [0x42u8; 32];
        let key_b = [0x99u8; 32];
        let code = format_recovery_code(&key_a);
        assert!(code.starts_with("VEYLO-"));
        assert_eq!(parse_recovery_code(&code).unwrap(), key_a);
        assert!(parse_recovery_code("not-a-valid-key").is_err());

        // Config/keys v3 E2EE: Firebase operator (knowing uid + project) CANNOT decrypt.
        let payload = json!({"tmdb_key": "TMDB-999", "stream_language": "italian", "addons": {"urls": ["https://a.example/manifest.json"]}});
        let sealed = seal_keys_payload(&key_a, &payload, 77).unwrap();
        assert!(
            !sealed.contains("TMDB-999"),
            "sealed blob must not leak keys"
        );
        let saved_at = |at: &str| json!({"sealed": {"stringValue": sealed}, "v": {"integerValue": "3"}, "updated": {"integerValue": at}});
        let fields = saved_at("77");
        assert_eq!(
            open_keys_payload(&key_a, &fields),
            KeysOpen::V3(payload.clone())
        );
        assert_eq!(open_keys_payload(&key_b, &fields), KeysOpen::WrongKey);
        // An old snapshot put back under a new time is not taken for a new one.
        assert_eq!(open_keys_payload(&key_a, &saved_at("99")), KeysOpen::Empty);
        // One of a version that says no time inside still is what it is.
        let before = seal(&key_a, payload.to_string().as_bytes()).unwrap();
        let before = json!({"sealed": {"stringValue": before}, "v": {"integerValue": "3"}, "updated": {"integerValue": "5"}});
        assert_eq!(open_keys_payload(&key_a, &before), KeysOpen::V3(payload));

        // Watch-history item v3 E2EE: title ID & name never appear in Firestore fields.
        let item = json!({"t": "m", "type": "movie", "id": "tt1375666", "name": "Inception", "watched": true});
        let write = item_write(
            "projects/p/databases/(default)/documents",
            "uid-alice",
            "doc1",
            &item,
            &key_a,
        )
        .unwrap();
        let write_str = write.to_string();
        assert!(!write_str.contains("tt1375666") && !write_str.contains("Inception"));
        let item_fields = &write["update"]["fields"];
        assert_eq!(
            open_item_fields(item_fields, &key_a),
            ItemOpen::Ok(item.clone())
        );
        assert_eq!(open_item_fields(item_fields, &key_b), ItemOpen::WrongKey);
    }

    #[test]
    fn rows_are_keyed_by_title_and_episode() {
        let film =
            json!({"type":"movie","id":"tt1","addon_url":"a","history":true,"video_id":"tt1"});
        let episode = json!({"type":"series","id":"tt2","addon_url":"a","video_id":"tt2:1:3"});
        assert_eq!(row_key(&film), "m|movie|tt1|a");
        assert_eq!(row_key(&episode), "p|series|tt2|a|tt2:1:3");
        // As stored on the server: a title says so, whatever video it was at.
        assert_eq!(
            row_key(&json!({"t":"m","type":"movie","id":"tt1","addon_url":"a","video_id":"tt1"})),
            "m|movie|tt1|a"
        );
        assert_eq!(
            row_key(
                &json!({"t":"p","type":"series","id":"tt2","addon_url":"a","video_id":"tt2:1:3"})
            ),
            "p|series|tt2|a|tt2:1:3"
        );
    }

    #[test]
    fn the_names_of_synced_documents_tell_nothing_without_the_key() {
        let row = json!({"type":"movie","id":"tt1375666","addon_url":CINEMETA,"history":true});
        let key = row_key(&row);
        let name = item_name(&[1; 32], &key);
        assert_eq!(name.len(), 40);
        assert_eq!(name, item_name(&[1; 32], &key), "the same on every device");
        assert_ne!(name, item_name(&[2; 32], &key));
        // What anybody can work out from a public list of titles.
        assert_ne!(name, named_the_old_way(&key));
    }
    /// How versions before 0.26 named a row's document.
    fn named_the_old_way(row_key: &str) -> String {
        crate::hex(&Sha256::digest(row_key.as_bytes()))[..40].to_owned()
    }

    #[test]
    fn synced_metadata_keeps_what_the_library_shows() {
        let meta = json!({"name":"Show","poster":"p","description":"d".repeat(900),"cast":["x"],
            "videos":[{"id":"s:1:1","season":1,"episode":1,"title":"Pilot","overview":"long","thumbnail":"t","released":"2099-01-01T00:00:00.000Z"}]});
        let slim = slim_meta(&meta);
        assert_eq!(slim["name"], "Show");
        assert!(slim.get("cast").is_none());
        assert_eq!(slim["description"].as_str().unwrap().len(), 600);
        assert_eq!(
            slim["videos"][0],
            json!({"id":"s:1:1","season":1,"episode":1,"released":"2099-01-01"}),
            "an episode still to come says so on the other device"
        );
    }

    #[test]
    fn link_codes_are_checked_before_use() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for bad in [
            "hello",
            "veylo-link:1:abc",
            "veylo-link:2:abc:AAAA",
            "veylo-link:1:a/b:AAAA",
            "http://proj.firebaseapp.com/sign-in.html#link=abc&key=AAAA",
            "https://evil.example/sign-in.html#link=abc&key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "https://proj.firebaseapp.com/other.html#link=abc&key=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ] {
            assert!(rt.block_on(answer_link(bad)).is_err(), "{bad}");
        }
        for digits in ["615726", "615-726", " 615 726 "] {
            let said = parse_link_code(digits).unwrap_err().to_string();
            assert!(said.contains("only confirm"), "{said}");
        }
        let key_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 32]);
        let code = format!("veylo-link:1:abc123:{key_b64}");
        let url = format!("https://proj.firebaseapp.com/sign-in.html#link=abc123&key={key_b64}");
        assert_eq!(
            parse_link_code(&url).unwrap(),
            parse_link_code(&code).unwrap()
        );
        assert_eq!(
            parse_pending_link(&url).unwrap().check_code,
            parse_pending_link(&code).unwrap().check_code
        );
    }

    /// Against the real project (built with its values, firebase/README.md): a passing account
    /// signs up, syncs a saved film, links a "computer" through the QR handshake, and is deleted.
    /// `VEYLO_DX_DATA=<empty folder> cargo test live_account -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_account_sync_and_link() {
        assert!(accounts_available(), "built without the Firebase values");
        assert!(
            std::env::var_os("VEYLO_DX_DATA").is_some(),
            "point VEYLO_DX_DATA at an empty folder"
        );
        init().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let email = format!(
                "veylo-test-{}@example.com",
                random_text(6).to_lowercase().replace(['-', '_'], "x")
            );
            let password = random_text(12);
            let me = sign_up(email.clone(), password.clone()).await.unwrap();
            println!("signed up {} ({})", me.email, me.uid.len());
            let film = Media::from_json(
                &json!({"id":"tt1375666","type":"movie","name":"Inception"}),
                CINEMETA,
            )
            .unwrap();
            set_saved(&film, true).await.unwrap();
            // (The sync that signing in began may have sent it already.)
            let (took, sent) = sync_now().await.unwrap();
            println!("first sync: took {took}, sent {sent}");
            let (token, uid) = id_token().await.unwrap();
            let docs = list_items(&token, &uid, None, None, 50).await.unwrap();
            println!("on the server: {} document(s)", docs.len());
            assert!(docs
                .iter()
                .any(|(_, f)| f["sealed"]["stringValue"].is_string() && f["data"].is_null()));
            // What a version before 0.26 left there: taken, and named anew.
            let base = documents().unwrap();
            let key = ensure_sync_key(&uid).unwrap();
            let row = json!({"t":"m","type":"movie","id":"tt0133093","addon_url":CINEMETA,"saved":true,"watched":false,
                "position_ms":0,"duration_ms":0,"watched_ms":0,"liked":0,"updated":now_secs(),"meta":{"name":"The Matrix"}});
            let old = named_the_old_way(&row_key(&row));
            let write = fitting_item_write(&base, &uid, &old, &row, &key)
                .unwrap()
                .unwrap();
            commit(&token, vec![write]).await.unwrap();
            let (took, sent) = sync_now().await.unwrap();
            println!("an old document: took {took}, sent {sent}");
            assert_eq!((took, sent), (1, 1));
            let docs = list_items(&token, &uid, None, None, 50).await.unwrap();
            assert!(docs.len() == 2 && docs.iter().all(|(name, fields)| {
                let ItemOpen::Ok(row) = open_item_fields(fields, &key) else {
                    return false;
                };
                name.ends_with(&item_name(&key, &row_key(&row)))
            }));
            assert!(library().await.unwrap().iter().any(|m| m.id == "tt0133093"));
            let (took, sent) = sync_now().await.unwrap();
            assert_eq!((took, sent), (0, 0), "settled");
            assert!(sync_recovery_code().is_some(), "the key is known to be right");
            // The QR handshake: a computer asks, the phone (this session) answers, the computer takes it.
            let offer = offer_link().await.unwrap();
            assert!(take_link(&offer).await.unwrap().is_none(), "unanswered yet");
            // (A passing account's report is named by when it signed up: see telemetry.rs.)
            assert!(signed_in_at(&offer.token).is_some());
            answer_link(&offer.code).await.unwrap();
            let linked = take_link(&offer).await.unwrap().expect("answered");
            assert_eq!(linked.uid, me.uid);
            println!("linked as the same account");
            // Someone else's data stays out of reach.
            let other = list_items(&offer.token, &uid, None, None, 5).await;
            assert!(
                other.is_err(),
                "an anonymous session must not read an account's items"
            );
            // Every other sign-in is ended, and the account gets another key.
            let older = token.clone();
            tokio::time::sleep(Duration::from_secs(2)).await;
            sign_in(email.clone(), password.clone()).await.unwrap();
            let before = ensure_sync_key(&uid).unwrap();
            assert_eq!(end_other_sessions().await.unwrap(), Others::Ended);
            let after = ensure_sync_key(&uid).unwrap();
            assert_ne!(before, after);
            let refused = list_items(&older, &uid, None, None, 5).await;
            assert!(refused.is_err(), "the older sign-in must be over");
            let (token, _) = id_token().await.unwrap();
            let docs = list_items(&token, &uid, None, None, 50).await.unwrap();
            assert!(docs.len() == 2 && docs.iter().all(|(_, fields)| {
                matches!(open_item_fields(fields, &after), ItemOpen::Ok(_))
                    && matches!(open_item_fields(fields, &before), ItemOpen::WrongKey)
            }));
            println!("the other sign-ins are over; {} documents sealed anew", docs.len());
            delete_account().await.unwrap();
            assert!(account().is_none());
            println!("deleted");
        });
    }

    #[test]
    fn items_query_uses_composite_cursor_when_doc_present() {
        let q = items_query(
            Some("2026-01-01T00:00:00Z"),
            Some("projects/p/databases/(default)/documents/users/u/items/a"),
            300,
        );
        assert_eq!(q["orderBy"].as_array().unwrap().len(), 2);
        assert_eq!(q["orderBy"][1]["field"]["fieldPath"], "__name__");
        assert_eq!(q["startAt"]["before"], false);
        assert_eq!(
            q["startAt"]["values"][0]["timestampValue"],
            "2026-01-01T00:00:00Z"
        );
        assert!(q.get("where").is_none());

        let legacy = items_query(Some("2026-01-01T00:00:00Z"), None, 300);
        assert_eq!(legacy["where"]["fieldFilter"]["op"], "GREATER_THAN");
    }

    #[test]
    fn link_confirmation_code_is_deterministic_and_rejects_malformed() {
        let key = vec![7u8; 32];
        let code = format!(
            "veylo-link:1:abc123XYZ:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&key)
        );
        let pending = parse_pending_link(&code).unwrap();
        let offer = LinkOffer {
            code: code.clone(),
            link: "abc123XYZ".into(),
            key,
            token: String::new(),
        };
        assert_eq!(pending.check_code, offer.check_code());
        assert_eq!(pending.check_code.len(), 7);
        assert_eq!(pending.check_code.as_bytes()[3], b'-');
        assert!(parse_pending_link("https://evil.example/qr").is_err());
        assert!(parse_pending_link("veylo-link:1:bad-id:AAAA").is_err());
        let encoded_key = code.rsplit(':').next().unwrap();
        assert!(parse_pending_link(&format!("veylo-link:1::{encoded_key}")).is_err());
    }

    // ------------------------------------------------------------ keys, state and sync safety

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "veylo-account-{tag}-{}-{}",
            std::process::id(),
            random_text(6).replace(['-', '_'], "x")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_sync_key_is_generated_but_an_unreadable_one_is_never_overwritten() {
        let dir = temp_dir("key-read");
        let first = ensure_sync_key_in(&dir, "alice").unwrap();
        assert_eq!(
            ensure_sync_key_in(&dir, "alice").unwrap(),
            first,
            "the same key every time"
        );
        let file = dir.join(SYNC_KEY_FILE);
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("\"uid\":\"alice\""));
        // A file that cannot be parsed is an error, and is left exactly as it was.
        for broken in ["not json at all", "{\"v\":3,\"key\":\"short\"}", "{}"] {
            std::fs::write(&file, broken).unwrap();
            assert!(ensure_sync_key_in(&dir, "alice").is_err(), "{broken}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
        }
        // An I/O error that is not "not found" (here, a directory where the file should be) is one too.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(ensure_sync_key_in(&dir, "alice").is_err());
        assert!(file.is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sign_out_keeps_the_sync_key_and_another_account_never_uses_it() {
        let dir = temp_dir("key-owner");
        std::fs::write(dir.join("account.json"), "{}").unwrap();
        std::fs::write(dir.join(STATE_FILE), "{}").unwrap();
        let alice = ensure_sync_key_in(&dir, "alice").unwrap();
        clear_session_files(&dir);
        assert!(!dir.join("account.json").exists() && !dir.join(STATE_FILE).exists());
        assert!(
            dir.join(SYNC_KEY_FILE).exists(),
            "signing out keeps the Sync Key"
        );
        // The same account finds it again; another one starts its own and parks the first.
        assert_eq!(ensure_sync_key_in(&dir, "alice").unwrap(), alice);
        let bob = ensure_sync_key_in(&dir, "bob").unwrap();
        assert_ne!(bob, alice);
        assert!(parked_key_path(&dir, "alice").exists());
        // Back to the first account: its key returns, and bob's is parked in turn.
        assert_eq!(ensure_sync_key_in(&dir, "alice").unwrap(), alice);
        assert_eq!(ensure_sync_key_in(&dir, "bob").unwrap(), bob);
        // A file from before accounts were recorded belongs to whoever is signed in.
        let legacy = [9u8; 32];
        std::fs::write(
            dir.join(SYNC_KEY_FILE),
            json!({"v": 3, "key": format_recovery_code(&legacy)[6..]}).to_string(),
        )
        .unwrap();
        assert_eq!(ensure_sync_key_in(&dir, "carol").unwrap(), legacy);
        assert_eq!(
            read_key_file(&dir.join(SYNC_KEY_FILE)),
            KeyFile::Found {
                key: legacy,
                uid: Some("carol".into())
            }
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_recovery_key_replaces_the_key_only_after_the_old_one_is_backed_up() {
        let dir = temp_dir("key-replace");
        let own = ensure_sync_key_in(&dir, "alice").unwrap();
        let from_phone = [5u8; 32];
        replace_sync_key_in(&dir, &from_phone, "alice").unwrap();
        assert_eq!(ensure_sync_key_in(&dir, "alice").unwrap(), from_phone);
        assert_eq!(
            read_key_file(&previous_key_path(&dir)),
            KeyFile::Found {
                key: own,
                uid: Some("alice".into())
            }
        );
        // Replacing a key that belongs to another account parks that one.
        replace_sync_key_in(&dir, &[6u8; 32], "bob").unwrap();
        assert_eq!(
            read_key_file(&parked_key_path(&dir, "alice")),
            KeyFile::Found {
                key: from_phone,
                uid: Some("alice".into())
            }
        );
        // Only deleting the account removes its keys.
        remove_sync_key_in(&dir, "alice");
        assert!(!parked_key_path(&dir, "alice").exists() && !previous_key_path(&dir).exists());
        assert!(dir.join(SYNC_KEY_FILE).exists(), "bob's active key stays");
        remove_sync_key_in(&dir, "bob");
        assert!(!dir.join(SYNC_KEY_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_progress_belongs_to_one_account_and_cursors_never_pass_now() {
        let now = 1_800_000_000;
        let saved = json!({"uid": "alice", "media_sent_until": now + 9_999_999, "playback_sent_until": now + 5, "sent_until": now + 7,
            "taken_until": "2026-01-01T00:00:00Z", "seen": {"m|a": 5}, "keys_hash": "h", "last": 42});
        let st = parse_state(&saved, now);
        assert_eq!(
            (st.media_sent_until, st.playback_sent_until, st.sent_until),
            (now, now, now)
        );
        assert_eq!(st.uid, "alice");
        let bound = st.bound_to("alice");
        assert_eq!(bound.last, 42);
        assert!(bound.seen.contains_key("m|a") && bound.key_verified);
        // Another account starts over; a file from before the account was recorded is taken as its own.
        let other = parse_state(&saved, now).bound_to("bob");
        assert_eq!(
            (other.uid.as_str(), other.last, other.taken_until.clone()),
            ("bob", 0, None)
        );
        assert!(other.seen.is_empty() && !other.key_verified);
        let legacy = parse_state(&json!({"last": 7}), now).bound_to("bob");
        assert_eq!((legacy.uid.as_str(), legacy.last), ("bob", 7));
        // And the uid is saved with it.
        assert_eq!(state_json(&bound, &[])["uid"], "alice");
    }

    #[test]
    fn a_sync_that_outlives_its_session_writes_nothing() {
        let dir = temp_dir("state-gen");
        let path = dir.join(STATE_FILE);
        let st = State {
            uid: "alice".into(),
            last: 5,
            ..State::default()
        };
        let gen = SESSION_GEN.load(Acquire);
        assert!(save_state_checked(&path, gen, &st));
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
        // Sign-out (or another sign-in) bumps the generation: the late write is refused.
        SESSION_GEN.fetch_add(1, AcqRel);
        assert!(!save_state_checked(&path, gen, &st));
        assert!(
            !path.exists(),
            "sign-out is not undone by a sync still running"
        );
        assert!(still_signed_in(gen).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn commits_are_batched_by_count_and_by_bytes() {
        let batches = |writes: &[Value], most: usize| -> Vec<usize> {
            let (mut left, mut out) = (writes, vec![]);
            while !left.is_empty() {
                let now = next_batch(left.iter(), most);
                out.push(now);
                left = &left[now..];
            }
            out
        };
        let small: Vec<Value> = (0..450)
            .map(|i| json!({"delete": format!("d{i}")}))
            .collect();
        assert_eq!(batches(&small, COMMIT_MAX_WRITES), [200, 200, 50]);
        // After one that took too long: fewer writes, and fewer bytes with them.
        assert_eq!(batches(&small[..100], 40), [40, 40, 20]);
        // Big writes split on bytes (each about 600 KB here: four would be over the limit).
        let big: Vec<Value> = (0..7).map(|i| json!({"update": {"name": format!("n{i}"), "fields": {"sealed": {"stringValue": "x".repeat(600_000)}}}})).collect();
        assert_eq!(batches(&big, COMMIT_MAX_WRITES), [3, 3, 1]);
        assert_eq!(batches(&big[..2], 20), [1, 1]);
        // One write over the limit still goes, alone.
        let huge = [
            json!({"a": "x".repeat(COMMIT_MAX_BYTES + 10)}),
            json!({"b": 1}),
        ];
        assert_eq!(batches(&huge, COMMIT_MAX_WRITES), [1, 1]);
    }

    /// The first sync of a slow line used to read a page that broke off as "nothing new".
    #[test]
    fn an_answer_that_breaks_off_is_an_error() {
        use std::io::{Read, Write};
        crate::init_test_backend();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0u8; 4096]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n[{\"document");
            }
        });
        let ask = post_raw(format!("http://127.0.0.1:{port}/x"), json!({}), None);
        let got = runtime().unwrap().block_on(ask);
        assert!(got.is_err(), "taken for an answer: {got:?}");
    }

    #[test]
    fn a_row_too_big_to_sync_is_left_out_instead_of_failing_the_batch() {
        let key = [3u8; 32];
        let base = "projects/p/databases/(default)/documents";
        let normal = json!({"t": "m", "type": "movie", "id": "tt1", "meta": {"name": "x"}});
        assert!(fitting_item_write(base, "u", "d1", &normal, &key)
            .unwrap()
            .is_some());
        // Too big, but its synopsis and episode list can go: it syncs without them.
        let bulky = json!({"t": "m", "type": "series", "id": "tt2", "meta": {"name": "x", "description": "d".repeat(300_000), "videos": []}});
        let write = fitting_item_write(base, "u", "d2", &bulky, &key)
            .unwrap()
            .unwrap();
        assert!(
            write["update"]["fields"]["sealed"]["stringValue"]
                .as_str()
                .unwrap()
                .len()
                <= MAX_SEALED_BYTES
        );
        // Nothing to trim: left out.
        let hopeless =
            json!({"t": "m", "type": "series", "id": "tt3", "blob": "b".repeat(400_000)});
        assert!(fitting_item_write(base, "u", "d3", &hopeless, &key)
            .unwrap()
            .is_none());
        assert!(item_write(base, "u", "d3", &hopeless, &key).is_err());
    }

    /// Whoever holds a session but not the Sync Key can write documents: nothing in them counts.
    #[test]
    fn what_is_not_sealed_with_the_accounts_key_is_nobodys_word() {
        let key = [4u8; 32];
        let row = json!({"t": "m", "type": "movie", "id": "tt1"});
        let plain = json!({"data": {"stringValue": row.to_string()}});
        assert_eq!(open_item_fields(&plain, &key), ItemOpen::Empty);
        let sealed = seal(&key, row.to_string().as_bytes()).unwrap();
        let version =
            |v: &str| json!({"sealed": {"stringValue": sealed}, "v": {"integerValue": v}});
        assert_eq!(open_item_fields(&version("3"), &key), ItemOpen::Ok(row));
        assert_eq!(open_item_fields(&version("2"), &key), ItemOpen::Empty);
        // The same for the settings document, which names add-ons to install.
        let payload = json!({"addons": {"urls": ["https://a.example/manifest.json"]}});
        let plain = json!({"data": {"stringValue": payload.to_string()}});
        assert_eq!(open_keys_payload(&key, &plain), KeysOpen::Empty);
        let old = seal(&[9u8; 32], payload.to_string().as_bytes()).unwrap();
        let old = json!({"sealed": {"stringValue": old}, "v": {"integerValue": "2"}});
        assert_eq!(open_keys_payload(&key, &old), KeysOpen::Empty);
    }

    #[test]
    fn a_push_never_silently_replaces_a_newer_remote_configuration() {
        // Edited here AND saved elsewhere since the last sync: merge.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h2",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h3"),
                remote_updated: 200,
            }),
            KeysSyncAction::Merge
        );
        // First sync of a device that has its own settings, against an account that has others: merge.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h2",
                last_synced_hash: "",
                last_synced_updated: 0,
                remote_has_keys: true,
                remote_hash: Some("h3"),
                remote_updated: 200,
            }),
            KeysSyncAction::Merge
        );
        // Edited here, nothing new there: still a plain push.
        assert_eq!(
            decide_keys_sync(&KeysSyncInput {
                local_has_keys: true,
                local_hash: "h2",
                last_synced_hash: "h1",
                last_synced_updated: 100,
                remote_has_keys: true,
                remote_hash: Some("h1"),
                remote_updated: 100,
            }),
            KeysSyncAction::Push
        );
        let local = json!({"stream_language": "italian", "addons": {"urls": ["https://a.example/m.json"]},
            "prefs": {"auto_next": false, "sub_scale": 1.2}, "track_prefs": {"tt1": {"audio": "ita"}}});
        let remote = json!({"stream_language": "english", "addons": {"urls": ["https://b.example/m.json", "https://a.example/m.json"]},
            "prefs": {"auto_next": true, "sub_bg": true}, "track_prefs": {"tt2": {"audio": "eng"}}});
        // Both were changed on this device since the two last agreed.
        let last =
            json!({"stream_language": "english", "prefs": {"auto_next": true, "sub_scale": 1.0}});
        let merged = merge_keys(&local, &remote, None, Some(&last));
        assert_eq!(merged["stream_language"], "italian");
        assert_eq!(
            merged["addons"]["urls"],
            json!(["https://b.example/m.json", "https://a.example/m.json"]),
            "add-ons from both, once each"
        );
        assert_eq!(
            merged["prefs"],
            json!({"auto_next": false, "sub_bg": true, "sub_scale": 1.2})
        );
        assert!(
            merged["track_prefs"]["tt1"].is_object() && merged["track_prefs"]["tt2"].is_object()
        );
        // What only the other device changed is the other device's.
        let last = json!({"stream_language": "italian", "prefs": {"auto_next": false}});
        let merged = merge_keys(&local, &remote, None, Some(&last));
        assert_eq!(merged["stream_language"], "english");
        assert_eq!(merged["prefs"]["auto_next"], true);
    }

    #[test]
    fn a_device_that_signs_in_takes_the_accounts_choices() {
        let account = json!({"stream_language":"italian","addons":{"urls":["https://a.example/m.json"]},
            "prefs":{"audio_night_mode":true,"auto_next":false},"track_prefs":{"s|tt1|x":{"audio":"jpn","at":50}}});
        let tv = json!({"stream_language":"english","addons":{"urls":["https://b.example/m.json"]},
            "prefs":{"audio_night_mode":false,"auto_next":true,"say_again":false},"track_prefs":{"s|tt1|x":{"audio":"eng","at":9}}});
        let merged = merge_keys(&tv, &account, None, None);
        assert_eq!(merged["stream_language"], "italian");
        assert_eq!(
            merged["prefs"],
            json!({"audio_night_mode":true,"auto_next":false,"say_again":false})
        );
        assert_eq!(
            merged["track_prefs"]["s|tt1|x"]["audio"], "jpn",
            "the later choice"
        );
        assert_eq!(
            merged["addons"]["urls"].as_array().unwrap().len(),
            2,
            "add-ons of both"
        );
    }

    #[test]
    fn going_back_to_the_systems_language_is_a_choice_too() {
        let mut settings = Settings::default();
        assert!(prefs_snapshot(&settings, None)
            .get("app_language")
            .is_none());
        settings.app_language = Some("english".into());
        let had = prefs_snapshot(&settings, None);
        assert_eq!(had["app_language"], "english");
        settings.app_language = None;
        let back = prefs_snapshot(&settings, Some(&had));
        assert!(back.get("app_language").is_some_and(Value::is_null));
        // And it stays said, or the next push of another device would bring the language back.
        assert!(prefs_snapshot(&settings, Some(&back))
            .get("app_language")
            .is_some());
        assert!(
            back.get("max_bitrate_mbps").is_none(),
            "a device's own line"
        );
    }

    #[test]
    fn a_device_without_the_key_waits_for_it() {
        assert!(is_due(true, 0, true, false) && is_due(false, 24, true, false));
        assert!(!is_due(false, 23, true, false) && !is_due(true, 0, false, false));
        assert!(!is_due(true, 99, true, true));
    }

    #[test]
    fn a_refused_link_says_what_was_wrong() {
        assert!(link_refused(403).contains("expired") && link_refused(400).contains("expired"));
        assert!(!link_refused(503).contains("expired"));
    }

    #[test]
    fn progress_that_did_not_change_is_not_written_again() {
        let dir = temp_dir("same");
        let path = dir.join(STATE_FILE);
        let mut st = State {
            uid: "a".into(),
            last: 1_000,
            ..State::default()
        };
        write_state_to(&path, &st);
        std::fs::write(&path, "mine").unwrap();
        st.last = 1_120;
        write_state_to(&path, &st);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "mine",
            "only the time went by"
        );
        st.last = 1_000 + STATE_TIME_SECS;
        write_state_to(&path, &st);
        assert!(std::fs::read_to_string(&path).unwrap().contains("last"));
        st.media_sent_until = 5;
        std::fs::write(&path, "mine").unwrap();
        write_state_to(&path, &st);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("media_sent_until"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subtitle_colours_must_be_a_hash_and_six_hex_digits() {
        for ok in ["#ffffff", "#00FF7a", "#123456"] {
            assert!(valid_sub_color(ok), "{ok}");
        }
        for bad in [
            "ffffff",
            "#fff",
            "#ggg000",
            "#12345",
            "#1234567",
            "#12345é",
            "red",
            "",
            "#\u{1F600}ab",
        ] {
            assert!(!valid_sub_color(bad), "{bad}");
        }
    }

    #[test]
    fn credential_too_old_and_sign_out_errors_read_in_the_apps_words() {
        assert!(auth_error("CREDENTIAL_TOO_OLD_LOGIN_AGAIN").contains("sign in again"));
        assert_eq!(
            auth_error("CREDENTIAL_TOO_OLD_LOGIN_AGAIN : details"),
            auth_error("CREDENTIAL_TOO_OLD_LOGIN_AGAIN")
        );
        assert_eq!(
            auth_error("TOKEN_EXPIRED"),
            "You were signed out. Sign in again."
        );
    }

    #[test]
    fn pulled_rows_clamp_future_timestamps_and_detect_create_races() {
        let mut st = State::default();
        let horizon = 2_000_000_300;
        let mut row = json!({"t": "m", "type": "movie", "id": "tt1", "addon_url": "a", "updated": 9_999_999_999i64});
        let key = row_key(&row);
        assert!(record_pulled_row(&key, &mut row, horizon, &mut st));
        assert_eq!(row["updated"].as_i64(), Some(horizon));
        assert_eq!(st.seen.get(&key), Some(&stamp_of(&row)));
        assert!(st.known.contains(&key));
        assert!(
            !record_pulled_row(&key, &mut row, horizon, &mut st),
            "no news"
        );
        // The same second, but another half of it changed: news.
        row["marks_at"] = json!(horizon - 5);
        assert!(record_pulled_row(&key, &mut row, horizon, &mut st));

        assert!(is_create_precondition_failure(409, &json!({})));
        assert!(is_create_precondition_failure(
            400,
            &json!({"error": {"status": "FAILED_PRECONDITION"}})
        ));
        assert!(is_create_precondition_failure(
            400,
            &json!({"error": {"status": "ALREADY_EXISTS"}})
        ));
        assert!(!is_create_precondition_failure(
            400,
            &json!({"error": {"status": "INVALID_ARGUMENT", "message": "bad field"}})
        ));
    }

    #[test]
    fn failures_back_off_and_hiccups_are_told_from_real_errors() {
        assert_eq!(
            [1, 2, 3, 4, 5, 6, 7, 20].map(backoff_secs),
            [30, 60, 120, 240, 480, 900, 900, 900]
        );
        let hiccup = anyhow::Error::new(Transient(
            "Couldn't check for the phone (no connection). Trying again…".into(),
        ));
        assert!(is_transient(&hiccup) && !is_transient(&anyhow!("The code didn't match.")));
        assert!(
            is_transient(&hiccup.context("while waiting")),
            "still found under context"
        );
    }

    /// A device in a test: its own store and progress, and the account's documents, sealed.
    struct Device {
        core: Core,
        st: State,
        taken: usize,
    }
    const KEY: [u8; 32] = [7; 32];
    /// The account's documents by name, each with its place in the order they were written in.
    #[derive(Default)]
    struct Cloud {
        docs: BTreeMap<String, (usize, Value)>,
        writes: usize,
    }
    impl Cloud {
        fn put(&mut self, name: &str, fields: Value) {
            self.writes += 1;
            self.docs.insert(name.to_owned(), (self.writes, fields));
        }
        fn len(&self) -> usize {
            self.writes
        }
        /// Written after `taken`, oldest first.
        fn since(&self, taken: usize) -> Vec<(String, Value)> {
            let mut new: Vec<_> = self
                .docs
                .iter()
                .filter(|(_, (at, _))| *at > taken)
                .collect();
            new.sort_by_key(|(_, (at, _))| *at);
            new.into_iter()
                .map(|(name, (_, fields))| (name.clone(), fields.clone()))
                .collect()
        }
        fn rows_since(&self, taken: usize) -> Vec<Value> {
            let open = |(_, fields): &(String, Value)| match open_item_fields(fields, &KEY) {
                ItemOpen::Ok(row) => row,
                other => panic!("{other:?}"),
            };
            self.since(taken).iter().map(open).collect()
        }
    }

    impl Device {
        fn new(dir: &Path, name: &str) -> Self {
            Self {
                core: Core::open(dir.join(name)).unwrap(),
                st: State::default(),
                taken: 0,
            }
        }
        async fn run(&self, op: Value) -> Value {
            self.core.execute(op).await.unwrap()
        }
        async fn film(&self, op: &str, saved: bool) -> Value {
            self.run(
                json!({"op":op,"type":"movie","id":"tt1","addon_url":CINEMETA,"saved":saved,
                "position_ms":1000,"duration_ms":9000,"meta":{"name":"Film"}}),
            )
            .await
        }
        async fn item(&self) -> Value {
            self.run(json!({"op":"item","type":"movie","id":"tt1","addon_url":CINEMETA}))
                .await["item"]
                .clone()
        }
        async fn saved(&self) -> bool {
            self.item().await["library"] == true
        }
        /// As `Pass::take` takes and `Pass::give` then sends; how many rows changed something here.
        async fn sync(&mut self, cloud: &mut Cloud) -> u64 {
            let horizon = Core::now() + MAX_REMOTE_SKEW_SECS;
            let page = open_page(&cloud.since(self.taken), &KEY, horizon, &mut self.st);
            assert!(!page.wrong_key);
            self.taken = cloud.len();
            let done = self
                .run(json!({"op":"sync_apply","media":page.media,"playback":page.playback}))
                .await;
            note_merged(&done, &mut self.st);
            self.send(cloud, || {}).await;
            done["applied"].as_u64().unwrap()
        }
        async fn send(&mut self, cloud: &mut Cloud, meanwhile: impl FnOnce()) {
            let also = |of_video: bool| -> Vec<Value> {
                let rows = self.st.again.values();
                rows.filter(|r| r["video_id"].is_string() == of_video)
                    .cloned()
                    .collect()
            };
            let changes = self
                .run(
                    json!({"op":"sync_changes","media_since":self.st.media_sent_until,
                    "playback_since":self.st.playback_sent_until,
                    "also_media":also(false),"also_playback":also(true)}),
                )
                .await;
            meanwhile();
            let read_at = changes["now"].as_i64().unwrap();
            let mut gone = newest_forgotten(&self.st.forgotten);
            for list in ["media", "playback"] {
                let rows = changes[list].as_array().unwrap();
                for out in outgoing(rows, true, ("b", "u"), &KEY, &self.st, &mut gone).unwrap() {
                    let name = out.write["update"]["name"].as_str().unwrap();
                    cloud.put(name, out.write["update"]["fields"].clone());
                    out.sent(&mut self.st, read_at);
                }
                let newest = rows.last().and_then(|r| r["updated"].as_i64()).unwrap_or(0);
                let cursor = if list == "media" {
                    &mut self.st.media_sent_until
                } else {
                    &mut self.st.playback_sent_until
                };
                *cursor = next_cursor(*cursor, newest, read_at);
            }
            self.st.again.clear();
            for (key, row) in gone {
                let name = item_name(&KEY, &key);
                let write = fitting_item_write("b", "u", &name, &row, &KEY)
                    .unwrap()
                    .unwrap();
                cloud.put(
                    &format!("b/users/u/items/{name}"),
                    write["update"]["fields"].clone(),
                );
            }
            self.st.forgotten.clear();
            for name in std::mem::take(&mut self.st.old_names) {
                cloud.docs.remove(&name);
            }
        }
    }

    fn in_two_stores(tag: &str, test: impl AsyncFnOnce(&mut Device, &mut Device, &mut Cloud)) {
        let dir = temp_dir(tag);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (mut a, mut b) = (Device::new(&dir, "a"), Device::new(&dir, "b"));
            test(&mut a, &mut b, &mut Cloud::default()).await;
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_title_taken_out_of_the_library_stays_out() {
        in_two_stores("sync-unsave", async |a, b, cloud| {
            a.film("set_library", true).await;
            a.sync(cloud).await;
            b.sync(cloud).await;
            assert!(b.saved().await);
            a.film("set_library", false).await;
            assert_eq!(a.sync(cloud).await, 0, "its own upload brings nothing");
            assert!(!a.saved().await);
            assert_eq!(b.sync(cloud).await, 1);
            assert!(!b.saved().await, "the removal reached the other device");
            assert_eq!(a.sync(cloud).await + b.sync(cloud).await, 0, "settled");
            let sent = cloud.len();
            a.sync(cloud).await;
            b.sync(cloud).await;
            assert_eq!(cloud.len(), sent, "and nothing goes round and round");
        });
    }

    #[test]
    fn rows_of_an_earlier_version_are_taken_and_ours_are_the_ones_it_reads() {
        in_two_stores("sync-old", async |a, b, cloud| {
            // Exactly what 0.17 sends: no field added since.
            let now = now_secs() - 60;
            for row in [
                json!({"t":"m","type":"movie","id":"tt1","addon_url":CINEMETA,"meta":{"name":"Film"},"saved":true,"watched":false,
                    "position_ms":0,"duration_ms":0,"watched_ms":0,"liked":1,"video_id":null,"updated":now}),
                json!({"t":"p","type":"series","id":"tt5","addon_url":CINEMETA,"video_id":"tt5:1:1","position_ms":0,"duration_ms":0,
                    "watched_ms":0,"watched":true,"updated":now}),
            ] {
                let name = named_the_old_way(&row_key(&row));
                let write = fitting_item_write("b", "u", &name, &row, &KEY)
                    .unwrap()
                    .unwrap();
                cloud.put(
                    &format!("b/users/u/items/{name}"),
                    write["update"]["fields"].clone(),
                );
            }
            assert_eq!(a.sync(cloud).await, 2);
            assert!(a.saved().await);
            // Their names told what they were: they go under new ones, and the old are gone.
            assert_eq!((cloud.len(), cloud.docs.len()), (4, 2));
            assert!(cloud.docs.keys().all(|name| {
                let rows = cloud.rows_since(0);
                rows.iter()
                    .any(|r| name.ends_with(&item_name(&KEY, &row_key(r))))
            }));
            a.sync(cloud).await;
            assert_eq!(cloud.len(), 4, "once");
            // A title marked by episode only: 0.17 reads the fields it knows, and a newer
            // device gets the name with them.
            a.run(
                json!({"op":"mark_videos","type":"series","id":"tt6","addon_url":CINEMETA,
                "video_ids":["tt6:1:1"],"watched":true,"meta":{"name":"Show"}}),
            )
            .await;
            a.film("set_library", false).await;
            a.run(
                json!({"op":"feedback","type":"movie","id":"tt1","addon_url":CINEMETA,"value":0}),
            )
            .await;
            a.sync(cloud).await;
            let rows = cloud.rows_since(4);
            assert_eq!(rows.len(), 2);
            for field in [
                "type",
                "id",
                "addon_url",
                "updated",
                "watched_ms",
                "position_ms",
            ] {
                assert!(rows.iter().all(|r| !r[field].is_null()), "{field}");
            }
            assert_eq!(rows[0]["saved"], json!(false));
            b.sync(cloud).await;
            let history = b.run(json!({"op":"history"})).await;
            assert!(history["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == "tt6" && i["name"] == "Show"));
        });
    }

    #[test]
    fn a_change_made_while_uploading_is_sent_next_time() {
        // A row stamped ahead of this clock is in the page: what changed after the page was read
        // is still later than the cursor.
        assert_eq!(next_cursor(0, 1_200, 1_000), 999);
        assert_eq!(next_cursor(0, 900, 1_000), 899);
        assert_eq!(next_cursor(950, 0, 1_000), 950);
        in_two_stores("sync-during", async |a, _, cloud| {
            a.run(json!({"op":"sync_apply","playback":[],"media":[{"type":"movie","id":"tt7","addon_url":CINEMETA,
                "saved":true,"updated":now_secs() + 200}]}))
                .await;
            a.st.known.insert(format!("m|movie|tt7|{CINEMETA}"));
            a.send(cloud, || {}).await;
            a.film("set_library", true).await;
            a.send(cloud, || {}).await;
            assert_eq!(cloud.len(), 2);
        });
    }

    /// A film is playing on the television; saved on the phone, it stays saved, and the place in
    /// it goes on moving.
    #[test]
    fn a_heart_given_while_a_film_plays_elsewhere_stays() {
        in_two_stores("sync-halves", async |tv, phone, cloud| {
            let play = |at: i64| {
                json!({"op":"progress","type":"movie","id":"tt1","addon_url":CINEMETA,
                "position_ms":at,"duration_ms":9_000_000,"meta":{"name":"Film"}})
            };
            tv.run(play(600_000)).await;
            tv.sync(cloud).await;
            phone.sync(cloud).await;
            phone.film("set_library", true).await;
            tv.run(play(1_200_000)).await;
            phone.sync(cloud).await;
            tv.sync(cloud).await;
            tv.run(play(1_800_000)).await;
            tv.sync(cloud).await;
            phone.sync(cloud).await;
            for device in [&*tv, &*phone] {
                let i = device.item().await;
                assert_eq!(
                    (i["library"].clone(), i["position_ms"].clone()),
                    (json!(true), json!(1_800_000))
                );
            }
            let settled = cloud.len();
            for _ in 0..3 {
                tv.sync(cloud).await;
                phone.sync(cloud).await;
            }
            assert_eq!(cloud.len(), settled, "and nothing goes round and round");
        });
    }

    /// The computer's own marks of January, the phone's place of February: a first sync keeps both.
    #[test]
    fn a_first_sync_keeps_what_each_device_had() {
        in_two_stores("sync-first", async |computer, phone, cloud| {
            computer.film("set_library", true).await;
            computer.run(json!({"op":"feedback","type":"movie","id":"tt1","addon_url":CINEMETA,"value":1})).await;
            tokio::time::sleep(Duration::from_millis(1100)).await;
            phone.film("progress", false).await;
            phone.sync(cloud).await;
            computer.sync(cloud).await;
            phone.sync(cloud).await;
            for device in [&*computer, &*phone] {
                let i = device.item().await;
                assert_eq!(
                    (
                        i["library"].clone(),
                        i["liked"].clone(),
                        i["position_ms"].clone()
                    ),
                    (json!(true), json!(1), json!(1000))
                );
            }
        });
    }

    #[test]
    fn a_removed_title_goes_everywhere_under_its_new_name_too() {
        in_two_stores("sync-forget", async |a, b, cloud| {
            a.film("set_library", true).await;
            a.sync(cloud).await;
            b.sync(cloud).await;
            a.film("set_library", false).await;
            let done = a
                .run(json!({"op":"forget","type":"movie","id":"tt1","addon_url":CINEMETA}))
                .await;
            a.st.forgotten.push(json!({"t":"m","type":"movie","id":"tt1","addon_url":CINEMETA,"updated":done["updated"],"deleted":true}));
            a.sync(cloud).await;
            assert_eq!(cloud.docs.len(), 1);
            b.sync(cloud).await;
            assert!(b.item().await.is_null());
        });
    }

    #[test]
    fn a_failed_account_deletion_sends_everything_again() {
        in_two_stores("sync-delete", async |a, b, cloud| {
            a.film("set_library", true).await;
            a.film("progress", true).await;
            a.sync(cloud).await;
            // The account's documents went, and then the connection.
            *cloud = Cloud::default();
            a.taken = 0;
            a.sync(cloud).await;
            assert!(cloud.docs.is_empty(), "nothing would go back by itself");
            a.st.send_all_again();
            a.sync(cloud).await;
            b.sync(cloud).await;
            assert!(b.saved().await);
        });
        let mut st = State {
            keys_hash: "h".into(),
            keys_updated: 5,
            key_verified: true,
            ..State::default()
        };
        st.send_all_again();
        assert!(st.keys_hash.is_empty() && st.keys_updated == 0 && st.key_verified);
    }

    #[test]
    fn deleting_an_account_asks_for_a_fresh_sign_in_first() {
        let token = |auth: i64, iat: i64| {
            let claims = json!({"auth_time": auth, "iat": iat, "exp": iat + 3600}).to_string();
            format!(
                "h.{}.s",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims)
            )
        };
        // This device's clock is a day ahead of the service's.
        let now = 1_000_000 + 86_400;
        let expires = now + 3600 - 60;
        assert_eq!(
            sign_in_age(&token(1_000_000, 1_000_000), expires, now),
            Some(0)
        );
        assert_eq!(
            sign_in_age(&token(1_000_000, 1_000_000), expires, now + 500),
            Some(500)
        );
        assert_eq!(
            sign_in_age(&token(900_000, 1_000_000), expires, now),
            Some(100_000),
            "a renewed token still says when you signed in"
        );
        assert_eq!(sign_in_age("not a token", expires, now), None);
    }

    /// An ID token whose sign-in was made at `at`.
    fn token_of(at: i64) -> String {
        let claims = json!({"auth_time": at, "iat": at, "exp": at + 3600}).to_string();
        let b64 = |t: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(t);
        format!("{}.{}.sig", b64("{}"), b64(&claims))
    }

    /// Regression: nobody could end a session: a television that was sold stayed signed in.
    #[test]
    fn ending_the_other_sign_ins_ends_the_older_ones_only() {
        let mine = signed_in_at(&token_of(5_000)).unwrap();
        let write = access_write("projects/p/databases/(default)/documents", "u", mine);
        let access = &write["update"]["fields"];
        assert!(ends_sign_in(access, 4_999), "a television from before");
        assert!(!ends_sign_in(access, 5_000), "this one");
        assert!(!ends_sign_in(access, 5_001), "one made since");
        assert!(!ends_sign_in(&json!({}), 1), "nobody ended anything");
        assert!(write["update"]["name"]
            .as_str()
            .unwrap()
            .ends_with("/users/u/config/access"));
    }

    /// The account goes on with a key the ended sign-ins do not have, and only once: a sync that
    /// broke off goes on with the new one.
    #[test]
    fn the_account_gets_a_new_key_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let old = ensure_sync_key_in(dir.path(), "me").unwrap();
        assert_eq!(key_to_go_on_with(dir.path(), "me", old, None).unwrap(), old);
        let tag = key_tag(&old);
        let new = key_to_go_on_with(dir.path(), "me", old, Some(&tag)).unwrap();
        assert_ne!(new, old);
        assert_eq!(ensure_sync_key_in(dir.path(), "me").unwrap(), new);
        let again = key_to_go_on_with(dir.path(), "me", new, Some(&tag)).unwrap();
        assert_eq!(again, new, "the next sync does not make another");
        // The old one is kept aside, as whenever a key is replaced.
        assert!(matches!(
            read_key_file(&previous_key_path(dir.path())),
            KeyFile::Found { key, .. } if key == old
        ));
        // The note survives a restart.
        let st = State {
            renewing: Some(tag.clone()),
            ..State::default()
        };
        assert_eq!(parse_state(&state_json(&st, &[]), 0).renewing, Some(tag));
        assert_eq!(parse_state(&json!({}), 0).renewing, None);
    }

    #[test]
    fn add_ons_that_failed_to_install_stay_in_the_account() {
        let urls = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        let (x, y) = (
            "https://x.example/manifest.json",
            "https://y.example/manifest.json",
        );
        let adopted = json!({"addons": {"urls": [x], "removed": []}});
        assert_eq!(still_pending(&[], urls(&[x]), &adopted), [x]);
        assert_eq!(
            still_pending(&urls(&[x, y]), Vec::new(), &adopted),
            [y],
            "installed now, and one a device from before this left out"
        );
        let removed = json!({"addons": {"urls": [], "removed": [crate::addons::link_tag(y)]}});
        assert!(still_pending(&urls(&[y]), Vec::new(), &removed).is_empty());
        // Kept with the sync progress; a file from before has neither.
        let mut st = State {
            addons_pending: urls(&[x]),
            ..State::default()
        };
        st.keys_synced(&json!({"addons": {"urls": [x, y]}}), 9);
        let back = parse_state(&state_json(&st, &[]), now_secs());
        assert_eq!((back.addons_pending, back.keys_updated), (urls(&[x]), 9));
        assert_eq!(back.keys_addons.map(|a| a.len()), Some(2));
        let old = parse_state(&json!({"last": 7, "keys_hash": "h"}), now_secs());
        assert!(old.keys_addons.is_none() && old.addons_pending.is_empty());
    }
}
