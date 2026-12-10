//! Sentry crash & error reporting for the Flutter bridge.
//!
//! One client lives here, in Rust: backend panics are caught by Sentry's panic hook, failed
//! bridge calls are reported per op, and Dart/Flutter errors are forwarded through the
//! `report_error` op. Nothing leaves the device unless Settings → "Opt-in diagnostics"
//! (`telemetry_enabled`, off by default) is on, and every string is passed through
//! `backend::redact_diagnostic` first (add-on URLs, keys, tokens, emails, home paths stripped).
//!
//! The DSN comes from `VEYLO_SENTRY_DSN` at build time (or at run time, for local testing). It is
//! never committed; without one, reporting is compiled in but inert.

use crate::backend;
use sentry::protocol::{Event, Level, Value as SentryValue};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static GUARD: OnceLock<Option<sentry::ClientInitGuard>> = OnceLock::new();
/// Last time each op's failure was sent: one report per op every 10 minutes keeps quota sane.
static LAST_SENT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
const OP_REPORT_EVERY: Duration = Duration::from_secs(600);

fn dsn() -> Option<String> {
    std::env::var("VEYLO_SENTRY_DSN").ok()
        .or_else(|| option_env!("VEYLO_SENTRY_DSN").map(str::to_owned))
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty())
}

/// The client options every report goes out with (the DSN and transport are added by the caller).
fn client_options() -> sentry::ClientOptions {
    let mut options = sentry::ClientOptions::default();
    options.release = Some(concat!("veylo-flutter@", env!("CARGO_PKG_VERSION")).into());
    // CI's runtime and backend tests build the bridge with `ci-reports` (never a shipped build):
    // their reports, traces and logs must not count as real installs' "release" data.
    options.environment = Some(
        if cfg!(feature = "ci-reports") { "ci-runtime" } else if cfg!(debug_assertions) { "debug" } else { "release" }.into(),
    );
    options.send_default_pii = false;
    // A fixed name: left empty, the contexts integration fills in the machine's hostname, which
    // then rides on every transaction (`server_name`) and log (`server.address`).
    options.server_name = Some("veylo".into());
    options.attach_stacktrace = false;
    options.max_breadcrumbs = 40;
    options.before_send = Some(Arc::new(|event| {
        if !reports_on() { return None; }
        Some(scrub(event))
    }));
    options.before_breadcrumb = Some(Arc::new(|mut b| {
        if !reports_on() { return None; }
        b.message = b.message.map(|m| backend::redact_diagnostic(&m));
        b.data.clear();
        Some(b)
    }));
    // Logs: redacted, and dropped like events when diagnostics are off.
    options.before_send_log = Some(Arc::new(|mut log| {
        if !reports_on() { return None; }
        log.body = backend::redact_diagnostic(&log.body);
        log.attributes.remove("server.address");
        for attr in log.attributes.values_mut() { redact_value(&mut attr.0); }
        Some(log)
    }));
    // Tracing: every bridge op is a transaction (op name + duration + status, no data).
    // All of them locally/debug, 10% in release builds.
    options.traces_sample_rate(if cfg!(debug_assertions) { 1.0 } else { 0.1 })
}

/// Start Sentry once. Call after `backend::init()` so Sentry's panic hook chains the backend's
/// redacting hook (which still writes `last-panic.txt`) instead of being replaced by it.
pub fn init() {
    GUARD.get_or_init(|| {
        let dsn = dsn()?;
        let guard = sentry::init((dsn, client_options()));
        sentry::configure_scope(|scope| {
            scope.set_tag("os", std::env::consts::OS);
            scope.set_tag("arch", std::env::consts::ARCH);
            scope.set_tag("shell", "flutter");
            if let Ok(t) = std::env::var("VEYLO_TEST_TARGET") { scope.set_tag("test_target", t); }
        });
        Some(guard)
    });
}

pub fn active() -> bool {
    GUARD.get().is_some_and(Option::is_some)
}

/// Set by the `force_reports` op: CI runtime tests report without touching the user's setting.
/// Only debug builds and bridges built with the `ci-reports` feature (app-runtime.yml) honour it
/// (or `VEYLO_SENTRY_TEST`): a released app reports only when its user turned diagnostics on.
static FORCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const FORCE_ALLOWED: bool = cfg!(any(debug_assertions, feature = "ci-reports"));

/// Force reports on for a test run; false (and nothing changes) in a release build.
pub fn force_reports() -> bool {
    if FORCE_ALLOWED { FORCED.store(true, std::sync::atomic::Ordering::Relaxed); }
    FORCE_ALLOWED
}

