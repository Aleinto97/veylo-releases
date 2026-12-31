//! Updates from the public releases repo, on Windows, macOS, Linux, Android and LG's televisions.
//!
//! At launch and every few hours an installed copy asks GitHub for the latest release. A newer one
//! with this platform's file, in a list of checksums that Veylo's own key signed (`signed.rs`), is
//! offered in the update pill (`app/view/chrome.rs`). Update downloads it and checks it
//! ([`fetch`]); [`apply`] installs it, at once or when the film that began meanwhile is over: the
//! desktop platforms hand the file to a small script (`updater/apply-*`) that waits for Veylo to
//! quit, tries the new copy, swaps the install folders and brings the old one back when the new one
//! does not start; Android hands the APK to the system installer (`crate::android::install_update`), and
//! an LG television's script hands the package to the set's own. A television asks nobody ([`by_itself`]):
//! what was found is fetched while no film is on, and goes in once Veylo is left.
//!
//! Files and folders are named as the Dioxus and Flutter clients named them, so a release installs
//! over either of them. Only public release metadata is fetched: no account, key or setting is ever
//! sent.
#[cfg(not(target_os = "android"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use veylo_base::error::{error, Context, Result};
use veylo_base::task;
use veylo_http::{Client, Redirects};

mod signed;

/// The public repo: its releases are the builds (published by .github/workflows/release.yml).
pub const REPO: &str = "Aleinto97/veylo-releases";

/// The build for CI's Android emulator, which no release has: it updates from CI's stand-in for GitHub alone.
const EMULATOR: bool = cfg!(all(target_os = "android", target_arch = "x86_64"));

/// This platform's release asset; `None` where releases aren't packaged (an Intel Mac, Windows on ARM).
pub const ASSET: Option<&str> = if cfg!(feature = "webos") {
    Some("veylo-webos.ipk")
} else if cfg!(all(target_os = "android", target_arch = "arm")) {
    Some("veylo-android-armv7.apk")
} else if cfg!(all(target_os = "android", target_arch = "aarch64")) {
    Some("veylo-android-arm64.apk")
} else if EMULATOR {
    Some("veylo-android-x86_64-test.apk")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("veylo-windows-x64.zip")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("veylo-macos-arm64.zip")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("veylo-linux-x64.tar.gz")
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some("veylo-linux-arm64.tar.gz")
} else {
    None
};

/// This build's version (`[package] version` in Cargo.toml); releases are tagged `v<version>`.
pub const RUNNING_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The release file for an OS and CPU as Rust names them (`std::env::consts`); [`ASSET`] is this
/// build's. Every client publishes the same names, so each one's updater installs the others'.
#[cfg_attr(not(test), allow(dead_code))]
pub fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("android", "arm") => "veylo-android-armv7.apk",
        ("android", "aarch64") => "veylo-android-arm64.apk",
        ("windows", "x86_64") => "veylo-windows-x64.zip",
        ("macos", "aarch64") => "veylo-macos-arm64.zip",
        ("linux", "x86_64") => "veylo-linux-x64.tar.gz",
        ("linux", "aarch64") => "veylo-linux-arm64.tar.gz",
        _ => return None,
    })
}

/// A newer release with this platform's file on GitHub's hosts and a valid 64-hex SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
}

impl Release {
    /// A release that only exists on screen (`VEYLO_UPDATE_PREVIEW`, see `app.rs`): it has no
    /// file and no checksum, so installing it fails closed before anything is fetched.
    pub fn preview(version: &str) -> Self {
        Self {
            version: version.into(),
            url: String::new(),
            sha256: String::new(),
        }
    }
}

/// What a `releases/latest` answer offers this build: a newer release that has this platform's file,
/// the list of its files' checksums and the signature of that list.
#[derive(Debug, PartialEq)]
struct Offer {
    version: String,
    url: String,
    /// What GitHub says the file's checksum is: it has to be what the signed list says.
    digest: Option<String>,
    sums_url: String,
    signature_url: String,
}

/// The list of a release's checksums, and its signature beside it.
const SUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.sig";

/// Read a `releases/latest` answer: is `tag_name` newer than `current`, with `asset` on GitHub's
/// hosts, and signed? Whatever is missing, nothing is offered.
fn offer(v: &veylo_base::json::Value, asset: &str, current: &str) -> Option<Offer> {
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_owned();
    if !newer(&version, current) {
        return None;
    }
    let assets = v["assets"].as_array()?;
    let entry = |name: &str| assets.iter().find(|a| a["name"] == name);
    let link = |name: &str| {
        let url = entry(name)?["browser_download_url"].as_str()?;
        is_allowed_release_url(url).then(|| url.to_owned())
    };
    Some(Offer {
        version,
        url: link(asset)?,
        digest: parse_github_digest(entry(asset)?["digest"].as_str()),
        sums_url: link(SUMS)?,
        signature_url: link(SIGNATURE)?,
    })
}

/// The checksum of `asset` in a release's list, if Veylo's key signed the list and it is the one of
/// that version (an older list is as well signed).
fn signed_checksum(
    list: &str,
    signature: &str,
    key: &str,
    version: &str,
    asset: &str,
) -> Result<String> {
    signed::check(list.as_bytes(), signature, key)?;
    let of = list.lines().next().and_then(|l| l.strip_prefix("# Veylo "));
    veylo_base::ensure!(of.map(str::trim) == Some(version), "another release's list");
    parse_sha256sums(list, asset).context("the list lacks the file")
}
/// The key that signs releases: Veylo's own, and for CI's stand-in for GitHub the one it names.
fn release_key() -> String {
    feed()
        .and_then(|_| stand_in("VEYLO_UPDATE_KEY"))
        .unwrap_or_else(|| signed::KEY.to_owned())
}

/// Keep only safe path characters from a release version string.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
fn safe_version(version: &str) -> String {
    let clean: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(48)
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        "update".into()
    } else {
        clean
    }
}

/// Extract a 64-hex SHA-256 digest from GitHub's asset `digest` field ("sha256:<hex>").
fn parse_github_digest(digest: Option<&str>) -> Option<String> {
    let hex = digest?.strip_prefix("sha256:")?.trim();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

/// Parse a `SHA256SUMS.txt` file ("<64-hex>  <filename>") for a specific asset name.
fn parse_sha256sums(text: &str, asset: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hex) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let name = name.trim_start_matches('*');
        if name == asset && hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hex.to_ascii_lowercase());
        }
    }
    None
}

/// A version's numbers: "v1.2.3-beta" is [1, 2, 3] (a "v" before and a suffix after are left out);
/// a version without a number at its start is [].
fn parse(version: &str) -> Vec<u64> {
    let v = version.trim().trim_start_matches('v');
    let end = v
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(v.len());
    v[..end].split('.').map_while(|p| p.parse().ok()).collect()
}

/// Whether `latest` is a higher version than `current`, number by number ("0.10.0" > "0.9.3").
/// Also the add-ons' update check (`addons.rs`).
pub fn newer(latest: &str, current: &str) -> bool {
    let (a, b) = (parse(latest), parse(current));
    !a.is_empty() && a > b
}

const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;

/// CI's stand-in for GitHub (`VEYLO_UPDATE_FEED`, see `tools/ci/fake-release.py`): honoured only
/// as an http(s) URL on this machine's loopback, so it can never send an update elsewhere.
fn feed() -> Option<&'static str> {
    static FEED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FEED.get_or_init(|| stand_in("VEYLO_UPDATE_FEED").and_then(|f| loopback_base(&f)))
        .as_deref()
}
/// What CI set: an environment variable, and in the emulator a property of the system (`debug.veylo_update_feed`).
fn stand_in(name: &str) -> Option<String> {
    #[cfg(target_os = "android")]
    if EMULATOR {
        let name = format!("debug.{}", name.to_ascii_lowercase());
        return crate::android::property(&std::ffi::CString::new(name).ok()?);
    }
    std::env::var(name).ok()
}

/// `raw` as a base URL without its trailing slash when it is plain http(s) on loopback.
fn loopback_base(raw: &str) -> Option<String> {
    let parsed = veylo_base::url::Url::parse(raw.trim()).ok()?;
    let loopback = match parsed.host()? {
        veylo_base::url::Host::Ipv4(ip) => ip.is_loopback(),
        veylo_base::url::Host::Ipv6(ip) => ip.is_loopback(),
        veylo_base::url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
    };
    (matches!(parsed.scheme(), "http" | "https")
        && loopback
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none())
    .then(|| parsed.as_str().trim_end_matches('/').to_owned())
}

/// Where `releases/latest` is asked: GitHub's API, or the loopback feed.
fn api_base() -> &'static str {
    feed().unwrap_or("https://api.github.com")
}

pub fn is_allowed_release_url(url: &str) -> bool {
    allowed_with(url, feed())
}

