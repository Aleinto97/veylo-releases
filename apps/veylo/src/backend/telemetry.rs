//! Diagnostics to Firebase, strictly opt-in (off by default in Settings): crashes
//! (`last-panic.txt`), a film or trailer that would not play (a fixed code, nothing else) and
//! finding something to play taking long. Always redacted: never URLs, API
//! keys, tokens, emails, hostnames, home paths or what was watched.
//!
//! Signed-in devices write to `users/{uid}/diagnostics/{id}`. Signed-out devices submit
//! create-only anonymous reports to `diagnostics/{id}`.
use super::*;

/// Canonical platform tag so issues can be triaged cleanly per OS (including Android TV).
pub fn platform_tag() -> String {
    if cfg!(target_os = "android") {
        if crate::is_tv() {
            "android-tv".into()
        } else {
            "android".into()
        }
    } else if cfg!(feature = "webos") {
        "webos-tv".into()
    } else {
        std::env::consts::OS.to_owned()
    }
}

static SENT_KEYS: Mutex<Option<HashSet<String>>> = Mutex::new(None);
const MAX_AUTO_REPORTS_PER_SESSION: usize = 15;

fn should_send_auto(kind: &str, summary: &str) -> bool {
    let Ok(mut guard) = SENT_KEYS.lock() else {
        return false;
    };
    let set = guard.get_or_insert_with(HashSet::new);
    if set.len() >= MAX_AUTO_REPORTS_PER_SESSION {
        return false;
    }
    let key = format!("{kind}|{}", summary.chars().take(120).collect::<String>());
    set.insert(key)
}

fn sanitize_text(text: &str, max_chars: usize) -> String {
    let mut clean = redact_diagnostic(text);
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            clean = clean.replace(&home, "~");
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.is_empty() {
            clean = clean.replace(&profile, "~");
        }
    }
    clean.chars().take(max_chars).collect()
}

fn build_fields(kind: &str, summary: &str, details: &str, created: i64) -> Value {
    let (screen, _) = crate::display::summary(crate::display::screen());
    let generic_device = format!("{} ({})", platform_tag(), std::env::consts::ARCH);
    json!({
        "kind": {"stringValue": sanitize_text(kind, 40)},
        "os": {"stringValue": platform_tag()},
        "arch": {"stringValue": std::env::consts::ARCH},
        "version": {"stringValue": env!("CARGO_PKG_VERSION")},
        "device": {"stringValue": generic_device},
        "screen": {"stringValue": sanitize_text(&screen, 80)},
        "summary": {"stringValue": sanitize_text(summary, 360)},
        "details": {"stringValue": sanitize_text(details, 7500)},
        "created": {"integerValue": created.to_string()},
    })
}

/// The time turned round, so that Firestore's default ascending listDocuments?pageSize=100 always
/// returns the 100 newest reports instead of getting stuck on the 100 oldest.
fn report_id(at: i64, name: &str) -> String {
    let inv_ts = (9_999_999_999_999i64 - at).max(0);
    format!("{inv_ts:013}-{name}")
}
/// The one report a passing account may write (`firestore.rules` works out the same name).
fn passing_report_id(signed_in: i64, uid: &str) -> String {
    report_id(signed_in, uid)
}

async fn upload_fields(fields: Value) -> Result<()> {
    let Some(base) = account::documents_pub() else {
        return Ok(());
    };
    let doc_id = report_id(now_secs(), &account::random_id_pub(6));
    if let Ok((token, uid)) = account::id_token_pub().await {
        let doc_path = format!("{base}/users/{uid}/diagnostics/{doc_id}");
        account::commit_pub(
            &token,
            vec![json!({
                "update": {"name": doc_path, "fields": fields},
                "updateTransforms": [{"fieldPath": "synced", "setToServerValue": "REQUEST_TIME"}],
            })],
        )
        .await?;
        return Ok(());
    }
    // Signed-out fallback: brief anonymous session -> create-only `diagnostics/{id}` -> clean up.
    let anon = account::anon_sign_up_pub().await?;
    let token = s(&anon, "idToken");
    veylo_base::ensure!(!token.is_empty(), "No telemetry session");
    let signed_in = account::signed_in_at(&token).unwrap_or(0);
    let doc_id = passing_report_id(signed_in, &s(&anon, "localId"));
    let doc_path = format!("{base}/diagnostics/{doc_id}");
    let res = account::commit_pub(
        &token,
        vec![json!({
            "update": {"name": doc_path, "fields": fields},
            "updateTransforms": [{"fieldPath": "synced", "setToServerValue": "REQUEST_TIME"}],
            "currentDocument": {"exists": false},
        })],
    )
    .await;
    let _ = account::anon_delete_pub(&token).await;
    res
}

