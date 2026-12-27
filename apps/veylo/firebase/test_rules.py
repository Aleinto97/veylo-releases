#!/usr/bin/env python3
"""What firestore.rules allow, asked of the service that enforces them, before they are published.

  VEYLO_FIREBASE_PROJECT=<project> python3 test_rules.py

Nothing is published and no document is touched: the rules and these cases go to the Firebase Rules
API (projects.test), which answers for each. It takes the token the Firebase CLI is signed in with
(run any `firebase` command first, which renews it), or RULES_TOKEN.
"""
import datetime
import json
import os
from pathlib import Path
import sys
import urllib.request

DOCS = "/databases/(default)/documents"
NOW = 1_800_000_000
HERE = Path(__file__).resolve().parent


def stamp(at):
    return datetime.datetime.fromtimestamp(at, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def who(uid="me", signed_in=NOW - 60, provider="password"):
    return {"uid": uid, "token": {"auth_time": signed_in, "firebase": {"sign_in_provider": provider}}}


def case(expect, auth, method, path, data=None, there=None, ended_before=None):
    """`there`: the document as it is; `ended_before`: sign-ins older than this were ended."""
    request = {"auth": auth, "path": DOCS + path, "method": method, "time": stamp(NOW)}
    if data is not None:
        request["resource"] = {"data": data}
    uid = auth["uid"] if auth else "nobody"
    access = [{"exactValue": f"{DOCS}/users/{uid}/config/access"}]
    mocks = [{"function": "exists", "args": access, "result": {"value": ended_before is not None}}]
    if ended_before is not None:
        held = {"data": {"valid_after": ended_before}}
        mocks.append({"function": "get", "args": access, "result": {"value": held}})
    out = {"expectation": expect, "request": request, "functionMocks": mocks}
    if there is not None:
        out["resource"] = {"data": there}
    return out


def cases():
    item, keys = "/users/me/items/a", "/users/me/config/keys"
    access = "/users/me/config/access"
    sealed = {"sealed": "x" * 100, "v": 3, "synced": stamp(NOW)}
    report = {"kind": "crash", "os": "linux", "arch": "x86_64", "version": "0.26.0", "device": "",
              "screen": "", "summary": "s", "details": "", "created": NOW, "synced": stamp(NOW)}
    passing = who("passing", NOW, "anonymous")
    own_report = f"/diagnostics/{9_999_999_999_999 - NOW}-passing"
    asked = {"asker": "tv", "created": stamp(NOW - 60)}
    answered = {**asked, "sealed": "x"}
    ended = NOW - 60
    return {
        "an account reads its own": case("ALLOW", who(), "get", item),
        "and writes it": case("ALLOW", who(), "create", item, sealed),
        "and its settings": case("ALLOW", who(), "update", keys, {**sealed, "updated": 5, "device": "TV"}, sealed),
        "not another's": case("DENY", who("other"), "get", item),
        "a passing account has none": case("DENY", who(provider="anonymous"), "get", item),
        "nor has nobody": case("DENY", None, "get", item),
        # Sign out everywhere else.
        "a sign-in of the last hour ends the others": case("ALLOW", who(), "create", access, {"valid_after": NOW - 60}),
        "an old one does not": case("DENY", who(signed_in=NOW - 7200), "create", access, {"valid_after": NOW - 7200}),
        "nor one newer than itself": case("DENY", who(), "create", access, {"valid_after": NOW}),
        "an older sign-in is over": case("DENY", who(signed_in=ended - 1), "get", item, ended_before=ended),
        "in writing too": case("DENY", who(signed_in=ended - 1), "create", item, sealed, ended_before=ended),
        "and so are its settings": case("DENY", who(signed_in=ended - 1), "get", keys, ended_before=ended),
        "it may read why": case("ALLOW", who(signed_in=ended - 1), "get", access, ended_before=ended),
        "but take nothing back": case("DENY", who(signed_in=ended - 1), "delete", access, ended_before=ended),
        "the one it was asked on goes on": case("ALLOW", who(signed_in=ended), "get", item, ended_before=ended),
        "and so do later ones": case("ALLOW", who(signed_in=ended + 5), "create", item, sealed, ended_before=ended),
        "an ended sign-in lets nobody in": case("DENY", who(signed_in=ended - 1), "update", "/links/a", answered, asked, ended),
        "a live one does": case("ALLOW", who(), "update", "/links/a", answered, asked),
        # Sizes.
        "a row has its bounds": case("DENY", who(), "create", item, {**sealed, "sealed": "x" * 262_145}),
        "in its old form too": case("DENY", who(), "create", item, {"data": "x" * 262_145}),
        # Reports.
        "a passing account writes its one report": case("ALLOW", passing, "create", own_report, report),
        "and no other": case("DENY", passing, "create", "/diagnostics/another", report),
        "which nobody reads": case("DENY", who(), "get", own_report, there=report),
    }


def token():
    if os.environ.get("RULES_TOKEN"):
        return os.environ["RULES_TOKEN"]
    kept = Path.home() / ".config/configstore/firebase-tools.json"
    return json.loads(kept.read_text())["tokens"]["access_token"]


def main():
    project = os.environ["VEYLO_FIREBASE_PROJECT"]
    wanted = cases()
    rules = (HERE / "firestore.rules").read_text()
    body = {"source": {"files": [{"name": "firestore.rules", "content": rules}]},
            "testSuite": {"testCases": list(wanted.values())}}
    ask = urllib.request.Request(
        f"https://firebaserules.googleapis.com/v1/projects/{project}:test",
        data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {token()}", "Content-Type": "application/json"})
    with urllib.request.urlopen(ask, timeout=60) as answer:
        said = json.load(answer)
    for issue in said.get("issues", []):
        print("rules:", issue.get("severity"), issue.get("description"), issue.get("sourcePosition", {}).get("line"))
    results = said.get("testResults", [])
    bad = 0
    for name, result in zip(wanted, results):
        if result.get("state") != "SUCCESS":
            bad += 1
            print("not so:", name, result.get("debugMessages", ""), result.get("errorPosition", ""))
    if bad or len(results) != len(wanted):
        sys.exit(f"{bad} of {len(wanted)} cases fail ({len(results)} answered)")
    print(f"{len(wanted)} cases hold")


if __name__ == "__main__":
    main()