/// A release file (or checksum list) may come from GitHub's hosts over https, or from under the
/// loopback feed when one is set.
fn allowed_with(url: &str, feed: Option<&str>) -> bool {
    if let Some(base) = feed {
        let under = url
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'));
        let same_origin = veylo_base::url::Url::parse(url)
            .ok()
            .zip(veylo_base::url::Url::parse(base).ok())
            .is_some_and(|(u, b)| {
                u.is_same_origin(&b) && u.username().is_empty() && u.password().is_none()
            });
        if under && same_origin {
            return true;
        }
    }
    let Ok(parsed) = veylo_base::url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    // Default https port only, and exactly the hosts GitHub serves release files from (the
    // download link and its asset-CDN redirects); the API is called directly, never redirected to.
    parsed.port().is_none()
        && matches!(
            host.as_str(),
            "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
        )
}

/// Quit right after the update helper started, so it can replace the files. Not
/// `std::process::exit`: that runs atexit hooks and static destructors while the window, GL and
/// player threads are still alive (a crash on the way out). Everything worth keeping was
/// flushed before the helper started.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn quit_for_update(version: &str) -> ! {
    use std::io::Write;
    if ANNOUNCE.load(Ordering::Relaxed) {
        println!("update: applying {version}");
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    veylo_base::unix::leave(0);
    #[cfg(windows)]
    crate::system::windows::leave(0)
}

/// Release files live on GitHub and its asset CDNs only: every redirect hop must stay on those
/// hosts over https, so a hijacked redirect can't point the download (or the checksum fetch) elsewhere.
const REDIRECTS: Redirects = Redirects::Follow {
    most: 4,
    may: |_, to| is_allowed_release_url(to.as_str()),
};

fn client() -> Client {
    let builder = Client::builder()
        .user_agent(concat!("veylo/", env!("CARGO_PKG_VERSION")))
        .redirects(REDIRECTS)
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30));
    // The loopback feed is plain http; GitHub is https only.
    #[cfg(not(test))]
    let builder = builder.https_only(feed().is_none());
    builder.build()
}

/// Whether this copy looks for updates at all: [`installed`], and built for release
/// (tools/release.sh sets `VEYLO_RELEASE_BUILD`): a development build, or a debug-signed APK
/// that can't take the release-signed update, never offers one.
pub fn enabled() -> bool {
    let is_release = option_env!("VEYLO_RELEASE_BUILD").is_some();
    installed() && (is_release || EMULATOR && feed().is_some())
}

/// `--update-now` (CI's end-to-end update check): the desktop install says what it applies.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
static ANNOUNCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `veylo --update-now`: check, download, verify and apply exactly like the Update button, with
/// no window. Prints one line, `update: none`, `update: applying <version>` (then the helper swaps
/// the files and starts the new copy) or `update: failed <reason>`, and returns the exit status.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub fn update_now() -> i32 {
    let failed = |why: &str| {
        println!("update: failed {why}");
        1
    };
    if !enabled() {
        return failed(if installed() {
            "this build does not update itself (built without VEYLO_RELEASE_BUILD)"
        } else {
            "this copy is not installed from a release package"
        });
    }
    let Some(asset) = ASSET else {
        return failed("no release file for this platform");
    };
    let Ok(runtime) = crate::backend::runtime() else {
        return failed("no runtime");
    };
    let found = runtime.block_on(async move {
        crate::backend::on_runtime(fetch_latest(asset))
            .await
            .unwrap_or(Err(()))
    });
    let release = match found {
        Ok(Some(release)) => release,
        Ok(None) => {
            println!("update: none");
            return 0;
        }
        Err(()) => return failed("the release feed could not be read"),
    };
    ANNOUNCE.store(true, Ordering::Relaxed);
    let done = runtime.block_on(async { apply(fetch(release).await?).await });
    match done {
        // Android only; the desktop quits instead of returning.
        Ok(_) => 0,
        Err(e) => failed(&crate::backend::redact_diagnostic(&e.to_string())),
    }
}

/// How long until the next release check: 6 hours after an answer, sooner after `failures` in a row
/// (offline, GitHub down or refusing), so starting before the network is up hides no update.
fn wait_after(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs(match failures {
        0 => 6 * 3600,
        1 => 60,
        2 => 5 * 60,
        _ => 15 * 60,
    })
}

/// Looks for a newer release now and again for as long as the app runs (a television's stays open
/// for days), and hands each one found to `tell`. Runs on the backend's runtime.
pub async fn watch(tell: impl Fn(Release)) {
    let Some(asset) = ASSET else { return };
    // Once, before anything can be downloading: it sweeps partial files.
    #[cfg(target_os = "android")]
    prune_old_android_apks();
    let mut failures = 0;
    loop {
        match fetch_latest(asset).await {
            Ok(found) => {
                failures = 0;
                if let Some(release) = found {
                    tell(release);
                }
            }
            Err(()) => failures += 1,
        }
        // By the wall clock, in short steps: the timer stands still while the device sleeps.
        let wait = wait_after(failures);
        let asked = std::time::SystemTime::now();
        while asked.elapsed().is_ok_and(|passed| passed < wait) {
            task::sleep(wait.min(wait_after(u32::MAX))).await;
        }
    }
}

/// A release `found` while the app runs, for the update pill: a version not offered yet comes
/// forward, also after Later; the one already offered changes nothing on screen. An update being
/// installed is left alone. Whether this version is a new one.
pub fn offer_found(offered: &mut Option<Release>, step: &mut Step, found: Release) -> bool {
    if matches!(step, Step::Working | Step::Ready) {
        return false;
    }
    let new = offered.as_ref().is_none_or(|r| r.version != found.version);
    if new && *step != Step::Permission {
        *step = Step::Offer;
    }
    *offered = Some(found);
    new
}

/// One release check: `Ok(Some)` a newer release with a verified checksum, `Ok(None)` up to date or
/// not installable here (definitive), `Err` a transient failure worth retrying.
async fn fetch_latest(asset: &str) -> std::result::Result<Option<Release>, ()> {
    let http = client();
    let body = http
        .get(format!("{}/repos/{REPO}/releases/latest", api_base()))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?
        .bytes()
        .await
        .map_err(|_| ())?;
    let Ok(v) = veylo_base::json::from_slice::<veylo_base::json::Value>(&body) else {
        return Err(());
    };
    let Some(offer) = offer(&v, asset, RUNNING_VERSION) else {
        return Ok(None);
    };
    let text = async |url: &str| {
        let answer = http.get(url).send().await.map_err(|_| ())?;
        let answer = answer.error_for_status().map_err(|_| ())?;
        answer.text().await.map_err(|_| ())
    };
    let (list, signature) = (
        text(&offer.sums_url).await?,
        text(&offer.signature_url).await?,
    );
    // Fail closed: never offer an update that Veylo's key did not sign.
    let signed = signed_checksum(&list, &signature, &release_key(), &offer.version, asset);
    let sha256 = match signed {
        Ok(sha256) if offer.digest.as_ref().is_none_or(|d| *d == sha256) => sha256,
        Ok(_) => return Ok(None),
        Err(why) => {
            crate::backend::dev_log(&format!("update: {} is not offered: {why}", offer.version));
            return Ok(None);
        }
    };
    Ok(Some(Release {
        version: offer.version,
        url: offer.url,
        sha256,
    }))
}

/// Bytes of the update file received so far and its announced size (0 when unknown).
static RECEIVED: AtomicU64 = AtomicU64::new(0);
static EXPECTED: AtomicU64 = AtomicU64::new(0);

/// How far the running download is: `(received, total)` in bytes, `total` when the server said.
pub fn progress() -> (u64, Option<u64>) {
    let total = EXPECTED.load(Ordering::Relaxed);
    (
        RECEIVED.load(Ordering::Relaxed),
        (total > 0).then_some(total),
    )
}

