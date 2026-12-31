//! What the rules of the account service allow (`apps/veylo/firebase/firestore.rules`), asked of the service that
//! enforces them, before they are published. Nothing is published by it, and no document is touched.

use veylo_base::error::{Context, Result};
use veylo_base::json::{json, Value};
use veylo_base::{dates, ensure};
use veylo_http::Client;

use crate::root;

pub const HOW: &str =
    "what the account service's rules allow, asked of it (VEYLO_FIREBASE_PROJECT; the token is
    RULES_TOKEN's, or that of the Firebase CLI: run any `firebase` command first, which renews it)";

const DOCUMENTS: &str = "/databases/(default)/documents";
/// When all of it is asked.
const NOW: i64 = 1_800_000_000;

fn stamp(at: i64) -> String {
    let (year, month, day) = dates::day_of(at.div_euclid(86_400));
    let clock = at.rem_euclid(86_400);
    let (hour, minute, second) = (clock / 3600, clock / 60 % 60, clock % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}
/// Somebody who signed in then.
fn who(name: &str, signed_in: i64, by: &str) -> Value {
    json!({"uid": name, "token": {"auth_time": signed_in, "firebase": {"sign_in_provider": by}}})
}
/// One question.
struct Case {
    about: &'static str,
    may: bool,
    who: Value,
    method: &'static str,
    path: String,
    /// What is written, what is there, and since when sign-ins count, where older ones were ended.
    writes: Value,
    there: Value,
    ended: Option<i64>,
}
impl Case {
    fn new(about: &'static str, may: bool, who: Value, method: &'static str, path: &str) -> Self {
        Self {
            about,
            may,
            who,
            method,
            path: path.to_owned(),
            writes: Value::Null,
            there: Value::Null,
            ended: None,
        }
    }
    fn writes(self, writes: Value) -> Self {
        Self { writes, ..self }
    }
    fn over(self, there: Value) -> Self {
        Self { there, ..self }
    }
    fn ended(self, before: i64) -> Self {
        Self {
            ended: Some(before),
            ..self
        }
    }
    fn told(&self) -> Value {
        let mut request = json!({
            "auth": self.who,
            "path": format!("{DOCUMENTS}{}", self.path),
            "method": self.method,
            "time": stamp(NOW),
        });
        if !self.writes.is_null() {
            request["resource"] = json!({"data": self.writes});
        }
        let name = self
            .who
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or("nobody");
        let access = json!([{"exactValue": format!("{DOCUMENTS}/users/{name}/config/access")}]);
        let mut others = vec![
            json!({"function": "exists", "args": access, "result": {"value": self.ended.is_some()}}),
        ];
        if let Some(ended) = self.ended {
            let held = json!({"data": {"valid_after": ended}});
            others.push(json!({"function": "get", "args": access, "result": {"value": held}}));
        }
        let mut told = json!({
            "expectation": if self.may { "ALLOW" } else { "DENY" },
            "request": request,
            "functionMocks": others,
        });
        if !self.there.is_null() {
            told["resource"] = json!({"data": self.there});
        }
        told
    }
}
/// The same with more in it.
fn and(value: &Value, more: &Value) -> Value {
    let mut both = value.clone();
    if let (Some(both), Some(more)) = (both.as_object_mut(), more.as_object()) {
        for (name, value) in more.iter() {
            both.insert(name.clone(), value.clone());
        }
    }
    both
}
fn cases() -> Vec<Case> {
    let (item, keys, access) = (
        "/users/me/items/a",
        "/users/me/config/keys",
        "/users/me/config/access",
    );
    let me = || who("me", NOW - 60, "password");
    let since = |at| who("me", at, "password");
    let sealed = json!({"sealed": "x".repeat(100), "v": 3, "synced": stamp(NOW)});
    let long = "x".repeat(262_145);
    let report = json!({
        "kind": "crash", "os": "linux", "arch": "x86_64", "version": "0.26.0", "device": "", "screen": "",
        "summary": "s", "details": "", "created": NOW, "synced": stamp(NOW),
    });
    let passing = || who("passing", NOW, "anonymous");
    let own_report = format!("/diagnostics/{}-passing", 9_999_999_999_999 - NOW);
    let asked = json!({"asker": "tv", "created": stamp(NOW - 60)});
    let answered = and(&asked, &json!({"sealed": "x"}));
    let ended = NOW - 60;
    let after = |at: i64| json!({"valid_after": at});
    vec![
        Case::new("an account reads its own", true, me(), "get", item),
        Case::new("and writes it", true, me(), "create", item).writes(sealed.clone()),
        Case::new("and its settings", true, me(), "update", keys)
            .writes(and(&sealed, &json!({"updated": 5, "device": "TV"})))
            .over(sealed.clone()),
        Case::new(
            "not another's",
            false,
            who("other", NOW - 60, "password"),
            "get",
            item,
        ),
        Case::new(
            "a passing account has none",
            false,
            who("me", NOW - 60, "anonymous"),
            "get",
            item,
        ),
        Case::new("nor has nobody", false, Value::Null, "get", item),
        // Sign out everywhere else.
        Case::new(
            "a sign-in of the last hour ends the others",
            true,
            me(),
            "create",
            access,
        )
        .writes(after(NOW - 60)),
        Case::new(
            "an old one does not",
            false,
            since(NOW - 7200),
            "create",
            access,
        )
        .writes(after(NOW - 7200)),
        Case::new("nor one newer than itself", false, me(), "create", access).writes(after(NOW)),
        Case::new(
            "an older sign-in is over",
            false,
            since(ended - 1),
            "get",
            item,
        )
        .ended(ended),
        Case::new("in writing too", false, since(ended - 1), "create", item)
            .writes(sealed.clone())
            .ended(ended),
        Case::new(
            "and so are its settings",
            false,
            since(ended - 1),
            "get",
            keys,
        )
        .ended(ended),
        Case::new("it may read why", true, since(ended - 1), "get", access).ended(ended),
        Case::new(
            "but take nothing back",
            false,
            since(ended - 1),
            "delete",
            access,
        )
        .ended(ended),
        Case::new(
            "the one it was asked on goes on",
            true,
            since(ended),
            "get",
            item,
        )
        .ended(ended),
        Case::new(
            "and so do later ones",
            true,
            since(ended + 5),
            "create",
            item,
        )
        .writes(sealed.clone())
        .ended(ended),
        Case::new(
            "an ended sign-in lets nobody in",
            false,
            since(ended - 1),
            "update",
            "/links/a",
        )
        .writes(answered.clone())
        .over(asked.clone())
        .ended(ended),
        Case::new("a live one does", true, me(), "update", "/links/a")
            .writes(answered)
            .over(asked),
        // Sizes.
        Case::new("a row has its bounds", false, me(), "create", item)
            .writes(and(&sealed, &json!({"sealed": long}))),
        Case::new("in its old form too", false, me(), "create", item).writes(json!({"data": long})),
        // Reports.
        Case::new(
            "a passing account writes its one report",
            true,
            passing(),
            "create",
            &own_report,
        )
        .writes(report.clone()),
        Case::new(
            "and no other",
            false,
            passing(),
            "create",
            "/diagnostics/another",
        )
        .writes(report.clone()),
        Case::new("which nobody reads", false, me(), "get", &own_report).over(report),
    ]
}

fn token() -> Result<String> {
    if let Some(token) = std::env::var("RULES_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
    {
        return Ok(token);
    }
    let home = std::env::var_os("HOME").context("no home folder")?;
    let kept = std::path::Path::new(&home).join(".config/configstore/firebase-tools.json");
    let kept = std::fs::read(kept).context("the Firebase CLI is not signed in here")?;
    let kept: Value = veylo_base::json::from_slice(&kept)
        .ok()
        .context("what the Firebase CLI keeps cannot be read")?;
    let token = kept.pointer("/tokens/access_token").and_then(Value::as_str);
    token
        .map(str::to_owned)
        .context("the Firebase CLI has no token")
}
pub fn test(_: &[String]) -> Result<()> {
    let project = std::env::var("VEYLO_FIREBASE_PROJECT").context("VEYLO_FIREBASE_PROJECT")?;
    let rules = std::fs::read_to_string(root()?.join("apps/veylo/firebase/firestore.rules"))?;
    let cases = cases();
    let told: Vec<Value> = cases.iter().map(Case::told).collect();
    let body = json!({
        "source": {"files": [{"name": "firestore.rules", "content": rules}]},
        "testSuite": {"testCases": told},
    });
    let url = format!("https://firebaserules.googleapis.com/v1/projects/{project}:test");
    let ask = Client::builder().build().post(url).bearer_auth(token()?);
    let ask = ask
        .header("content-type", "application/json")
        .body(veylo_base::json::to_vec(&body));
    let said = ask.send_here()?.error_for_status()?.bytes()?;
    let said: Value = veylo_base::json::from_slice(&said)
        .ok()
        .context("no answer")?;
    let list = |name: &str| {
        said.get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for issue in list("issues") {
        println!("rules: {}", veylo_base::json::to_string(&issue));
    }
    let results = list("testResults");
    let mut bad = 0;
    for (case, result) in cases.iter().zip(&results) {
        if result.get("state").and_then(Value::as_str) != Some("SUCCESS") {
            bad += 1;
            println!(
                "not so: {} {}",
                case.about,
                veylo_base::json::to_string(result)
            );
        }
    }
    ensure!(
        bad == 0 && results.len() == cases.len(),
        "{bad} of {} are not so ({} were answered)",
        cases.len(),
        results.len()
    );
    println!(
        "{} questions, all of them answered as they should be",
        cases.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_is_told_as_the_service_wants_it() {
        assert_eq!(stamp(NOW), "2027-01-15T08:00:00Z");
        let cases = cases();
        assert_eq!(cases.len(), 23);
        let told = cases[1].told();
        assert_eq!(told["expectation"], "ALLOW");
        assert_eq!(
            told["request"]["path"],
            "/databases/(default)/documents/users/me/items/a"
        );
        assert_eq!(told["request"]["resource"]["data"]["v"], 3);
        assert_eq!(told["functionMocks"].as_array().map(Vec::len), Some(1));
        assert!(told.get("resource").is_none());
        let ended = cases
            .iter()
            .find(|case| case.about == "an ended sign-in lets nobody in")
            .unwrap()
            .told();
        assert_eq!(
            ended["functionMocks"][1]["result"]["value"]["data"]["valid_after"],
            NOW - 60
        );
        assert_eq!(ended["resource"]["data"]["asker"], "tv");
    }
}
