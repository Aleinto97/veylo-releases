#!/usr/bin/env python3
"""Fail if a tracked file holds something private (.github/workflows/ci.yml, job `lint`).

Looks in every file git tracks (or, with --untracked, also in files not yet added) for:
  - a home folder path        /home/<name>/, /Users/<name>/, C:\\Users\\<name>\\
  - a private network address 10/8, 172.16/12, 192.168/16, 100.64/10 (CGNAT, tailnets), fdxx: IPv6
  - an e-mail address that is not a no-reply one
  - something shaped like a key  Google/Firebase API keys, GitHub/Slack/AWS/OpenAI-style tokens,
                                 private key blocks, Sentry DSNs, debrid keys in add-on URLs,
                                 assignments like api_key = "<long value>"
What it found is printed with the value masked, so the CI log never repeats a secret.

Exceptions live in tools/ci/privacy-allow.txt: one `<path glob> <regex>` per line; a finding is
allowed when its file matches the glob and the regex matches the found text.

  tools/ci/privacy-gate.py [--untracked] [paths...]
"""
import fnmatch
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ALLOW_FILE = ROOT / "tools/ci/privacy-allow.txt"
MAX_BYTES = 4 * 1024 * 1024

# Placeholder names that are not anyone's home folder.
GENERIC_USERS = (r"(?:runner|runneradmin|user|username|you|me|example|ubuntu|linuxbrew|vscode|root|admin|USER|USERNAME"
    r"|alice|Alice|bob|Bob|carol|Carol|someone|jane|john|name|a|x|"
    r"<[^>/]+>|\$[A-Za-z_{][^/]*|%[A-Za-z_]+%|\*|\.\.\.)")

CHECKS = [
    ("home folder path",
     re.compile(r"(?<![A-Za-z0-9_.-])/(?:home|Users)/(?!" + GENERIC_USERS + r"(?:/|\b))[A-Za-z0-9._-]+/")),
    ("home folder path",
     re.compile(r"[A-Za-z]:\\\\?Users\\\\?(?!" + GENERIC_USERS + r"\\)[A-Za-z0-9._ -]+\\", re.I)),
    ("private network address",
     re.compile(r"(?<![\d.])(?:10\.\d{1,3}|192\.168|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\.\d{1,3}\.\d{1,3}(?![\d.]*\d)(?!\.\d)")),
    ("private network address",
     re.compile(r"(?<![0-9A-Za-z:])fd[0-9a-f]{2}:[0-9a-f]{1,4}:[0-9a-f]{1,4}:[0-9a-f:]+", re.I)),
    ("e-mail address",
     # Not the user-info part of a URL (scheme://user@host, user:pass@host): the redaction tests
     # are full of those, and a real credential in a URL is caught by the key checks below.
     re.compile(r"(?<![A-Za-z0-9._%+:/-])[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b")),
    ("Google/Firebase API key", re.compile(r"AIza[0-9A-Za-z_-]{35}")),
    ("GitHub token", re.compile(r"\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})")),
    ("Slack token", re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}")),
    ("AWS access key", re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("API secret key", re.compile(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{24,}")),
    ("private key block", re.compile(r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----")),
    ("Sentry DSN", re.compile(r"https://[0-9a-f]{32}@[a-z0-9.-]*sentry\.io/\d+", re.I)),
    ("debrid key in an add-on URL",
     re.compile(r"\b(?:realdebrid|alldebrid|premiumize|debridlink|torbox|easydebrid|offcloud|putio)[=|%7C:]+[A-Za-z0-9]{16,}", re.I)),
    ("configured add-on URL",
     re.compile(r"https?://[^\s\"'/]+/[A-Za-z0-9_%=-]{40,}/manifest\.json")),
    ("secret assignment",
     re.compile(r"(?i)\b(?:api[_-]?key|apikey|secret|token|password|passwd)\b[\"']?\s*[:=]\s*[\"']([A-Za-z0-9_\-+/=.]{20,})[\"']")),
]

# E-mail addresses anyone may publish.
EMAIL_OK = re.compile(
    r"(?i)^(?:no-?reply@|.*@users\.noreply\.github\.com$|.*@example\.(?:com|org|net)$|git@github\.com$"
    r"|.*@(?:localhost|test|invalid)$|noreply@anthropic\.com$)")
# Values that look like assignments of secrets but are references or placeholders.
ASSIGN_OK = re.compile(r"(?i)secrets\.|__[A-Z0-9_]+__|\$\{|\$[A-Z_]|<[^>]+>|x{6,}|placeholder|example|redacted|changeme|your[_-]")


def load_allow():
    rules = []
    if ALLOW_FILE.exists():
        for n, line in enumerate(ALLOW_FILE.read_text(encoding="utf-8").splitlines(), 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            glob, _, rx = line.partition(" ")
            if not rx.strip():
                sys.exit(f"{ALLOW_FILE}:{n}: expected '<path glob> <regex>'")
            rules.append((glob, re.compile(rx.strip())))
    return rules


def files(untracked, paths):
    if paths:
        return [Path(p) for p in paths]
    args = ["git", "-C", str(ROOT), "ls-files", "-z", "--cached"]
    if untracked:
        args += ["--others", "--exclude-standard"]
    out = subprocess.run(args, check=True, capture_output=True).stdout
    return [Path(p) for p in sorted(set(out.decode("utf-8", "surrogateescape").split("\0"))) if p]


def mask(text):
    if len(text) <= 8:
        return text[:2] + "…"
    return text[:4] + "…" + f"({len(text)} chars)"


def main():
    argv = sys.argv[1:]
    untracked = "--untracked" in argv
    paths = [a for a in argv if a != "--untracked"]
    allow = load_allow()
    findings = []
    scanned = 0
    for rel in files(untracked, paths):
        path = rel if rel.is_absolute() else ROOT / rel
        if not path.is_file() or path.is_symlink():
            continue
        try:
            data = path.read_bytes()[:MAX_BYTES]
        except OSError:
            continue
        if b"\0" in data[:8192]:
            continue  # binary
        text = data.decode("utf-8", "replace")
        scanned += 1
        relp = rel.as_posix()
        for n, line in enumerate(text.splitlines(), 1):
            for kind, rx in CHECKS:
                for m in rx.finditer(line):
                    found = m.group(1) if kind == "secret assignment" else m.group(0)
                    if kind == "e-mail address" and EMAIL_OK.match(found):
                        continue
                    if kind == "secret assignment" and ASSIGN_OK.search(m.group(0)):
                        continue
                    if any(fnmatch.fnmatch(relp, g) and r.search(found) for g, r in allow):
                        continue
                    findings.append((relp, n, kind, found))
    for relp, n, kind, found in findings:
        print(f"::error file={relp},line={n}::{kind}: {mask(found)}")
    print(f"Privacy gate: {scanned} files scanned, {len(findings)} finding(s).")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