/// Stream the release file to `to` (an APK is ~90 MB: never held in memory) and verify SHA-256.
async fn download(url: String, to: PathBuf, expected_sha256: String) -> Result<()> {
    crate::backend::on_runtime(verify_download_to(url, to, expected_sha256)).await?
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn file_matches_sha256(path: &std::path::Path, expected_sha256: &str) -> bool {
    use std::io::Read;
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = crate::secrets::Sum::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    crate::hex(&hasher.finalize()) == expected
}

/// A file on its way: what is here of it, and the digest of that much.
struct Partial {
    file: std::fs::File,
    digest: crate::secrets::Sum,
    written: u64,
}
/// Why a download stopped before its end.
enum Stopped {
    /// The line broke, or the server did not answer: worth going on.
    Line,
    For(veylo_base::error::Error),
}
impl Partial {
    /// Asks for what is missing and takes it in, to the end if the line lasts.
    async fn go_on(&mut self, url: &str) -> std::result::Result<(), Stopped> {
        use std::io::{Seek, Write};
        let refused = || Stopped::For(error!(tr!("Couldn't download the update")));
        let unsaved = |e: std::io::Error| {
            Stopped::For(veylo_base::error::Error::new(e).context(tr!("Couldn't save the update")))
        };
        let too_large = || Stopped::For(error!(tr!("The update file is unexpectedly large.")));
        let mut ask = client().get(url);
        if self.written > 0 {
            ask = ask.header("range", format!("bytes={}-", self.written));
        }
        // (A redirect off GitHub's hosts leads to no update file.)
        let mut answer = ask.send().await.map_err(|e| match e.is_redirect() {
            true => refused(),
            false => Stopped::Line,
        })?;
        let status = answer.status().as_u16();
        match status {
            200 => {
                // All of it from the start (again).
                self.file.set_len(0).map_err(unsaved)?;
                self.file.rewind().map_err(unsaved)?;
                (self.digest, self.written) = (crate::secrets::Sum::new(), 0);
            }
            206 => {
                let range = answer.headers().get("content-range");
                let from = format!("bytes {}-", self.written);
                let goes_on = range.is_some_and(|r| r.as_bytes().starts_with(from.as_bytes()));
                goes_on.then_some(()).ok_or_else(refused)?;
            }
            408 | 429 | 500..=599 => return Err(Stopped::Line),
            _ => return Err(refused()),
        }
        if let Some(rest) = answer.content_length() {
            let total = self.written.saturating_add(rest);
            (total <= MAX_UPDATE_BYTES)
                .then_some(())
                .ok_or_else(too_large)?;
            EXPECTED.store(total, Ordering::Relaxed);
        }
        while let Some(chunk) = answer.chunk().await.map_err(|_| Stopped::Line)? {
            self.written = self.written.saturating_add(chunk.len() as u64);
            if self.written > MAX_UPDATE_BYTES {
                return Err(too_large());
            }
            RECEIVED.store(self.written, Ordering::Relaxed);
            self.digest.update(&chunk);
            self.file.write_all(&chunk).map_err(unsaved)?;
        }
        Ok(())
    }
}

/// How long a download that broke off waits before it goes on, each time in a row; with nothing here
/// yet only the first of them count.
const GO_ON_AFTER: [u64; 6] = [1, 2, 5, 10, 20, 30];
const WITHOUT_ANY: usize = 2;

async fn verify_download_to(url: String, to: PathBuf, expected_sha256: String) -> Result<()> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    veylo_base::ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        tr!("Update refused: missing verified SHA-256 checksum.")
    );
    RECEIVED.store(0, Ordering::Relaxed);
    EXPECTED.store(0, Ordering::Relaxed);
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).context(tr!("Couldn't save the update"))?;
    }
    let part = to.with_extension(format!(
        "{}.part",
        to.extension().and_then(|e| e.to_str()).unwrap_or("bin")
    ));
    let _ = std::fs::remove_file(&part);
    let mut partial = Partial {
        file: std::fs::File::create(&part).context(tr!("Couldn't save the update"))?,
        digest: crate::secrets::Sum::new(),
        written: 0,
    };
    // Whatever goes wrong, nothing half-made stays.
    let failed = |why: veylo_base::error::Error| {
        let _ = std::fs::remove_file(&part);
        Err(why)
    };
    let (mut in_a_row, mut had) = (0, 0);
    loop {
        match partial.go_on(&url).await {
            Ok(()) => break,
            Err(Stopped::For(why)) => return failed(why),
            Err(Stopped::Line) => {}
        }
        in_a_row = if partial.written > had {
            0
        } else {
            in_a_row + 1
        };
        had = partial.written;
        let most = if had == 0 {
            WITHOUT_ANY
        } else {
            GO_ON_AFTER.len()
        };
        let Some(wait) = GO_ON_AFTER[..most].get(in_a_row) else {
            return failed(error!(match had {
                0 => tr!("Couldn't download the update"),
                _ => tr!("The download was interrupted"),
            }));
        };
        task::sleep(Duration::from_secs(*wait)).await;
    }
    if let Err(e) = partial.file.sync_all() {
        return failed(veylo_base::error::Error::new(e).context(tr!("Couldn't save the update")));
    }
    drop(partial.file);
    if crate::hex(&partial.digest.finalize()) != expected {
        return failed(error!(tr!(
            "The downloaded update failed verification. Try again."
        )));
    }
    if let Err(e) = std::fs::rename(&part, &to) {
        return failed(veylo_base::error::Error::new(e).context(tr!("Couldn't save the update")));
    }
    Ok(())
}

/// Create a private, unpredictable staging directory under Veylo's own data folder (never shared /tmp).
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn update_work_dir(version: &str) -> Result<PathBuf> {
    let mut rnd = [0u8; 8];
    crate::secrets::fill(&mut rnd)
        .map_err(|_| error!(tr!("Couldn't generate an update folder name")))?;
    let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let updates = crate::backend::backend_data_dir().join("updates");
    // Staging folders kept by a failed swap (or never cleaned) go after a week.
    if let Ok(entries) = std::fs::read_dir(&updates) {
        let week = std::time::Duration::from_secs(7 * 24 * 3600);
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > week);
            if old
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("veylo-"))
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let dir = updates.join(format!("veylo-{}-{suffix}", safe_version(version)));
    std::fs::create_dir_all(&dir).context(tr!("Couldn't prepare the update folder"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Remove cached Android APKs from completed upgrades (version <= running build) so ~90 MB isn't stranded.
#[cfg(target_os = "android")]
fn prune_old_android_apks() {
    let Ok(dir) = crate::android::files_dir().map(|d| d.join("updates")) else {
        return;
    };
    let Some(asset) = ASSET else { return };
    let apk = dir.join(asset);
    let ver_file = apk.with_extension("version");
    // A download that was interrupted (or killed mid-way) leaves its `.apk.part`: never reused.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(".part"))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    if let Ok(ver) = std::fs::read_to_string(&ver_file) {
        if !newer(ver.trim(), RUNNING_VERSION) {
            let _ = std::fs::remove_file(&apk);
            let _ = std::fs::remove_file(&ver_file);
        }
    }
}

/// What Install led to, when it returns at all (the desktop platforms quit to swap their files).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub enum Outcome {
    /// Android's installer has the APK and its confirmation is on screen.
    Installing,
    /// Android asks the viewer to allow Veylo to install apps first.
    NeedsPermission,
}

/// Android: the verified APK for `release` in the app's private updates folder, downloaded or (when
/// the viewer went to allow installs and came back) reused while its SHA-256 still matches.
#[cfg(target_os = "android")]
pub async fn download_apk(release: &Release) -> Result<PathBuf> {
    let apk = crate::android::files_dir()?
        .join("updates")
        .join(ASSET.context(tr!("No update for this platform"))?);
    let apk_check = apk.clone();
    let expected = release.sha256.clone();
    let fresh = std::fs::read_to_string(apk.with_extension("version"))
        .ok()
        .as_deref()
        == Some(release.version.as_str())
        && crate::backend::on_runtime(async move {
            task::spawn_blocking(move || file_matches_sha256(&apk_check, &expected))
                .await
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
    if !fresh {
        download(release.url.clone(), apk.clone(), release.sha256.clone()).await?;
        let _ = crate::backend::write_private_file(
            &apk.with_extension("version"),
            release.version.as_bytes(),
        );
    }
    Ok(apk)
}

/// An update whose file is here and right: [`apply`] installs it, now or when it suits.
#[derive(Clone, Debug)]
pub struct Ready {
    version: String,
    file: PathBuf,
    /// The script that puts it in the place of the folder `dest`.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    script: PathBuf,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    dest: PathBuf,
}

/// Android: download and verify the APK.
#[cfg(target_os = "android")]
pub async fn fetch(release: Release) -> Result<Ready> {
    Ok(Ready {
        file: download_apk(&release).await?,
        version: release.version,
        script: PathBuf::new(),
        dest: PathBuf::new(),
    })
}
/// Android: hand it to the system installer (a PackageInstaller session; see
/// `crate::android::install_update`), which answers `"permission"` when the viewer must first allow
/// Veylo to install apps, or `"installing"`.
#[cfg(target_os = "android")]
pub async fn apply(ready: Ready) -> Result<Outcome> {
    let status = crate::backend::on_runtime(async move {
        task::spawn_blocking(move || crate::android::install_update(&ready.file))
            .await
            .map_err(|_| error!(tr!("The installer could not start")))?
    })
    .await??;
    Ok(android_outcome(&status))
}

/// What the Android installer's answer means for the update pill.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn android_outcome(status: &str) -> Outcome {
    if status.trim() == "permission" {
        Outcome::NeedsPermission
    } else {
        Outcome::Installing
    }
}

/// What `veylo-windows-x64.zip` holds at its root: the apply script below and install.ps1 rely on
/// these names (`veylo-dx.exe` is the installed identity; shortcuts and link handlers name it).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub const WINDOWS_PACKAGE: &[&str] = &["veylo-dx.exe", ".veylo-bundle", "licenses"];

/// Entries an earlier Veylo for Windows left in its folder (the model of Picks until 0.26, the
/// Dioxus client's libmpv, the Flutter client's engine, plugins, ANGLE and runtime DLLs). A folder
/// holding nothing but these and [`WINDOWS_PACKAGE`] is Veylo's own, so the update replaces it
/// whole and they go.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub const WINDOWS_LEGACY: &[&str] = &[
    "picks-ai",
    "libmpv-2.dll",
    "flutter_windows.dll",
    "veylo_bridge.dll",
    "data",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "media_kit_libs_windows_video_plugin.dll",
    "media_kit_video_plugin.dll",
    "d3dcompiler_47.dll",
    "libegl.dll",
    "libglesv2.dll",
    "vk_swiftshader.dll",
    "vk_swiftshader_icd.json",
    "vulkan-1.dll",
    "zlib.dll",
];

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const APPLY_WINDOWS: &str = include_str!("updater/apply-windows.ps1");
#[cfg(target_os = "macos")]
const APPLY_MAC: &str = include_str!("updater/apply-macos.sh");
#[cfg(target_os = "linux")]
const APPLY_LINUX: &str = include_str!("updater/apply-linux.sh");
#[cfg(target_os = "linux")]
const APPLY_WEBOS: &str = include_str!("updater/apply-webos.sh");