/// Opt-in diagnostics, or (test builds only) a forced run or `VEYLO_SENTRY_TEST` in the environment.
fn reports_on() -> bool {
    backend::telemetry_enabled()
        || (FORCE_ALLOWED
            && (FORCED.load(std::sync::atomic::Ordering::Relaxed) || std::env::var_os("VEYLO_SENTRY_TEST").is_some()))
}

fn sending() -> bool { active() && reports_on() }

/// A performance transaction for one bridge op, only when reports are on (no data, just timing).
pub fn op_transaction(op: &str) -> Option<sentry::TransactionOrSpan> {
    if !sending() || op == "report_error" || op == "flush_reports" { return None; }
    // The player polls state several times a second and sends commands and
    // subtitle bitmaps at playback rate: tracing those floods Sentry with tens
    // of thousands of transactions an hour. Open and probe stay traced.
    if matches!(op, "rust_player_state" | "rust_player_command" | "rust_player_subtitle_bitmap") { return None; }
    let ctx = sentry::TransactionContext::new(&format!("bridge.{op}"), "bridge.op");
    Some(sentry::start_transaction(ctx).into())
}

pub fn finish_transaction(tx: Option<sentry::TransactionOrSpan>, status: sentry::protocol::SpanStatus) {
    if let Some(tx) = tx { tx.set_status(status); tx.finish(); }
}

fn redact(s: &str) -> String { backend::redact_diagnostic(s) }

fn redact_value(v: &mut SentryValue) {
    match v {
        SentryValue::String(s) => *s = redact(s),
        SentryValue::Array(a) => a.iter_mut().for_each(redact_value),
        SentryValue::Object(o) => o.values_mut().for_each(redact_value),
        _ => {}
    }
}