/// Fire-and-forget automatic diagnostic report (respects Settings -> telemetry_enabled,
/// deduplicates per session, and never blocks the UI or player).
pub fn report_issue_bg(kind: &'static str, summary: impl Into<String>, details: impl Into<String>) {
    if !telemetry_enabled() || !accounts_available() {
        return;
    }
    let summary = summary.into();
    if summary.trim().is_empty() || !should_send_auto(kind, &summary) {
        return;
    }
    let details = details.into();
    let Some(runtime) = RUNTIME.get() else { return };
    runtime.spawn(async move {
        let fields = build_fields(kind, &summary, &details, now_secs());
        if let Err(e) = upload_fields(fields).await {
            dev_log(&format!("telemetry ({kind}): couldn't send ({e})"));
        } else {
            dev_log(&format!("telemetry ({kind}): reported"));
        }
    });
}

/// Tell that a film or a trailer would not play: `code` alone, the fixed word for the coarse
/// reason. It is `&'static str` so that no title, link or message of the player can get in. Each
/// one goes once per session.
pub fn report_playback_failure(code: &'static str) {
    report_issue_bg("playback", playback_failure(code), "");
}

fn playback_failure(code: &'static str) -> String {
    format!("Playback failed: {code}")
}

static PANIC_UPLOAD_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Upload an un-sent crash backtrace from a previous run (`last-panic.txt`) once on launch.
pub fn upload_pending_panic() {
    if !telemetry_enabled() || !accounts_available() {
        return;
    }
    if PANIC_UPLOAD_STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let path = backend().data_dir.join("last-panic.txt");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    let first = text
        .lines()
        .next()
        .unwrap_or("Application panic")
        .to_owned();
    let summary = format!("Crash: {first}");
    if !should_send_auto("crash", &summary) {
        return;
    }
    let sent_path = backend().data_dir.join("last-panic-sent.txt");
    let Some(runtime) = RUNTIME.get() else { return };
    runtime.spawn(async move {
        let fields = build_fields("crash", &summary, &text, now_secs());
        match upload_fields(fields).await {
            Ok(()) => {
                // Only archive after upload succeeds so an offline launch retries next time.
                let _ = std::fs::rename(&path, &sent_path);
                dev_log("telemetry (crash): reported");
            }
            Err(e) => {
                dev_log(&format!("telemetry (crash): couldn't send ({e})"));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passing_account_has_one_report_only() {
        // As the rules spell it: string(9999999999999 - auth_time) + '-' + uid.
        assert_eq!(passing_report_id(1_798_000_000, "Ab1"), "9998201999999-Ab1");
        assert!(
            report_id(1_798_000_001, "x") < report_id(1_798_000_000, "x"),
            "newest first"
        );
    }

    #[test]
    fn telemetry_redacts_links_and_tokens() {
        let s = sanitize_text(
            "Failed at https://real-debrid.com/d/SECRET token=abc123",
            200,
        );
        assert!(!s.contains("SECRET") && !s.contains("abc123"), "{s}");
        assert!(s.contains("[URL]") && s.contains("[REDACTED]"), "{s}");
    }

    /// The whole report of a film that would not play: nothing says which film or from where.
    #[test]
    fn a_playback_failure_tells_only_its_code() {
        let error = "network error: https://host.invalid/The.Film.2020.mkv?key=SECRET timed out";
        let code = crate::playback::classify_error(error).code();
        let fields = build_fields("playback", &playback_failure(code), "", 1);
        assert_eq!(fields["kind"]["stringValue"], "playback");
        assert_eq!(fields["summary"]["stringValue"], "Playback failed: network");
        assert_eq!(fields["details"]["stringValue"], "");
        let all = fields.to_string();
        for private in ["Film", "host.invalid", "SECRET", "mkv", "http"] {
            assert!(!all.contains(private), "{private} in {all}");
        }
    }

    #[test]
    fn auto_telemetry_deduplicates_identical_issues() {
        assert!(should_send_auto("ui_error", "unique-test-bug-alpha"));
        assert!(!should_send_auto("ui_error", "unique-test-bug-alpha"));
        assert!(should_send_auto("performance", "unique-test-bug-alpha"));
    }
}