/// The Windows apply script with its allow-list filled in.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn windows_apply_script() -> String {
    let allowed: Vec<String> = WINDOWS_PACKAGE
        .iter()
        .chain(WINDOWS_LEGACY)
        .map(|n| format!("'{}'", n.to_ascii_lowercase()))
        .collect();
    APPLY_WINDOWS.replace("@ALLOWED@", &allowed.join(", "))
}

/// The folder holding `exe` when it is an installed release bundle (install.sh / install.ps1 unpack
/// a `.veylo-bundle` marker beside it); None for a build run from its build folder.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
fn bundle_dir_for(exe: &std::path::Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    dir.join(".veylo-bundle")
        .is_file()
        .then(|| dir.to_path_buf())
}

/// The Veylo.app this copy runs from (Veylo.app/Contents/MacOS/<executable>).
#[cfg(target_os = "macos")]
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.ancestors().nth(3)?;
    app.extension()
        .is_some_and(|e| e == "app")
        .then(|| app.to_path_buf())
}

/// The bundled Linux install folder (`~/.local/lib/veylo`), only when installed from a release bundle.
#[cfg(target_os = "linux")]
pub fn linux_install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    bundle_dir_for(&exe)
}

/// Where this copy is installed: the folder (on a Mac the Veylo.app) that an update replaces.
#[cfg(not(target_os = "android"))]
fn install_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return app_bundle();
    #[cfg(not(target_os = "macos"))]
    {
        let program = std::env::current_exe().ok()?;
        match cfg!(feature = "webos") {
            true => program.parent().map(Path::to_owned),
            false => bundle_dir_for(&program),
        }
    }
}

/// Whether files can be made in a folder.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn can_write(dir: &Path) -> bool {
    let probe = dir.join(format!(".veylo-update-probe-{}", std::process::id()));
    let made = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    made
}

/// Download the release and check it, and see first that it can take this copy's place: afterwards
/// Veylo quits, and nobody would hear why not.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub async fn fetch(release: Release) -> Result<Ready> {
    let dest = install_dir().context(tr!(
        "Install Veylo with the install command first so it can update itself"
    ))?;
    // (On Windows the entries of a folder can change where the folder itself cannot. On an LG its own installer sees
    // to it.)
    let around = dest.parent().is_some_and(can_write);
    veylo_base::ensure!(
        around || cfg!(target_os = "windows") && can_write(&dest) || cfg!(feature = "webos"),
        tr!("Veylo doesn't have permission to update its install folder")
    );
    let work = update_work_dir(&release.version)?;
    let file = work.join(ASSET.context(tr!("No update for this platform"))?);
    #[cfg(target_os = "windows")]
    let (name, text) = ("apply.ps1", windows_apply_script());
    #[cfg(target_os = "macos")]
    let (name, text) = ("apply.sh", APPLY_MAC);
    #[cfg(target_os = "linux")]
    let (name, text) = match cfg!(feature = "webos") {
        true => ("apply.sh", APPLY_WEBOS),
        false => ("apply.sh", APPLY_LINUX),
    };
    let script = work.join(name);
    let done = download(release.url.clone(), file.clone(), release.sha256.clone()).await;
    let done =
        done.and_then(|()| std::fs::write(&script, text).context(tr!("Couldn't save the update")));
    if let Err(e) = done {
        let _ = std::fs::remove_dir_all(&work);
        return Err(e);
    }
    Ok(Ready {
        version: release.version,
        file,
        script,
        dest,
    })
}

/// Starts the script that waits for this process to end and puts the update in place; `restart`:
/// and starts the new copy.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn hand_over(ready: &Ready, restart: bool) -> std::io::Result<()> {
    let me = std::process::id().to_string();
    #[cfg(target_os = "windows")]
    let mut helper = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .map(|r| r.join("System32\\WindowsPowerShell\\v1.0\\powershell.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("powershell.exe"));
        let mut helper = std::process::Command::new(ps);
        let quiet = [
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
        ];
        helper.args(quiet).arg("-File").arg(&ready.script);
        helper.args(["-ProcessId", &me, "-Version", &ready.version]);
        helper.args(["-Restart", if restart { "1" } else { "0" }]);
        helper
            .arg("-Zip")
            .arg(&ready.file)
            .arg("-Dest")
            .arg(&ready.dest);
        // Not Veylo's folder (the shortcuts' working directory), which moves, nor the update's own,
        // which goes at the end.
        helper
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW);
        helper
    };
    #[cfg(not(target_os = "windows"))]
    let mut helper = {
        let mut helper = std::process::Command::new("/bin/sh");
        helper
            .arg(&ready.script)
            .arg(me)
            .arg(&ready.file)
            .arg(&ready.dest);
        helper
            .arg(&ready.version)
            .arg(if restart { "1" } else { "0" });
        helper
    };
    let nothing = std::process::Stdio::null;
    helper.stdin(nothing()).stdout(nothing()).stderr(nothing());
    helper.spawn().map(|_| ())
}

/// Install what [`fetch`] brought: the script takes over and this copy quits, so that its files can
/// be replaced. It only quits once the script says that it runs (some computers allow none), else
/// Veylo would close for nothing.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub async fn apply(ready: Ready) -> Result<Outcome> {
    // Playback progress still queued is written first.
    crate::backend::flush_progress().await;
    crate::backend::flush_writes();
    hand_over(&ready, true).context(tr!("Couldn't start the updater"))?;
    let runs = ready.script.with_file_name("runs");
    let asked = std::time::Instant::now();
    while !runs.exists() {
        veylo_base::ensure!(
            asked.elapsed() < Duration::from_secs(20),
            tr!("Couldn't start the updater")
        );
        task::sleep(Duration::from_millis(50)).await;
    }
    quit_for_update(&ready.version);
}
/// Veylo is closing anyway: the update that waited for this takes its place, and is there next time.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub fn apply_on_exit(ready: &Ready) {
    let _ = hand_over(ready, false);
}

/// The file that the script which started this copy waits for (`--updated`): only one of its own.
#[cfg(not(target_os = "android"))]
pub fn started_by_update(told: &Path) {
    let ours = crate::backend::data_dir().join("updates");
    if told.starts_with(ours) {
        let _ = TOLD.set(told.to_owned());
    }
}
#[cfg(not(target_os = "android"))]
static TOLD: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Veylo is up: the script that put this copy in place hears so, and what the copy replaced goes.
/// (The script sees to that itself, but not when Veylo was closed for the update.)
#[cfg(not(target_os = "android"))]
pub fn shown() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(told) = TOLD.get() {
            let _ = std::fs::write(told, "");
        }
        let Some(dest) = install_dir().filter(|_| enabled()) else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("old-copy".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(90));
                clear_old_copy(&dest);
            });
    });
}
/// What an update leaves beside the folder of the copy it replaced, or in it.
#[cfg(not(target_os = "android"))]
fn clear_old_copy(dest: &Path) {
    let mut old = dest.as_os_str().to_owned();
    old.push(".old");
    let old = PathBuf::from(old);
    if old.join(".veylo-bundle").is_file() || old.join("Contents/MacOS").is_dir() {
        let _ = std::fs::remove_dir_all(&old);
    }
    for entry in std::fs::read_dir(dest).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // (Where only Veylo's own entries of a folder were exchanged, the model that versions
        // until 0.26 had there is still in it.)
        let model = name == "picks-ai" && entry.path().join("model.onnx").is_file();
        if model || name.starts_with(".veylo-prev.") || name.starts_with(".veylo-new.") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The version that was put in place and did not start, so that this copy is back; told once.
pub fn came_back() -> Option<String> {
    let note = crate::backend::try_data_dir()?.join("updates/not-here");
    let version = std::fs::read_to_string(&note).ok()?;
    let _ = std::fs::remove_file(note);
    Some(version.trim().to_owned()).filter(|v| !v.is_empty())
}
/// What is said of it.
pub fn did_not_start(version: &str) -> Step {
    Step::Failed(tr!(
        "Veylo {version} did not start on this device: the one before it is back"
    ))
}

/// Whether this copy can update itself, so whether the app checks for updates at all: a platform
/// with release files, installed the way releases install (a `.veylo-bundle` beside the
/// executable, or a Veylo.app outside build folders), never a build run from its build folder.
/// Android always can (the APK installs over itself).
#[allow(unreachable_code)]
pub fn installed() -> bool {
    if ASSET.is_none() {
        return false;
    }
    if cfg!(any(target_os = "android", feature = "webos")) {
        return true;
    }
    #[cfg(target_os = "linux")]
    return linux_install_dir().is_some();
    #[cfg(target_os = "windows")]
    return std::env::current_exe()
        .ok()
        .and_then(|exe| bundle_dir_for(&exe))
        .is_some();
    #[cfg(target_os = "macos")]
    return app_bundle()
        .is_some_and(|app| macos_installed_bundle(&app) && app.parent().is_some_and(can_write));
    false
}

/// A released Veylo.app wherever it was put (install.sh uses /Applications or ~/Applications, but
/// people drag it anywhere); a build folder's .app (Xcode's Build/Products or DerivedData) isn't updated.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn macos_installed_bundle(app: &std::path::Path) -> bool {
    let in_build_output = app.ancestors().any(|a| {
        a.file_name().is_some_and(|n| n == "DerivedData")
            || (a.file_name().is_some_and(|n| n == "Products")
                && a.parent()
                    .and_then(|p| p.file_name())
                    .is_some_and(|n| n == "Build"))
    });
    app.file_name().is_some_and(|n| n == "Veylo.app") && !in_build_output
}