/// Field-by-field redaction (the event id and frame addresses are hex and must survive).
fn scrub(mut e: Event<'static>) -> Event<'static> {
    e.server_name = None;
    e.user = None;
    e.request = None;
    e.message = e.message.map(|m| redact(&m));
    if let Some(ref mut l) = e.logentry {
        l.message = redact(&l.message);
        l.params.iter_mut().for_each(redact_value);
    }
    e.extra.values_mut().for_each(redact_value);
    for b in e.breadcrumbs.values.iter_mut() {
        b.message = b.message.as_deref().map(redact);
        b.data.clear();
    }
    let scrub_frames = |st: &mut sentry::protocol::Stacktrace| {
        for f in st.frames.iter_mut() {
            f.abs_path = f.abs_path.as_deref().map(redact);
            f.filename = f.filename.as_deref().map(redact);
            f.package = f.package.as_deref().map(redact);
            f.vars.clear();
        }
    };
    for ex in e.exception.values.iter_mut() {
        ex.value = ex.value.as_deref().map(redact);
        if let Some(ref mut st) = ex.stacktrace { scrub_frames(st); }
    }
    for t in e.threads.values.iter_mut() {
        if let Some(ref mut st) = t.stacktrace { scrub_frames(st); }
    }
    // Loaded-library paths (`/home/<user>/…/libveylo_bridge.so`): Sentry matches images by debug
    // id, so the path can be redacted without losing symbolication.
    for img in e.debug_meta.to_mut().images.iter_mut() {
        if let sentry::protocol::DebugImage::Symbolic(ref mut i) = img { i.name = redact(&i.name); }
    }
    e
}

fn due(key: &str) -> bool {
    let mut g = LAST_SENT.lock().unwrap_or_else(|p| p.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    match map.get(key) {
        Some(at) if now.duration_since(*at) < OP_REPORT_EVERY => false,
        _ => { map.insert(key.to_owned(), now); true }
    }
}

fn op_event(op: &str, level: Level, message: String, elapsed: Duration, kind: &str) -> Event<'static> {
    let mut e = Event { level, message: Some(message), ..Default::default() };
    e.tags.insert("op".into(), op.to_owned());
    e.tags.insert("kind".into(), kind.to_owned());
    e.extra.insert("elapsed_ms".into(), SentryValue::from(elapsed.as_millis() as u64));
    // Group by op + kind, not by the (redacted, still variable) error text.
    e.fingerprint = vec![kind.to_owned().into(), op.to_owned().into()].into();
    e
}

/// A bridge op returned an error: always logged locally (redacted), sent at most every 10 min per op.
pub fn op_failed(op: &str, elapsed: Duration, err: &anyhow::Error) {
    let clean = redact(&format!("{err:#}"));
    backend::record_diag_line(&format!("bridge op {op} failed after {}ms: {clean}", elapsed.as_millis()));
    sentry::add_breadcrumb(sentry::Breadcrumb {
        category: Some("bridge".into()),
        message: Some(format!("{op} failed: {clean}")),
        level: Level::Warning,
        ..Default::default()
    });
    if sending() { sentry::logger_warn!(op = op, elapsed_ms = elapsed.as_millis() as u64, "bridge op failed: {}", clean.clone()); }
    if sending() && due(&format!("err:{op}")) {
        sentry::capture_event(op_event(op, Level::Warning, format!("{op}: {clean}"), elapsed, "op-error"));
    }
}

/// A bridge op panicked: the panic itself was already captured by Sentry's panic hook (with its
/// backtrace); this records which op it was so the Dart side can show a real error.
pub fn op_panicked(op: &str, elapsed: Duration) {
    backend::record_diag_line(&format!("bridge op {op} panicked after {}ms", elapsed.as_millis()));
    if sending() { sentry::logger_fatal!(op = op, "bridge op panicked"); }
    if sending() && due(&format!("panic:{op}")) {
        sentry::capture_event(op_event(op, Level::Fatal, format!("{op} panicked"), elapsed, "op-panic"));
    }
}

/// Successful ops leave a breadcrumb only when slow, so a later report shows what was dragging.
pub fn op_slow(op: &str, elapsed: Duration) {
    if elapsed >= Duration::from_secs(4) {
        backend::record_diag_line(&format!("bridge op {op} slow: {}ms", elapsed.as_millis()));
        sentry::add_breadcrumb(sentry::Breadcrumb {
            category: Some("bridge".into()),
            message: Some(format!("{op} took {}ms", elapsed.as_millis())),
            level: Level::Info,
            ..Default::default()
        });
        if sending() { sentry::logger_info!(op = op, elapsed_ms = elapsed.as_millis() as u64, "bridge op slow"); }
    }
}

/// One source started playing (`report_playback` op): time to its first picture, as a log line
/// Sentry can chart per platform. Codec and resolution come from a fixed vocabulary; anything
/// else is dropped, so no title, file name or address can ride along.
pub fn playback_started(first_frame_ms: u64, codec: &str, resolution: &str, switches: u64, resumed: bool) {
    if !sending() || first_frame_ms == 0 { return; }
    let codec = match codec { "av1" | "hevc" | "avc" | "vp9" => codec, _ => "unknown" };
    let resolution = match resolution { "4K" | "1440p" | "1080p" | "720p" | "SD" => resolution, _ => "unknown" };
    sentry::logger_info!(
        first_frame_ms = first_frame_ms.min(600_000),
        codec = codec,
        resolution = resolution,
        switches = switches.min(10),
        resumed = resumed,
        platform = std::env::consts::OS,
        "playback started"
    );
}

/// A Dart/Flutter error forwarded by the UI (`report_error` op).
pub fn dart_error(source: &str, error: &str, stack: &str, fatal: bool) {
    let clean = redact(error);
    backend::record_diag_line(&format!("dart {source}: {clean}"));
    if !sending() { return; }
    sentry::logger_error!(source = source, "dart error: {}", clean.clone());
    let first_line = clean.lines().next().unwrap_or("").chars().take(160).collect::<String>();
    if !due(&format!("dart:{source}:{first_line}")) { return; }
    let mut e = Event {
        level: if fatal { Level::Fatal } else { Level::Error },
        message: Some(clean.clone()),
        platform: "dart".into(),
        ..Default::default()
    };
    e.tags.insert("kind".into(), "dart".into());
    e.tags.insert("source".into(), source.to_owned());
    // Dart stack traces are kept as text (redacted, trimmed): they name files and lines, not data.
    let stack = redact(&stack.lines().take(60).collect::<Vec<_>>().join("\n"));
    if !stack.is_empty() { e.extra.insert("dart_stack".into(), SentryValue::from(stack)); }
    e.fingerprint = vec!["dart".into(), source.to_owned().into(), first_line.into()].into();
    sentry::capture_event(e);
}

/// Flush queued reports before the process exits.
pub fn flush() {
    if let Some(client) = sentry::Hub::current().client() { client.flush(Some(Duration::from_secs(2))); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_strips_urls_keys_and_host_but_keeps_ids() {
        let mut e = Event { message: Some("GET https://addon.example/abc123/manifest.json?apikey=SECRET failed".into()), ..Default::default() };
        e.server_name = Some("my-laptop".into());
        e.extra.insert("x".into(), SentryValue::from("token=hunter2 at /home/alice/x"));
        e.debug_meta = std::borrow::Cow::Owned(sentry::protocol::DebugMeta {
            images: vec![sentry::protocol::DebugImage::Symbolic(sentry::protocol::SymbolicDebugImage {
                name: "/home/alice/app/lib/libveylo_bridge.so".into(),
                arch: None, image_addr: 0.into(), image_size: 0, image_vmaddr: 0.into(),
                id: Default::default(), code_id: None, debug_file: None,
            })],
            ..Default::default()
        });
        let id = e.event_id;
        let out = scrub(e);
        let msg = out.message.unwrap();
        assert!(!msg.contains("addon.example") && !msg.contains("SECRET"), "{msg}");
        assert!(out.server_name.is_none());
        let extra = out.extra["x"].as_str().unwrap().to_owned();
        assert!(!extra.contains("hunter2") && !extra.contains("alice"), "{extra}");
        assert_eq!(out.event_id, id);
        let sentry::protocol::DebugImage::Symbolic(ref img) = out.debug_meta.images[0] else { panic!() };
        assert!(!img.name.contains("alice"), "{}", img.name);
    }

    struct Collect(Mutex<Vec<sentry::Envelope>>);
    impl sentry::Transport for Collect {
        fn send_envelope(&self, envelope: sentry::Envelope) { self.0.lock().unwrap().push(envelope); }
    }

    fn hostname() -> Option<String> {
        #[cfg(unix)]
        {
            let mut buf = [0u8; 256];
            // SAFETY: the buffer is valid for its length; gethostname NUL-terminates within it.
            if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 { return None; }
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            String::from_utf8(buf[..end].to_vec()).ok()
        }
        #[cfg(not(unix))]
        { std::env::var("COMPUTERNAME").ok() }
    }

    /// What really leaves the device: the envelopes of a log line, a transaction and an event,
    /// through the same options (and default integrations) as `init`. Needs forced reports, so a
    /// debug or `ci-reports` build (flutter-backend.yml tests the release build with the feature).
    #[test]
    #[cfg(any(debug_assertions, feature = "ci-reports"))]
    fn envelopes_never_carry_the_hostname() {
        assert!(force_reports(), "debug builds can force reports");
        let transport = Arc::new(Collect(Mutex::new(Vec::new())));
        let mut options = sentry::apply_defaults(client_options());
        options.dsn = Some("https://public@sentry.invalid/1".parse().unwrap());
        // Release builds sample 10% of transactions: this test needs every kind of envelope.
        options = options.traces_sample_rate(1.0);
        let sink = transport.clone();
        options.transport = Some(Arc::new(move |_: &sentry::ClientOptions| sink.clone() as Arc<dyn sentry::Transport>));
        let client = Arc::new(sentry::Client::from(options));
        let hub = Arc::new(sentry::Hub::new(Some(client.clone()), Arc::new(sentry::Scope::default())));
        sentry::Hub::run(hub, || {
            sentry::logger_warn!(op = "test", "bridge op failed: {}", "nothing");
            let tx = sentry::start_transaction(sentry::TransactionContext::new("bridge.test", "bridge.op"));
            tx.finish();
            sentry::capture_message("test event", Level::Warning);
        });
        assert!(client.flush(Some(Duration::from_secs(5))));
        let envelopes = std::mem::take(&mut *transport.0.lock().unwrap());
        let mut kinds = Vec::new();
        let mut raw = Vec::new();
        for env in &envelopes {
            for item in env.items() {
                match item {
                    sentry::protocol::EnvelopeItem::Transaction(t) => {
                        kinds.push("transaction");
                        assert_eq!(t.server_name.as_deref(), Some("veylo"));
                    }
                    sentry::protocol::EnvelopeItem::Event(e) => {
                        kinds.push("event");
                        assert!(e.server_name.is_none());
                    }
                    sentry::protocol::EnvelopeItem::ItemContainer(sentry::protocol::ItemContainer::Logs(logs)) => {
                        kinds.push("log");
                        // The SDK may re-add `server.address` after `before_send_log`; it then carries the fixed
                        // `server_name`, never the machine's name.
                        for l in logs {
                            if let Some(v) = l.attributes.get("server.address") {
                                assert_eq!(v.0, serde_json::Value::from("veylo"), "{:?}", l.attributes);
                            }
                        }
                    }
                    _ => {}
                }
            }
            env.to_writer(&mut raw).unwrap();
        }
        for k in ["log", "transaction", "event"] { assert!(kinds.contains(&k), "no {k} envelope in {kinds:?}"); }
        let raw = String::from_utf8_lossy(&raw);
        if let Some(host) = hostname().filter(|h| h.len() >= 3 && h != "veylo") {
            assert!(!raw.contains(&host), "the hostname reached an envelope");
        }
    }

    #[test]
    fn op_reports_are_rate_limited() {
        assert!(due("test:op"));
        assert!(!due("test:op"));
        assert!(due("test:other"));
    }
}
