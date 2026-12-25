//! Updates from the public releases repo, on Windows, macOS, Linux and Android.
//!
//! At launch and every few hours an installed copy asks GitHub for the latest release. A newer one
//! with this platform's file and a verified SHA-256 is offered in the update pill
//! (`app/view/chrome.rs`); Update downloads it, checks the SHA-256 and installs it: the desktop
//! platforms hand the file to a small helper script that waits for Veylo to quit, swaps the install
//! folder with a backup (rolled back when anything fails) and starts the new copy; Android hands the
//! APK to the system installer (`crate::android::install_update`).
//!
//! The release check, download and install scripts are the ones the Dioxus and Flutter clients
//! used, so a release published for the native app installs over either of them and the other way
//! round. Only public release metadata is fetched: no account, key or setting is ever sent.
use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// The public repo: its releases are the builds (published by .github/workflows/release.yml).
pub const REPO: &str = "Aleinto97/veylo-releases";

/// This platform's release asset; `None` where releases aren't packaged (an x86_64 Android
/// emulator build, an Intel Mac, Windows on ARM).
pub const ASSET: Option<&str> = if cfg!(all(target_os = "android", target_arch = "arm")) {
    Some("veylo-android-armv7.apk")
} else if cfg!(all(target_os = "android", target_arch = "aarch64")) {
    Some("veylo-android-arm64.apk")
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

/// What a `releases/latest` answer offers this build.
#[derive(Debug, PartialEq)]
enum Offer {
    /// Up to date, or nothing installable here (no file for this platform, no checksum).
    Nothing,
    Ready(Release),
    /// Newer, but GitHub gave no digest: its SHA-256 comes from the release's SHA256SUMS.txt.
    NeedsSums {
        version: String,
        url: String,
        sums_url: String,
    },
}

/// Read a `releases/latest` answer: is `tag_name` newer than `current`, with `asset` on GitHub's hosts?
fn offer(v: &serde_json::Value, asset: &str, current: &str) -> Offer {
    let Some(tag) = v["tag_name"].as_str() else {
        return Offer::Nothing;
    };
    let version = tag.trim_start_matches('v').to_owned();
    if !newer(&version, current) {
        return Offer::Nothing;
    }
    let Some(assets) = v["assets"].as_array() else {
        return Offer::Nothing;
    };
    let Some(entry) = assets.iter().find(|a| a["name"] == asset) else {
        return Offer::Nothing;
    };
    let Some(url) = entry["browser_download_url"].as_str().map(str::to_owned) else {
        return Offer::Nothing;
    };
    if !is_allowed_release_url(&url) {
        return Offer::Nothing;
    }
    if let Some(sha256) = parse_github_digest(entry["digest"].as_str()) {
        return Offer::Ready(Release {
            version,
            url,
            sha256,
        });
    }
    match assets
        .iter()
        .find(|a| a["name"] == "SHA256SUMS.txt")
        .and_then(|a| a["browser_download_url"].as_str())
        .filter(|u| is_allowed_release_url(u))
    {
        Some(sums_url) => Offer::NeedsSums {
            version,
            url,
            sums_url: sums_url.to_owned(),
        },
        // Fail closed: never offer an update without a valid 64-hex SHA-256 digest.
        None => Offer::Nothing,
    }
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
    FEED.get_or_init(|| {
        std::env::var("VEYLO_UPDATE_FEED")
            .ok()
            .and_then(|f| loopback_base(&f))
    })
    .as_deref()
}

/// `raw` as a base URL without its trailing slash when it is plain http(s) on loopback.
fn loopback_base(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let loopback = match parsed.host()? {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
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
        let same_origin = url::Url::parse(url)
            .ok()
            .zip(url::Url::parse(base).ok())
            .is_some_and(|(u, b)| {
                u.origin() == b.origin() && u.username().is_empty() && u.password().is_none()
            });
        if under && same_origin {
            return true;
        }
    }
    let Ok(parsed) = url::Url::parse(url) else {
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
    // SAFETY: _exit ends the process at once; nothing runs after it.
    unsafe { libc::_exit(0) }
}

/// Release files live on GitHub and its asset CDNs only: every redirect hop must stay on those
/// hosts over https, so a hijacked redirect can't point the download (or the checksum fetch) elsewhere.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if is_allowed_release_url(attempt.url().as_str()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

fn client() -> reqwest::Client {
    let builder = veylo_http::client()
        .user_agent(concat!("veylo/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect_policy())
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30));
    // The loopback feed is plain http; GitHub is https only.
    #[cfg(not(test))]
    let builder = builder.https_only(feed().is_none());
    builder.build().unwrap_or_default()
}

/// Whether this copy looks for updates at all: [`installed`], and built for release
/// (tools/release.sh sets `VEYLO_RELEASE_BUILD`): a development build, or a debug-signed APK
/// that can't take the release-signed update, never offers one.
pub fn enabled() -> bool {
    installed() && option_env!("VEYLO_RELEASE_BUILD").is_some()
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
    match runtime.block_on(install(release)) {
        // Android only; the desktop install quits instead of returning.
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
            tokio::time::sleep(wait.min(wait_after(u32::MAX))).await;
        }
    }
}

/// A release `found` while the app runs, for the update pill: a version not offered yet comes
/// forward, also after Later; the one already offered changes nothing on screen. An update being
/// installed is left alone. Whether this version is a new one.
pub fn offer_found(offered: &mut Option<Release>, step: &mut Step, found: Release) -> bool {
    if *step == Step::Working {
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
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return Err(());
    };
    match offer(&v, asset, RUNNING_VERSION) {
        Offer::Nothing => Ok(None),
        Offer::Ready(release) => Ok(Some(release)),
        Offer::NeedsSums {
            version,
            url,
            sums_url,
        } => {
            let resp = http
                .get(&sums_url)
                .send()
                .await
                .map_err(|_| ())?
                .error_for_status()
                .map_err(|_| ())?;
            let text = resp.text().await.map_err(|_| ())?;
            // Fail closed: never offer an update unless a valid 64-hex SHA-256 digest was verified.
            Ok(parse_sha256sums(&text, asset).map(|sha256| Release {
                version,
                url,
                sha256,
            }))
        }
    }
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
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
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

async fn verify_download_to(url: String, to: PathBuf, expected_sha256: String) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let expected = expected_sha256.trim().to_ascii_lowercase();
    anyhow::ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        tr!("Update refused: missing verified SHA-256 checksum.")
    );
    RECEIVED.store(0, Ordering::Relaxed);
    EXPECTED.store(0, Ordering::Relaxed);
    let mut response = client()
        .get(&url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| anyhow!(tr!("Couldn't download the update")))?;
    // A redirect off GitHub's hosts stops the client at the 3xx answer, which is no update file.
    anyhow::ensure!(
        !response.status().is_redirection(),
        tr!("Couldn't download the update")
    );
    if let Some(len) = response.content_length() {
        anyhow::ensure!(
            len <= MAX_UPDATE_BYTES,
            tr!("The update file is unexpectedly large.")
        );
        EXPECTED.store(len, Ordering::Relaxed);
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).context(tr!("Couldn't save the update"))?;
    }
    let part = to.with_extension(format!(
        "{}.part",
        to.extension().and_then(|e| e.to_str()).unwrap_or("bin")
    ));
    let _ = std::fs::remove_file(&part);
    let mut file = std::fs::File::create(&part).context(tr!("Couldn't save the update"))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        let _ = std::fs::remove_file(&part);
        anyhow!(tr!("The download was interrupted"))
    })? {
        written = written.saturating_add(chunk.len() as u64);
        if written > MAX_UPDATE_BYTES {
            drop(file);
            let _ = std::fs::remove_file(&part);
            anyhow::bail!(tr!("The update file is unexpectedly large."));
        }
        RECEIVED.store(written, Ordering::Relaxed);
        hasher.update(&chunk);
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Err(e).context(tr!("Couldn't save the update"));
        }
    }
    file.sync_all().context(tr!("Couldn't save the update"))?;
    drop(file);
    let actual = crate::hex(&hasher.finalize());
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        anyhow::bail!(tr!("The downloaded update failed verification. Try again."));
    }
    if let Err(e) = std::fs::rename(&part, &to) {
        let _ = std::fs::remove_file(&part);
        return Err(e).context(tr!("Couldn't save the update"));
    }
    Ok(())
}