/// Whether updates go in by themselves on this device, and nobody is asked: on televisions, which nobody wants to look
/// after. (On one with an Android before 12, or where Veylo may not install anything yet, somebody is asked once.)
pub fn by_itself() -> bool {
    #[cfg(target_os = "android")]
    return crate::is_tv() && crate::android::updates_quietly();
    #[cfg(not(target_os = "android"))]
    cfg!(feature = "webos")
}
/// The update that [`fetch`] brought goes in once Veylo is left.
pub async fn leave_it(ready: &Ready) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        let file = ready.file.clone();
        let prepared = task::spawn_blocking(move || crate::android::prepare_update(&file)).await;
        prepared.map_err(|_| error!(tr!("The installer could not start")))??;
    }
    eprintln!("veylo: {} goes in once Veylo is left", ready.version);
    WAITS.store(true, Ordering::Relaxed);
    Ok(())
}
static WAITS: AtomicBool = AtomicBool::new(false);
static HAS_FILM: AtomicBool = AtomicBool::new(false);
/// Whether a film is open: whoever is away from one for a moment finds it as it was.
pub fn has_film(is: bool) {
    if HAS_FILM.swap(is, Ordering::Relaxed) != is {
        #[cfg(target_os = "android")]
        crate::android::update_minds_film(is);
    }
}
/// Whether Veylo is to end, after nobody has seen it for so long: an update waits for that. (`VeyloUpdate.java` sees to
/// it on Android.)
#[cfg_attr(not(feature = "webos"), allow(dead_code))]
pub fn ends_after(away: Duration) -> bool {
    let most = match HAS_FILM.load(Ordering::Relaxed) {
        true => Duration::from_secs(20 * 60),
        false => Duration::from_secs(60),
    };
    WAITS.load(Ordering::Relaxed) && away > most
}

/// Where the update pill is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// "Veylo x.y is available" with Update and Later.
    Offer,
    /// Downloading, verifying and handing over (the desktop app quits at the end of it).
    Working,
    /// All of it is here, and waits: a film was on when it came.
    Ready,
    /// All of it is here, and goes in by itself once Veylo is left ([`by_itself`]).
    WhenLeft,
    /// Android wants the viewer to allow Veylo to install apps; Update again afterwards.
    Permission,
    /// Something failed: the reason and Try again.
    Failed(String),
    /// Put away for this session (Later, or Android's installer took over).
    Later,
}

impl Step {
    /// A testing hook for the pill's looks: `offer`, `working`, `ready`, `permission` or `failed`.
    pub fn preview(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "offer" => Step::Offer,
            "working" => Step::Working,
            "permission" => Step::Permission,
            "ready" => Step::Ready,
            "waits" => Step::WhenLeft,
            "failed" => Step::Failed("Couldn't download the update".into()),
            _ => return None,
        })
    }
    /// The step after Install answered.
    pub fn after(result: std::result::Result<Outcome, String>) -> Self {
        match result {
            Ok(Outcome::NeedsPermission) => Step::Permission,
            // Android's installer takes over the screen; the pill steps aside.
            Ok(Outcome::Installing) => Step::Later,
            Err(e) => Step::Failed(e),
        }
    }
}

/// What the pill says and its button, in `step` for `version`; `progress` is [`progress`].
pub fn pill_copy(
    step: &Step,
    version: &str,
    progress: (u64, Option<u64>),
) -> (String, &'static str) {
    match step {
        Step::Failed(error) => (error.clone(), tr!("Try again")),
        Step::Permission => (
            tr!("Allow Veylo to install updates, then press Update again").into(),
            tr!("Update"),
        ),
        Step::Working => {
            let (got, total) = progress;
            let line = match total {
                Some(total) if got >= total => tr!("Installing Veylo {version}\u{2026}"),
                Some(total) => tr!(
                    "Downloading Veylo {version}\u{2026} {}%",
                    (got.saturating_mul(100) / total.max(1)).min(99)
                ),
                None if got > 0 => tr!(
                    "Downloading Veylo {version}\u{2026} {} MB",
                    got / (1024 * 1024)
                ),
                None => tr!("Downloading Veylo {version}\u{2026}"),
            };
            (line, tr!("Updating\u{2026}"))
        }
        Step::Ready if cfg!(target_os = "android") => {
            (tr!("Veylo {version} is ready"), tr!("Install"))
        }
        Step::Ready => (tr!("Veylo {version} is ready"), tr!("Restart")),
        Step::WhenLeft => (
            tr!("Veylo {version} will install itself when you close Veylo"),
            tr!("Install now"),
        ),
        Step::Offer | Step::Later => (tr!("Veylo {version} is available"), tr!("Update")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn a_release_found_while_running_is_offered_once() {
        let (mut offered, mut step) = (None, Step::Offer);
        offer_found(&mut offered, &mut step, Release::preview("9.0.0"));
        assert_eq!(offered.as_ref().unwrap().version, "9.0.0");
        assert_eq!(step, Step::Offer);
        // Put away: finding the same release again does not bring the pill back.
        step = Step::Later;
        offer_found(&mut offered, &mut step, Release::preview("9.0.0"));
        assert_eq!(step, Step::Later);
        // A newer one does.
        offer_found(&mut offered, &mut step, Release::preview("9.1.0"));
        assert_eq!(offered.as_ref().unwrap().version, "9.1.0");
        assert_eq!(step, Step::Offer);
        // The update under way keeps its name and its progress.
        step = Step::Working;
        offer_found(&mut offered, &mut step, Release::preview("9.2.0"));
        assert_eq!(offered.as_ref().unwrap().version, "9.1.0");
        assert_eq!(step, Step::Working);
    }

    #[test]
    fn a_failed_release_check_is_repeated_soon() {
        let minutes = |n| wait_after(n).as_secs() / 60;
        assert_eq!(
            [minutes(0), minutes(1), minutes(2), minutes(3), minutes(99)],
            [360, 1, 5, 15, 15]
        );
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("v0.10.0", "0.9.3"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(newer("0.15.0", "0.14.13"));
        assert!(!newer("0.14.13", "0.14.13"));
        assert!(!newer("0.14.12", "0.14.13"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("latest", "0.1.0"));
        assert!(newer("2.40.0-beta.1", "2.38.1"));
        assert!(!newer("1.9", "1.10"));
        assert!(!newer("0.8.0-rc1", "0.8.0"));
    }

    #[test]
    fn release_urls_stay_on_github_over_https() {
        let ok = is_allowed_release_url;
        assert!(ok(
            "https://github.com/Aleinto97/veylo-releases/releases/download/v1/a.zip"
        ));
        assert!(ok("https://objects.githubusercontent.com/x"));
        assert!(ok("https://release-assets.githubusercontent.com/x"));
        assert!(!ok("https://raw.githubusercontent.com/x"));
        assert!(!ok("https://gist.githubusercontent.com/x"));
        assert!(!ok("https://api.github.com/x"));
        assert!(!ok("http://github.com/x"));
        assert!(!ok("https://evil.example/x"));
        assert!(!ok("https://evilgithubusercontent.com/x"));
        assert!(!ok("https://github.com.evil.example/x"));
        assert!(!ok("https://user:pw@github.com/x"));
        assert!(!ok("https://github.com:8443/x"));
        assert!(!ok("https://127.0.0.1/x"));
    }

    #[test]
    fn the_test_feed_is_loopback_only() {
        assert_eq!(
            loopback_base("http://127.0.0.1:8123/").as_deref(),
            Some("http://127.0.0.1:8123")
        );
        assert_eq!(
            loopback_base("http://localhost:9000").as_deref(),
            Some("http://localhost:9000")
        );
        assert_eq!(
            loopback_base("http://[::1]:9000/feed").as_deref(),
            Some("http://[::1]:9000/feed")
        );
        assert_eq!(loopback_base("http://192.168.1.2:8000"), None);
        assert_eq!(loopback_base("http://example.com"), None);
        assert_eq!(loopback_base("http://user:pw@127.0.0.1:8000"), None);
        assert_eq!(loopback_base("file:///tmp/x"), None);
        assert_eq!(loopback_base("ftp://127.0.0.1/x"), None);
        let feed = Some("http://127.0.0.1:8123");
        assert!(allowed_with(
            "http://127.0.0.1:8123/download/v9/veylo-linux-x64.tar.gz",
            feed
        ));
        assert!(!allowed_with("http://127.0.0.1:8123@evil.example/x", feed));
        assert!(!allowed_with("http://127.0.0.1:81234/x", feed));
        assert!(!allowed_with("http://127.0.0.1:9999/x", feed));
        assert!(!allowed_with("http://127.0.0.1:8123/x", None));
        // GitHub stays allowed beside the feed, and nothing else does.
        assert!(allowed_with(
            "https://github.com/Aleinto97/veylo-releases/releases/download/v1/a.zip",
            feed
        ));
        assert!(!allowed_with("https://evil.example/x", feed));
        // Without the variable (as in every user's copy), the API is GitHub's.
        if std::env::var_os("VEYLO_UPDATE_FEED").is_none() {
            assert_eq!(api_base(), "https://api.github.com");
        }
    }

    #[test]
    fn sanitizes_versions_and_parses_checksums() {
        assert_eq!(safe_version("0.10.1"), "0.10.1");
        assert_eq!(safe_version("../../etc/passwd"), "update");
        assert_eq!(safe_version("0.10.1/..\\bad"), "0.10.1..bad");
        let hex = "a".repeat(64);
        assert_eq!(
            parse_github_digest(Some(&format!("sha256:{hex}"))),
            Some(hex.clone())
        );
        assert_eq!(parse_github_digest(Some("sha256:short")), None);
        let sums = format!("{hex}  veylo-windows-x64.zip\n");
        assert_eq!(
            parse_sha256sums(&sums, "veylo-windows-x64.zip"),
            Some(hex.clone())
        );
        assert_eq!(
            parse_sha256sums(
                &format!("{hex} *veylo-linux-x64.tar.gz"),
                "veylo-linux-x64.tar.gz"
            ),
            Some(hex)
        );
        assert_eq!(parse_sha256sums(&sums, "other.zip"), None);
    }

    #[test]
    fn download_verifies_sha256_and_deletes_corrupt_files() {
        let _one = ONE.lock();
        let payload = b"veylo release payload bytes for integrity check";
        let good_hash = crate::hex(&crate::secrets::sha256(payload));
        let bad_hash = "0".repeat(64);
        let dir = veylo_base::temp::folder().unwrap();
        let rt = task::Runtime::alone();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().unwrap();
                    let mut req = [0u8; 1024];
                    let _ = sock.read(&mut req);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    let _ = sock.write_all(payload);
                }
            });
            let url = format!("http://127.0.0.1:{port}/release.zip");
            let ok_path = dir.path().join("good.zip");
            verify_download_to(url.clone(), ok_path.clone(), good_hash.clone())
                .await
                .expect("matching SHA-256 must pass");
            assert_eq!(std::fs::read(&ok_path).unwrap(), payload);
            assert!(file_matches_sha256(&ok_path, &good_hash));
            assert!(!file_matches_sha256(&ok_path, &bad_hash));
            // The pill's progress saw the whole file.
            assert_eq!(
                progress(),
                (payload.len() as u64, Some(payload.len() as u64))
            );

            let bad_path = dir.path().join("bad.zip");
            let err = verify_download_to(url.clone(), bad_path.clone(), bad_hash)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("verification"), "{err}");
            assert!(!bad_path.exists(), "corrupted download must be deleted");
            assert!(!dir.path().join("bad.zip.part").exists());

            // Fail closed: empty/missing checksum must be rejected before writing anything.
            let missing_path = dir.path().join("missing.zip");
            let err2 = verify_download_to(url, missing_path.clone(), String::new())
                .await
                .unwrap_err();
            assert!(err2.to_string().contains("checksum"), "{err2}");
            assert!(!missing_path.exists());
            server.join().unwrap();
        });
    }

    /// One download at a time, as in the app: there is one [`progress`].
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The line breaks twice: the rest is fetched, not all of it again.
    #[test]
    fn a_download_that_breaks_off_goes_on() {
        let _one = ONE.lock();
        let payload: Vec<u8> = (0..90_000u32).map(|i| (i % 251) as u8).collect();
        let hash = crate::hex(&crate::secrets::sha256(&payload));
        let dir = veylo_base::temp::folder().unwrap();
        let rt = task::Runtime::alone();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/release.zip", listener.local_addr().unwrap());
            let film = payload.clone();
            let server = std::thread::spawn(move || {
                let mut asked = Vec::new();
                for _ in 0..3 {
                    let (mut sock, _) = listener.accept().unwrap();
                    let mut req = [0u8; 1024];
                    let n = sock.read(&mut req).unwrap();
                    let req = String::from_utf8_lossy(&req[..n]).to_lowercase();
                    let from = req.split("bytes=").nth(1).and_then(|r| r.split('-').next());
                    let from: usize = from.map_or(0, |f| f.parse().unwrap());
                    asked.push(from);
                    let status = if from > 0 { "206 Partial Content" } else { "200 OK" };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{}\r\nConnection: close\r\n\r\n",
                        film.len() - from,
                        film.len() - 1,
                        film.len()
                    );
                    sock.write_all(head.as_bytes()).unwrap();
                    let to = (from + 40_000).min(film.len());
                    sock.write_all(&film[from..to]).unwrap();
                }
                asked
            });
            let to = dir.path().join("good.zip");
            verify_download_to(url, to.clone(), hash).await.unwrap();
            assert_eq!(std::fs::read(&to).unwrap(), payload);
            let asked = server.join().unwrap();
            assert_eq!(asked, [0, 40_000, 80_000]);
            let all = payload.len() as u64;
            assert_eq!(progress(), (all, Some(all)));
        });
    }

    #[test]
    fn bundle_dir_requires_marker() {
        let dir = veylo_base::temp::folder().unwrap();
        let exe = dir.path().join("veylo");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(bundle_dir_for(&exe), None);
        std::fs::write(dir.path().join(".veylo-bundle"), b"0.13.7\n").unwrap();
        assert_eq!(bundle_dir_for(&exe), Some(dir.path().to_path_buf()));
    }

    #[test]
    fn a_build_folder_copy_never_updates_itself() {
        // `cargo test` runs from target/, which has no .veylo-bundle: no check, no install.
        // (Android and an LG go by what they are.)
        if !cfg!(any(target_os = "android", feature = "webos")) {
            assert!(!installed());
            assert!(!enabled());
        }
    }

    #[test]
    fn picks_this_platforms_release_file() {
        let here = asset_for(std::env::consts::OS, std::env::consts::ARCH);
        let lg = cfg!(feature = "webos").then_some("veylo-webos.ipk");
        assert_eq!(ASSET, lg.or(here));
        assert_eq!(asset_for("android", "arm"), Some("veylo-android-armv7.apk"));
        assert_eq!(
            asset_for("android", "aarch64"),
            Some("veylo-android-arm64.apk")
        );
        assert_eq!(asset_for("android", "x86_64"), None);
        assert_eq!(
            asset_for("windows", "x86_64"),
            Some("veylo-windows-x64.zip")
        );
        assert_eq!(asset_for("macos", "aarch64"), Some("veylo-macos-arm64.zip"));
        assert_eq!(asset_for("linux", "x86_64"), Some("veylo-linux-x64.tar.gz"));
        assert_eq!(
            asset_for("linux", "aarch64"),
            Some("veylo-linux-arm64.tar.gz")
        );
        assert_eq!(asset_for("macos", "x86_64"), None);
        assert_eq!(asset_for("windows", "aarch64"), None);
        let mac = |p: &str| macos_installed_bundle(std::path::Path::new(p));
        assert!(mac("/Applications/Veylo.app"));
        assert!(mac("/Users/a/Applications/Veylo.app"));
        assert!(!mac("/src/build/macos/Build/Products/Release/Veylo.app"));
        assert!(!mac("/Applications/veylo_flutter.app"));
        assert!(mac("/Users/a/Desktop/Veylo.app"));
        assert!(mac("/Volumes/Apps/Media/Veylo.app"));
        assert!(!mac(
            "/Users/a/Library/Developer/Xcode/DerivedData/x/Veylo.app"
        ));
    }

    #[test]
    fn offers_a_newer_release_only_with_its_file_and_a_signed_list() {
        let at = |name: &str| {
            format!("https://github.com/Aleinto97/veylo-releases/releases/download/v0.27.0/{name}")
        };
        let asset = "veylo-linux-x64.tar.gz";
        let hex = "B".repeat(64);
        let entry =
            |name: &str| veylo_base::json!({ "name": name, "browser_download_url": at(name) });
        let mut file = entry(asset);
        file["digest"] = veylo_base::json!(format!("sha256:{hex}"));
        let release = |assets: Vec<veylo_base::json::Value>| veylo_base::json!({ "tag_name": "v0.27.0", "assets": assets });
        let whole = release(vec![
            entry("veylo-windows-x64.zip"),
            file.clone(),
            entry(SUMS),
            entry(SIGNATURE),
        ]);
        let found = offer(&whole, asset, "0.26.0").unwrap();
        assert_eq!((found.version.as_str(), &found.url), ("0.27.0", &at(asset)));
        assert_eq!(found.digest, Some(hex.to_ascii_lowercase()));
        assert_eq!(
            (found.sums_url, found.signature_url),
            (at(SUMS), at(SIGNATURE))
        );
        // Same or older: nothing; a platform without a file: nothing.
        assert_eq!(offer(&whole, asset, "0.27.0"), None);
        assert_eq!(offer(&whole, asset, "0.27.1"), None);
        assert_eq!(offer(&whole, "veylo-android-armv7.apk", "0.26.0"), None);
        // Nor without the list, or without its signature.
        for lacking in [
            vec![file.clone(), entry(SUMS)],
            vec![file.clone(), entry(SIGNATURE)],
        ] {
            assert_eq!(offer(&release(lacking), asset, "0.26.0"), None);
        }
        // A download off GitHub's hosts is never offered.
        let mut elsewhere = file;
        elsewhere["browser_download_url"] = veylo_base::json!("https://example.com/v.tar.gz");
        let elsewhere = release(vec![elsewhere, entry(SUMS), entry(SIGNATURE)]);
        assert_eq!(offer(&elsewhere, asset, "0.26.0"), None);
        let nothing = veylo_base::json!({ "message": "Not Found" });
        assert_eq!(offer(&nothing, asset, "0.26.0"), None);
    }

    /// The list signed by a key of this test's own, as `ssh-keygen -Y sign` does it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_checksum_counts_from_the_signed_list_of_that_version() {
        let dir = veylo_base::temp::folder().unwrap();
        let path = |name: &str| dir.path().join(name);
        let keygen = |args: &[&std::ffi::OsStr]| {
            let run = std::process::Command::new("ssh-keygen").args(args).output();
            run.is_ok_and(|out| out.status.success())
        };
        let os = std::ffi::OsStr::new;
        let key = path("key");
        if !keygen(&[
            os("-q"),
            os("-t"),
            os("ed25519"),
            os("-N"),
            os(""),
            os("-f"),
            key.as_os_str(),
        ]) {
            // (No OpenSSH here: `signed.rs` tests a signature made before.)
            return;
        }
        let public = std::fs::read_to_string(path("key.pub")).unwrap();
        let public = public.split(' ').nth(1).unwrap().to_owned();
        let hex = "c".repeat(64);
        let list = format!("# Veylo 0.27.0\n{hex}  veylo-linux-x64.tar.gz\n");
        std::fs::write(path(SUMS), &list).unwrap();
        let sums = path(SUMS);
        let sign = [
            os("-Y"),
            os("sign"),
            os("-f"),
            key.as_os_str(),
            os("-n"),
            os("veylo-release"),
        ];
        assert!(keygen(&[&sign[..], &[sums.as_os_str()]].concat()));
        let signature = std::fs::read_to_string(path(SIGNATURE)).unwrap();
        let told = |list: &str, key: &str, version: &str| {
            signed_checksum(list, &signature, key, version, "veylo-linux-x64.tar.gz").ok()
        };
        assert_eq!(told(&list, &public, "0.27.0"), Some(hex.clone()));
        assert_eq!(told(&list, &public, "0.28.0"), None, "an older list");
        assert_eq!(told(&list, signed::KEY, "0.27.0"), None, "another key");
        let changed = list.replace(&hex, &"d".repeat(64));
        assert_eq!(told(&changed, &public, "0.27.0"), None);
    }

    #[test]
    fn a_preview_release_cannot_be_installed() {
        // The review hook's release has no checksum: the download refuses before any request.
        let preview = Release::preview("9.9.9");
        let rt = task::Runtime::alone();
        let dir = veylo_base::temp::folder().unwrap();
        let to = dir.path().join("x.zip");
        let err = rt
            .block_on(verify_download_to(
                preview.url.clone(),
                to.clone(),
                preview.sha256.clone(),
            ))
            .unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
        assert!(!to.exists());
    }

    #[test]
    fn the_pill_walks_offer_working_permission_failed_and_later() {
        assert_eq!(Step::after(Ok(Outcome::NeedsPermission)), Step::Permission);
        assert_eq!(Step::after(Ok(Outcome::Installing)), Step::Later);
        assert_eq!(
            Step::after(Err("Couldn't download the update".into())),
            Step::Failed("Couldn't download the update".into())
        );
        assert_eq!(android_outcome("permission"), Outcome::NeedsPermission);
        assert_eq!(android_outcome("installing"), Outcome::Installing);
        let v = "0.15.0";
        let offer = pill_copy(&Step::Offer, v, (0, None));
        assert_eq!(offer, ("Veylo 0.15.0 is available".into(), "Update"));
        assert_eq!(
            pill_copy(&Step::Working, v, (0, None)).0,
            "Downloading Veylo 0.15.0\u{2026}"
        );
        assert_eq!(
            pill_copy(&Step::Working, v, (25, Some(100))).0,
            "Downloading Veylo 0.15.0\u{2026} 25%"
        );
        assert_eq!(
            pill_copy(&Step::Working, v, (100, Some(100))).0,
            "Installing Veylo 0.15.0\u{2026}"
        );
        assert_eq!(
            pill_copy(&Step::Working, v, (3 << 20, None)).0,
            "Downloading Veylo 0.15.0\u{2026} 3 MB"
        );
        assert_eq!(
            pill_copy(&Step::Working, v, (0, None)).1,
            "Updating\u{2026}"
        );
        assert_eq!(pill_copy(&Step::Permission, v, (0, None)).1, "Update");
        assert_eq!(
            pill_copy(&Step::Failed("No".into()), v, (0, None)),
            ("No".into(), "Try again")
        );
        assert_eq!(
            pill_copy(&Step::Ready, v, (100, Some(100))).0,
            "Veylo 0.15.0 is ready"
        );
        assert_eq!(
            pill_copy(&Step::WhenLeft, v, (100, Some(100))),
            (
                "Veylo 0.15.0 will install itself when you close Veylo".into(),
                "Install now"
            )
        );
        for name in ["offer", "working", "ready", "waits", "permission", "failed"] {
            assert!(Step::preview(name).is_some(), "{name}");
        }
        assert_eq!(Step::preview("other"), None);
    }

    #[test]
    fn windows_script_knows_the_native_package_and_earlier_installs() {
        let script = windows_apply_script();
        assert!(!script.contains("@ALLOWED@"));
        for name in WINDOWS_PACKAGE.iter().chain(WINDOWS_LEGACY) {
            assert!(
                script.contains(&format!("'{}'", name.to_ascii_lowercase())),
                "{name}"
            );
        }
        // The installed identity: the swap and the restart name veylo-dx.exe, and a package
        // without its .veylo-bundle (which makes the next update possible) is refused.
        assert!(script.contains("At $Dest 'veylo-dx.exe'"));
        assert!(script.contains("At $stage '.veylo-bundle'"));
        assert!(
            WINDOWS_PACKAGE.contains(&"veylo-dx.exe") && WINDOWS_PACKAGE.contains(&".veylo-bundle")
        );
        // A folder named like Flutter's data folder only counts as Veylo's when it is Flutter's.
        assert!(script.contains("'icudtl.dat'"));
    }

    /// Runs the Linux apply script for real on fake installs.
    #[cfg(target_os = "linux")]
    mod webos_script {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// What the script asks of a set whose installer ends with `state`, and whether a note was left that it did
        /// not work.
        fn asked(state: &str, restart: &str) -> (String, bool) {
            let root = veylo_base::temp::folder().unwrap();
            let work = root.path().join("updates/veylo-9.9.9-x");
            std::fs::create_dir_all(&work).unwrap();
            let package = work.join("veylo-webos.ipk");
            std::fs::write(&package, "package").unwrap();
            // The set's own: it answers for as long as somebody listens.
            let (sends, heard) = (root.path().join("luna-send-pub"), root.path().join("heard"));
            let body = format!(
                "#!/bin/sh\necho \"$2 $3\" >>'{}'\necho '{{\"returnValue\":true,\"subscribed\":true}}'\necho '{{\"details\":{{\"state\":\"installing\"}}}}'\ncase $2 in *install) echo '{{\"details\":{{\"state\":\"{state}\"}}}}';; esac\nexec cat >/dev/null\n",
                heard.display()
            );
            std::fs::write(&sends, body).unwrap();
            std::fs::set_permissions(&sends, std::fs::Permissions::from_mode(0o755)).unwrap();
            let script = work.join("apply.sh");
            let text = APPLY_WEBOS.replace("/usr/bin/luna-send-pub", &sends.to_string_lossy());
            std::fs::write(&script, text).unwrap();
            // (One that takes a moment to end.)
            let mut old = std::process::Command::new("sleep")
                .arg("1")
                .spawn()
                .unwrap();
            let id = old.id().to_string();
            let waits = std::thread::spawn(move || old.wait());
            let done = std::process::Command::new("/bin/sh")
                .arg(&script)
                .arg(id)
                .arg(&package)
                .args(["/its/folder", "9.9.9", restart])
                .env("APPID", "dev.veylo.tv")
                .stdin(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(done.success());
            assert!(waits.join().unwrap().unwrap().success());
            assert!(!work.exists(), "the staging folder is cleaned up");
            let note = std::fs::read_to_string(root.path().join("updates/not-here"));
            assert!(note.as_ref().is_ok_and(|note| note == "9.9.9\n") || note.is_err());
            (std::fs::read_to_string(heard).unwrap(), note.is_ok())
        }

        #[test]
        fn the_set_is_asked_once_veylo_has_ended() {
            let (said, is_failed) = asked("installed", "0");
            assert!(said.starts_with("luna://com.webos.appInstallService/dev/install {\"id\":"));
            assert!(
                said.contains("/veylo-webos.ipk\",\"subscribe\":true}\n"),
                "{said}"
            );
            assert_eq!((said.lines().count(), is_failed), (1, false));
            // Somebody pressed Install: Veylo comes back.
            let (said, is_failed) = asked("installed", "1");
            let launch = "luna://com.webos.applicationManager/launch {\"id\":\"dev.veylo.tv\"}";
            assert_eq!((said.lines().nth(1), is_failed), (Some(launch), false));
        }
        #[test]
        fn a_refused_package_is_told_to_the_copy_that_stays() {
            assert!(asked("install failed", "0").1);
        }
    }
    #[cfg(target_os = "linux")]
    mod linux_script {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A program that says its version, and when started leaves the mark `started` and does what
        /// `then` says; `$shown` is where it tells that its window is up.
        fn program(path: &Path, started: &Path, then: &str) {
            let body = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 9.9.9; exit 0; }}\n[ \"$1\" = --updated ] && shown=\"$2\"\necho >> '{}'\n{then}\n",
                started.display()
            );
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn wait_for(path: &Path) -> bool {
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                path.exists()
            })
        }
        struct Fake {
            root: veylo_base::temp::Folder,
        }
        impl Fake {
            /// An installed copy: an earlier client's folder, with a file the new package lacks.
            fn new() -> Self {
                let root = veylo_base::temp::folder().unwrap();
                let fake = Self { root };
                std::fs::create_dir_all(fake.at("home/icons/hicolor")).unwrap();
                let dest = fake.dest();
                std::fs::create_dir_all(dest.join("lib")).unwrap();
                std::fs::write(dest.join(".veylo-bundle"), "0.14.13\n").unwrap();
                std::fs::write(dest.join("lib/libflutter_linux_gtk.so"), "old").unwrap();
                program(&dest.join("veylo"), &fake.at("old-started"), "");
                fake
            }
            fn at(&self, name: &str) -> PathBuf {
                self.root.path().join(name)
            }
            /// (With a space in it.)
            fn dest(&self) -> PathBuf {
                self.at("my lib/veylo")
            }
            /// Packs what `fill` puts in `veylo/` and applies it; whether the script says it worked.
            fn update(&self, restart: &str, fill: impl Fn(&Path)) -> bool {
                let package = self.at("package");
                let _ = std::fs::remove_dir_all(&package);
                std::fs::create_dir_all(package.join("veylo/icons")).unwrap();
                fill(&package.join("veylo"));
                let work = self.at("updates/veylo-0.15.0-x");
                std::fs::create_dir_all(&work).unwrap();
                let tarball = work.join("veylo-linux.tar.gz");
                let pack = std::process::Command::new("tar")
                    .arg("-czf")
                    .arg(&tarball)
                    .arg("-C")
                    .arg(&package)
                    .arg("veylo")
                    .status();
                assert!(pack.unwrap().success());
                let gone = {
                    let mut child = std::process::Command::new("true").spawn().unwrap();
                    let _ = child.wait();
                    child.id().to_string()
                };
                let script = work.join("apply.sh");
                std::fs::write(&script, APPLY_LINUX).unwrap();
                let done = std::process::Command::new("/bin/sh")
                    .arg(&script)
                    .arg(gone)
                    .arg(&tarball)
                    .arg(self.dest())
                    .args(["0.15.0", restart])
                    .env("XDG_DATA_HOME", self.at("home"))
                    .status();
                assert!(!work.exists(), "the staging folder is cleaned up");
                done.unwrap().success()
            }
            fn version(&self) -> String {
                std::fs::read_to_string(self.dest().join(".veylo-bundle")).unwrap()
            }
            fn is_the_old_one(&self) -> bool {
                self.version() == "0.14.13\n" && self.dest().join("lib").exists()
            }
            /// What the copy that is back reads.
            fn note(&self) -> Option<String> {
                std::fs::read_to_string(self.at("updates/not-here")).ok()
            }
            /// The native package: veylo/veylo, veylo/.veylo-bundle, veylo/icons/*.
            fn good(&self, dir: &Path, then: &str) {
                std::fs::create_dir_all(dir.join("licenses")).unwrap();
                std::fs::write(dir.join(".veylo-bundle"), "0.15.0\n").unwrap();
                std::fs::write(dir.join("icons/veylo.png"), "png").unwrap();
                std::fs::write(dir.join("icons/veylo.svg"), "svg").unwrap();
                program(&dir.join("veylo"), &self.at("new-started"), then);
            }
        }
        /// It is up, and stays for a while.
        const FINE: &str = "touch \"$shown\"; sleep 3";

        #[test]
        fn a_good_package_takes_the_folder() {
            let fake = Fake::new();
            assert!(fake.update("1", |dir| fake.good(dir, FINE)));
            assert!(wait_for(&fake.at("new-started")), "the new copy starts");
            assert_eq!(fake.version(), "0.15.0\n");
            let dest = fake.dest();
            assert!(!dest.join("lib").exists(), "the earlier client's files go");
            assert!(
                !fake.at("my lib/veylo.old").exists(),
                "the backup is removed"
            );
            assert!(dest.join("licenses").is_dir() && fake.note().is_none());
            let icon = fake.at("home/icons/hicolor/512x512/apps/veylo.png");
            assert_eq!(std::fs::read_to_string(icon).unwrap(), "png");
        }
        #[test]
        fn a_copy_that_does_not_start_gives_way_to_the_old_one() {
            // It ends before its window is up.
            let fake = Fake::new();
            assert!(!fake.update("1", |dir| fake.good(dir, "exit 1")));
            assert!(
                wait_for(&fake.at("old-started")),
                "the old copy is started again"
            );
            assert!(fake.is_the_old_one());
            assert_eq!(fake.note().as_deref(), Some("0.15.0\n"));
            // It does not even run here: nothing was moved.
            let fake = Fake::new();
            let broken = |dir: &Path| {
                fake.good(dir, "");
                let program = "#!/bin/sh\nexit 127\n";
                std::fs::write(dir.join("veylo"), program).unwrap();
            };
            assert!(!fake.update("1", broken));
            assert!(fake.is_the_old_one() && fake.note().is_some());
        }
        #[test]
        fn a_package_that_is_none_changes_nothing() {
            let fake = Fake::new();
            let never = fake.at("never");
            assert!(!fake.update("1", |dir| program(&dir.join("veylo"), &never, "")));
            assert!(wait_for(&fake.at("old-started")), "the old copy restarts");
            assert!(fake.is_the_old_one() && fake.note().is_none() && !never.exists());
        }
        #[test]
        fn an_update_on_the_way_out_starts_nothing() {
            let fake = Fake::new();
            assert!(fake.update("0", |dir| fake.good(dir, FINE)));
            assert_eq!(fake.version(), "0.15.0\n");
            assert!(!fake.at("new-started").exists() && !fake.at("old-started").exists());
            // The old copy goes at the next start.
            let old = fake.at("my lib/veylo.old");
            assert!(old.exists());
            clear_old_copy(&fake.dest());
            assert!(!old.exists() && fake.version() == "0.15.0\n");
        }
    }
}