/// Create a private, unpredictable staging directory under Veylo's own data folder (never shared /tmp).
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
fn update_work_dir(version: &str) -> Result<PathBuf> {
    let mut rnd = [0u8; 8];
    getrandom::fill(&mut rnd)
        .map_err(|_| anyhow!(tr!("Couldn't generate an update folder name")))?;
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
            tokio::task::spawn_blocking(move || file_matches_sha256(&apk_check, &expected))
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

/// Android: download and verify the APK, then hand it to the system installer (a PackageInstaller
/// session; see `crate::android::install_update`), which answers `"permission"` when the viewer
/// must first allow Veylo to install apps, or `"installing"`.
#[cfg(target_os = "android")]
pub async fn install(release: Release) -> Result<Outcome> {
    let apk = download_apk(&release).await?;
    let status = crate::backend::on_runtime(async move {
        tokio::task::spawn_blocking(move || crate::android::install_update(&apk))
            .await
            .map_err(|_| anyhow!(tr!("The installer could not start")))?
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
pub const WINDOWS_PACKAGE: &[&str] = &["veylo-dx.exe", ".veylo-bundle", "picks-ai", "licenses"];

/// Entries an earlier Veylo for Windows left in its folder (the Dioxus client's libmpv, the
/// Flutter client's engine, plugins, ANGLE and runtime DLLs). A folder holding nothing but these
/// and [`WINDOWS_PACKAGE`] is Veylo's own, so the update replaces it whole and they go.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub const WINDOWS_LEGACY: &[&str] = &[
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

/// Waits for Veylo to close, stages the zip into a fresh folder, swaps atomically with
/// backup/rollback, and relaunches. `@ALLOWED@` becomes [`WINDOWS_PACKAGE`] and [`WINDOWS_LEGACY`].
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const APPLY_WINDOWS: &str = r#"param([int]$ProcessId, [string]$Zip, [string]$Dest)
$ErrorActionPreference = 'Stop'
$work = Split-Path -Parent $Zip
$stage = Join-Path $work 'new'
$backup = "$Dest.old"
$exe = Join-Path $Dest 'veylo-dx.exe'
$swapped = $false
# Out of Veylo's folder: Windows can't move a folder that is any process's current directory, and
# the shortcuts start Veylo (whose current directory this helper inherits) inside it.
Set-Location -LiteralPath $work
# Put the previous install back: whatever half-copied folder sits at $Dest goes, the backup returns.
function Restore-Backup {
    if (-not (Test-Path (Join-Path $backup 'veylo-dx.exe'))) { return $false }
    try {
        if (Test-Path $Dest) { Remove-Item -Recurse -Force $Dest -ErrorAction Stop }
        Move-Item -Path $backup -Destination $Dest -ErrorAction Stop
        return $true
    } catch { return $false }
}
try {
    try { Wait-Process -Id $ProcessId -Timeout 30 -ErrorAction SilentlyContinue } catch {}
    Start-Sleep -Milliseconds 500
    # An earlier swap was cut off after the old install moved aside: that backup IS the install.
    if (-not (Test-Path $exe)) { [void](Restore-Backup) }
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    Expand-Archive -Force -Path $Zip -DestinationPath $stage
    if (-not (Test-Path (Join-Path $stage 'veylo-dx.exe'))) { throw 'Update archive missing veylo-dx.exe' }
    if (-not (Test-Path (Join-Path $stage '.veylo-bundle'))) { throw 'Update archive missing .veylo-bundle' }
    # Only replace the entire parent directory when it exclusively holds Veylo's own files: this
    # package's, an earlier Veylo's (Dioxus, Flutter) or anything the new bundle ships. If
    # veylo-dx.exe lives in a shared folder (e.g. Downloads), replace only Veylo's staged entries in place.
    $allowed = @(@ALLOWED@)
    foreach ($entry in (Get-ChildItem -LiteralPath $stage -Force)) { $allowed += $entry.Name.ToLowerInvariant() }
    $hasForeign = $false
    if (Test-Path $Dest) {
        foreach ($item in (Get-ChildItem -LiteralPath $Dest -Force)) {
            $name = $item.Name.ToLowerInvariant()
            if (($allowed -notcontains $name) -or
                (($name -eq 'licenses') -and -not (Test-Path (Join-Path $item.FullName 'THIRD_PARTY_LICENSES.md'))) -or
                (($name -eq 'data') -and -not (Test-Path (Join-Path $item.FullName 'icudtl.dat')))) {
                $hasForeign = $true; break
            }
        }
    }
    if ($hasForeign) {
        $itemBackup = Join-Path $work 'prev-items'
        for ($i = 0; $i -lt 10 -and -not $swapped; $i++) {
            $backed = @()
            try {
                if (Test-Path $itemBackup) { Remove-Item -Recurse -Force $itemBackup }
                New-Item -ItemType Directory -Path $itemBackup | Out-Null
                foreach ($entry in (Get-ChildItem -LiteralPath $stage -Force)) {
                    $dstItem = Join-Path $Dest $entry.Name
                    if (($entry.Name -ieq 'licenses') -and (Test-Path $dstItem) -and -not (Test-Path (Join-Path $dstItem 'THIRD_PARTY_LICENSES.md'))) {
                        continue
                    }
                    if (Test-Path $dstItem) {
                        Move-Item -LiteralPath $dstItem -Destination (Join-Path $itemBackup $entry.Name) -ErrorAction Stop
                        $backed += $entry.Name
                    }
                    Copy-Item -LiteralPath $entry.FullName -Destination $dstItem -Recurse -Force -ErrorAction Stop
                }
                if (-not (Test-Path $exe)) { throw 'New install is missing veylo-dx.exe' }
                $swapped = $true
            } catch {
                foreach ($name in $backed) {
                    $dstItem = Join-Path $Dest $name
                    $bakItem = Join-Path $itemBackup $name
                    if (Test-Path $bakItem) {
                        if (Test-Path $dstItem) { Remove-Item -Recurse -Force $dstItem -ErrorAction SilentlyContinue }
                        Move-Item -LiteralPath $bakItem -Destination $dstItem -ErrorAction SilentlyContinue
                    }
                }
                Start-Sleep -Seconds 1
            }
        }
    } else {
        for ($i = 0; $i -lt 10 -and -not $swapped; $i++) {
            $moved = $false
            try {
                # Only remove an existing backup that is genuinely an earlier Veylo bundle and while the current install is healthy.
                if ((Test-Path (Join-Path $backup 'veylo-dx.exe')) -and (Test-Path $exe)) { Remove-Item -Recurse -Force $backup }
                Move-Item -Path $Dest -Destination $backup -ErrorAction Stop
                $moved = $true
                Move-Item -Path $stage -Destination $Dest -ErrorAction Stop
                if (-not (Test-Path $exe)) { throw 'New install is missing veylo-dx.exe' }
                $swapped = $true
            } catch {
                if ($moved) { [void](Restore-Backup) }
                Start-Sleep -Seconds 1
            }
        }
        # The backup is deleted only once the new veylo-dx.exe is verifiably in place.
        if ($swapped) {
            if (Test-Path $exe) {
                Remove-Item -Recurse -Force $backup -ErrorAction SilentlyContinue
            } else {
                $swapped = $false
                [void](Restore-Backup)
            }
        }
    }
} finally {
    # Last resort: nothing runnable at $Dest but a backup exists.
    if (-not (Test-Path $exe)) { [void](Restore-Backup) }
    if (Test-Path $exe) { Start-Process -FilePath $exe -WorkingDirectory $Dest }
    # A failed swap keeps its staging folder (the downloaded zip) for inspection or a retry.
    if ($swapped) { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }
}
"#;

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

/// Download the release, hand it to the helper and quit so the files can be replaced.
#[cfg(target_os = "windows")]
pub async fn install(release: Release) -> Result<Outcome> {
    let exe = std::env::current_exe().context(tr!("Couldn't find Veylo's folder"))?;
    let dest = bundle_dir_for(&exe).context(tr!(
        "Install Veylo with the install command first so it can update itself"
    ))?;
    let work = update_work_dir(&release.version)?;
    let zip = work.join(ASSET.context(tr!("No update for this platform"))?);
    let script = work.join("apply.ps1");
    download(release.url.clone(), zip.clone(), release.sha256.clone()).await?;
    std::fs::write(&script, windows_apply_script()).context(tr!("Couldn't save the update"))?;
    let ps = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|r| r.join("System32\\WindowsPowerShell\\v1.0\\powershell.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));
    let mut helper = std::process::Command::new(ps);
    helper
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script)
        .arg("-ProcessId")
        .arg(std::process::id().to_string())
        .arg("-Zip")
        .arg(&zip)
        .arg("-Dest")
        .arg(&dest)
        // Not Veylo's folder (the shortcuts' working directory): the swap moves that folder.
        .current_dir(&work);
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        helper.creation_flags(CREATE_NO_WINDOW);
    }
    // Playback progress still queued is written first: the app quits right after the helper starts.
    crate::backend::flush_progress().await;
    crate::backend::flush_writes();
    helper.spawn().context(tr!("Couldn't start the updater"))?;
    quit_for_update(&release.version);
}

/// macOS: waits for Veylo to close, stages on the same volume, swaps Veylo.app with rollback on
/// failure, and relaunches. The zip holds `Veylo.app` at its root.
#[cfg(target_os = "macos")]
const APPLY_MAC: &str = r#"pid="$1"; zip="$2"; app="$3"
work=$(dirname "$zip")
parent=$(dirname "$app")
stage="$parent/.Veylo.app.new.$$"
cleanup() { rm -rf "$work" "$stage"; }
trap cleanup EXIT
for _ in $(seq 1 60); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
mkdir -p "$stage" && ditto -x -k "$zip" "$stage" || { open "$app"; exit 1; }
[ -d "$stage/Veylo.app" ] && [ ! -L "$stage/Veylo.app" ] || { open "$app"; exit 1; }
rm -rf "$app.old"
if mv "$app" "$app.old"; then
    if mv "$stage/Veylo.app" "$app"; then
        rm -rf "$app.old"
        xattr -dr com.apple.quarantine "$app" 2>/dev/null
    else
        mv "$app.old" "$app" 2>/dev/null
    fi
fi
open "$app"
"#;

/// The Veylo.app this copy runs from (Veylo.app/Contents/MacOS/<executable>).
#[cfg(target_os = "macos")]
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.ancestors().nth(3)?;
    app.extension()
        .is_some_and(|e| e == "app")
        .then(|| app.to_path_buf())
}

#[cfg(target_os = "macos")]
pub async fn install(release: Release) -> Result<Outcome> {
    let app = app_bundle().context(tr!(
        "Only an installed Veylo.app can update itself: run the install command again"
    ))?;
    let parent = app
        .parent()
        .context(tr!("Couldn't locate Veylo.app's folder"))?;
    // Verify the target folder is writable before quitting so we don't fail silently after exit.
    let probe = parent.join(format!(".veylo-update-probe-{}", std::process::id()));
    std::fs::File::create(&probe).context(tr!(
        "Veylo doesn't have permission to update the folder Veylo.app is in"
    ))?;
    let _ = std::fs::remove_file(&probe);
    let work = update_work_dir(&release.version)?;
    let zip = work.join(ASSET.context(tr!("No update for this platform"))?);
    let script = work.join("apply.sh");
    download(release.url.clone(), zip.clone(), release.sha256.clone()).await?;
    std::fs::write(&script, APPLY_MAC).context(tr!("Couldn't save the update"))?;
    crate::backend::flush_progress().await;
    crate::backend::flush_writes();
    std::process::Command::new("/bin/sh")
        .arg(&script)
        .arg(std::process::id().to_string())
        .arg(&zip)
        .arg(&app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context(tr!("Couldn't start the updater"))?;
    quit_for_update(&release.version);
}

/// The bundled Linux install folder (`~/.local/lib/veylo`), only when installed from a release bundle.
#[cfg(target_os = "linux")]
pub fn linux_install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    bundle_dir_for(&exe)
}

/// Linux: waits for Veylo to close, unpacks the bundle beside the target directory, swaps atomically
/// with rollback on failure, updates installed user icons if present, and relaunches. The tarball
/// holds one folder `veylo/` with the executable `veylo/veylo` and the marker `veylo/.veylo-bundle`.
#[cfg(target_os = "linux")]
const APPLY_LINUX: &str = r#"pid="$1"; tarball="$2"; dest="$3"
work=$(dirname "$tarball")
parent=$(dirname "$dest")
stage="$parent/.veylo.new.$$"
cleanup() { rm -rf "$work" "$stage"; }
trap cleanup EXIT
i=0
while [ "$i" -lt 60 ]; do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.5
    i=$((i + 1))
done
mkdir -p "$stage" && tar -xzf "$tarball" -C "$stage" || { nohup "$dest/veylo" >/dev/null 2>&1 </dev/null & exit 1; }
[ -x "$stage/veylo/veylo" ] && [ -f "$stage/veylo/.veylo-bundle" ] || { nohup "$dest/veylo" >/dev/null 2>&1 </dev/null & exit 1; }
backup="$dest.old"
if [ -d "$backup" ] && [ -f "$backup/.veylo-bundle" ]; then
    rm -rf "$backup"
elif [ -e "$backup" ]; then
    backup="$dest.old.$$"
fi
if mv "$dest" "$backup"; then
    if mv "$stage/veylo" "$dest"; then
        rm -rf "$backup"
    else
        mv "$backup" "$dest" 2>/dev/null || true
    fi
fi
data_home=${XDG_DATA_HOME:-$HOME/.local/share}
if [ -d "$data_home/icons/hicolor" ]; then
    mkdir -p "$data_home/icons/hicolor/512x512/apps" "$data_home/icons/hicolor/scalable/apps" 2>/dev/null || true
    [ -f "$dest/icons/veylo.png" ] && cp "$dest/icons/veylo.png" "$data_home/icons/hicolor/512x512/apps/veylo.png" 2>/dev/null || true
    [ -f "$dest/icons/veylo.svg" ] && cp "$dest/icons/veylo.svg" "$data_home/icons/hicolor/scalable/apps/veylo.svg" 2>/dev/null || true
fi
nohup "$dest/veylo" >/dev/null 2>&1 </dev/null &
"#;

#[cfg(target_os = "linux")]
pub async fn install(release: Release) -> Result<Outcome> {
    let dest = linux_install_dir().context(tr!(
        "Install Veylo with the install script first so it can update itself"
    ))?;
    let parent = dest
        .parent()
        .context(tr!("Couldn't locate Veylo's folder"))?;
    let probe = parent.join(format!(".veylo-update-probe-{}", std::process::id()));
    std::fs::File::create(&probe).context(tr!(
        "Veylo doesn't have permission to update its install folder"
    ))?;
    let _ = std::fs::remove_file(&probe);
    let work = update_work_dir(&release.version)?;
    let tarball = work.join(ASSET.context(tr!("No update for this platform"))?);
    let script = work.join("apply.sh");
    download(release.url.clone(), tarball.clone(), release.sha256.clone()).await?;
    std::fs::write(&script, APPLY_LINUX).context(tr!("Couldn't save the update"))?;
    crate::backend::flush_progress().await;
    crate::backend::flush_writes();
    std::process::Command::new("/bin/sh")
        .arg(&script)
        .arg(std::process::id().to_string())
        .arg(&tarball)
        .arg(&dest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context(tr!("Couldn't start the updater"))?;
    quit_for_update(&release.version);
}

/// Fallback for unsupported targets.
#[cfg(not(any(
    target_os = "android",
    target_os = "windows",
    target_os = "macos",
    target_os = "linux"
)))]
pub async fn install(_release: Release) -> Result<Outcome> {
    Err(anyhow!(tr!("Update Veylo by building it again")))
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
    #[cfg(target_os = "android")]
    return true;
    #[cfg(target_os = "linux")]
    return linux_install_dir().is_some();
    #[cfg(target_os = "windows")]
    return std::env::current_exe()
        .ok()
        .and_then(|exe| bundle_dir_for(&exe))
        .is_some();
    #[cfg(target_os = "macos")]
    return app_bundle()
        .is_some_and(|app| macos_installed_bundle(&app) && app.parent().is_some_and(writable_dir));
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

/// Whether this user may create files in `dir` (where the update swaps Veylo.app).
#[cfg(target_os = "macos")]
fn writable_dir(dir: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid NUL-terminated path; access only reads it.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Where the update pill is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// "Veylo x.y is available" with Update and Later.
    Offer,
    /// Downloading, verifying and handing over (the desktop app quits at the end of it).
    Working,
    /// Android wants the viewer to allow Veylo to install apps; Update again afterwards.
    Permission,
    /// Something failed: the reason and Try again.
    Failed(String),
    /// Put away for this session (Later, or Android's installer took over).
    Later,
}

impl Step {
    /// A testing hook for the pill's looks: `offer`, `working`, `permission` or `failed`.
    pub fn preview(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "offer" => Step::Offer,
            "working" => Step::Working,
            "permission" => Step::Permission,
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
        Step::Offer | Step::Later => (tr!("Veylo {version} is available"), tr!("Update")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        use sha2::{Digest, Sha256};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let payload = b"veylo release payload bytes for integrity check";
        let good_hash = crate::hex(&Sha256::digest(payload));
        let bad_hash = "0".repeat(64);
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut req = [0u8; 1024];
                    let _ = sock.read(&mut req).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(payload).await;
                    let _ = sock.shutdown().await;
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
            server.await.unwrap();
        });
    }

    #[test]
    fn bundle_dir_requires_marker() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("veylo");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(bundle_dir_for(&exe), None);
        std::fs::write(dir.path().join(".veylo-bundle"), b"0.13.7\n").unwrap();
        assert_eq!(bundle_dir_for(&exe), Some(dir.path().to_path_buf()));
    }

    #[test]
    fn a_build_folder_copy_never_updates_itself() {
        // `cargo test` runs from target/, which has no .veylo-bundle: no check, no install.
        if !cfg!(target_os = "android") {
            assert!(!installed());
            assert!(!enabled());
        }
    }

    #[test]
    fn picks_this_platforms_release_file() {
        assert_eq!(
            asset_for(std::env::consts::OS, std::env::consts::ARCH),
            ASSET
        );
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
    fn offers_a_newer_release_only_with_its_file_and_checksum() {
        let hex = "B".repeat(64);
        let dl = "https://github.com/Aleinto97/veylo-releases/releases/download/v0.15.0/veylo-linux-x64.tar.gz";
        let sums =
            "https://github.com/Aleinto97/veylo-releases/releases/download/v0.15.0/SHA256SUMS.txt";
        let release = |assets: serde_json::Value| serde_json::json!({ "tag_name": "v0.15.0", "assets": assets });
        let with_digest = release(serde_json::json!([
            { "name": "veylo-windows-x64.zip", "browser_download_url": "https://github.com/x/y.zip", "digest": format!("sha256:{}", "c".repeat(64)) },
            { "name": "veylo-linux-x64.tar.gz", "browser_download_url": dl, "digest": format!("sha256:{hex}") },
        ]));
        assert_eq!(
            offer(&with_digest, "veylo-linux-x64.tar.gz", "0.14.13"),
            Offer::Ready(Release {
                version: "0.15.0".into(),
                url: dl.into(),
                sha256: hex.to_ascii_lowercase()
            })
        );
        // Same or older: nothing; a platform without a file: nothing.
        assert_eq!(
            offer(&with_digest, "veylo-linux-x64.tar.gz", "0.15.0"),
            Offer::Nothing
        );
        assert_eq!(
            offer(&with_digest, "veylo-linux-x64.tar.gz", "0.15.1"),
            Offer::Nothing
        );
        assert_eq!(
            offer(&with_digest, "veylo-android-armv7.apk", "0.14.13"),
            Offer::Nothing
        );
        // No digest: the checksum comes from SHA256SUMS.txt, and without that file nothing is offered.
        let no_digest = release(serde_json::json!([
            { "name": "veylo-linux-x64.tar.gz", "browser_download_url": dl },
            { "name": "SHA256SUMS.txt", "browser_download_url": sums },
        ]));
        assert_eq!(
            offer(&no_digest, "veylo-linux-x64.tar.gz", "0.14.13"),
            Offer::NeedsSums {
                version: "0.15.0".into(),
                url: dl.into(),
                sums_url: sums.into()
            }
        );
        let no_checksum = release(
            serde_json::json!([{ "name": "veylo-linux-x64.tar.gz", "browser_download_url": dl }]),
        );
        assert_eq!(
            offer(&no_checksum, "veylo-linux-x64.tar.gz", "0.14.13"),
            Offer::Nothing
        );
        // A download off GitHub's hosts is never offered.
        let elsewhere = release(serde_json::json!([
            { "name": "veylo-linux-x64.tar.gz", "browser_download_url": "https://example.com/v.tar.gz", "digest": format!("sha256:{hex}") },
        ]));
        assert_eq!(
            offer(&elsewhere, "veylo-linux-x64.tar.gz", "0.14.13"),
            Offer::Nothing
        );
        assert_eq!(
            offer(
                &serde_json::json!({ "message": "Not Found" }),
                "veylo-linux-x64.tar.gz",
                "0.14.13"
            ),
            Offer::Nothing
        );
    }

    #[test]
    fn a_preview_release_cannot_be_installed() {
        // The review hook's release has no checksum: the download refuses before any request.
        let preview = Release::preview("9.9.9");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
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
        assert_eq!(
            pill_copy(&Step::Offer, v, (0, None)),
            ("Veylo 0.15.0 is available".into(), "Update")
        );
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
        for name in ["offer", "working", "permission", "failed"] {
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
        assert!(script.contains("Join-Path $Dest 'veylo-dx.exe'"));
        assert!(script.contains("Join-Path $stage '.veylo-bundle'"));
        assert!(
            WINDOWS_PACKAGE.contains(&"veylo-dx.exe") && WINDOWS_PACKAGE.contains(&".veylo-bundle")
        );
        // A folder named like Flutter's data folder only counts as Veylo's when it is Flutter's.
        assert!(script.contains("'icudtl.dat'"));
    }

    /// Runs the Linux apply script for real on a fake install: a good package replaces the
    /// folder (old files gone, icons refreshed, the new copy started); a package without its
    /// marker leaves the install alone and starts the old copy again.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_script_swaps_the_folder_and_rolls_back_a_bad_package() {
        use std::os::unix::fs::PermissionsExt;
        fn exe(path: &std::path::Path, marker: &std::path::Path) {
            let body = format!("#!/bin/sh\necho started > '{}'\n", marker.display());
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn wait_for(path: &std::path::Path) -> bool {
            (0..100).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                path.exists()
            })
        }
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join("icons/hicolor")).unwrap();
        // The installed copy (an earlier client's folder, with a file the new package lacks).
        let dest = root.path().join("lib/veylo");
        std::fs::create_dir_all(dest.join("lib")).unwrap();
        std::fs::write(dest.join(".veylo-bundle"), "0.14.13\n").unwrap();
        std::fs::write(dest.join("lib/libflutter_linux_gtk.so"), "old").unwrap();
        let old_started = root.path().join("old-started");
        exe(&dest.join("veylo"), &old_started);
        let dead_pid = {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let pid = child.id();
            child.wait().unwrap();
            pid
        };
        let run = |package: &std::path::Path| {
            let work = root.path().join(format!(
                "work-{}",
                package.file_name().unwrap().to_string_lossy()
            ));
            std::fs::create_dir_all(&work).unwrap();
            let tarball = work.join("veylo-linux.tar.gz");
            let ok = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&tarball)
                .arg("-C")
                .arg(package)
                .arg("veylo")
                .status()
                .unwrap();
            assert!(ok.success());
            let script = work.join("apply.sh");
            std::fs::write(&script, APPLY_LINUX).unwrap();
            let status = std::process::Command::new("/bin/sh")
                .arg(&script)
                .arg(dead_pid.to_string())
                .arg(&tarball)
                .arg(&dest)
                .env("XDG_DATA_HOME", &home)
                .status()
                .unwrap();
            (status, work)
        };

        // A package without .veylo-bundle: refused, nothing moves, the old copy starts again.
        let bad = root.path().join("bad");
        std::fs::create_dir_all(bad.join("veylo")).unwrap();
        exe(&bad.join("veylo/veylo"), &root.path().join("never"));
        let (status, work) = run(&bad);
        assert!(!status.success());
        assert!(wait_for(&old_started), "the old copy restarts");
        assert!(dest.join("lib/libflutter_linux_gtk.so").exists());
        assert!(!work.exists(), "the staging folder is cleaned up");

        // The native package: veylo/veylo, veylo/.veylo-bundle, veylo/icons/*.
        let good = root.path().join("good");
        std::fs::create_dir_all(good.join("veylo/icons")).unwrap();
        std::fs::create_dir_all(good.join("veylo/picks-ai/runtime")).unwrap();
        std::fs::write(good.join("veylo/.veylo-bundle"), "0.15.0\n").unwrap();
        std::fs::write(good.join("veylo/icons/veylo.png"), "png").unwrap();
        std::fs::write(good.join("veylo/icons/veylo.svg"), "svg").unwrap();
        let new_started = root.path().join("new-started");
        exe(&good.join("veylo/veylo"), &new_started);
        let (status, work) = run(&good);
        assert!(status.success());
        assert!(wait_for(&new_started), "the new copy starts");
        assert_eq!(
            std::fs::read_to_string(dest.join(".veylo-bundle")).unwrap(),
            "0.15.0\n"
        );
        assert!(
            !dest.join("lib").exists(),
            "the earlier client's files go with the old folder"
        );
        assert!(
            !root.path().join("lib/veylo.old").exists(),
            "the backup is removed"
        );
        assert!(dest.join("picks-ai/runtime").is_dir());
        assert_eq!(
            std::fs::read_to_string(home.join("icons/hicolor/512x512/apps/veylo.png")).unwrap(),
            "png"
        );
        assert!(!work.exists());
    }
}
