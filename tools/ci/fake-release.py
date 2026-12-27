#!/usr/bin/env python3
"""A local stand-in for GitHub's "latest release" API, for the updater's end-to-end test.

  fake-release.py --tag v0.15.1 [--repo Aleinto97/veylo-releases] <asset file>...

The list of checksums is signed with a key made for this run, printed as `key=<base64>`: Veylo takes
it from VEYLO_UPDATE_KEY, and only together with a feed on this machine.

Serves on 127.0.0.1 (a free port, printed as `port=<n>`, after the key):
  GET /repos/<repo>/releases/latest  the release JSON in GitHub's shape: tag_name, draft,
                                     prerelease, assets[] with name, size, browser_download_url
                                     and digest "sha256:<hex>"
  GET /download/<name>               an asset;  GET /download/SHA256SUMS.txt  their checksums
                                     (a `Range: bytes=<n>-` is answered, as GitHub does)
Everything is loopback; nothing leaves the machine.
"""
import argparse
import hashlib
import http.server
import json
import re
import subprocess
import sys
import tempfile
import threading
from pathlib import Path


def sign(text):
    """The signature of `text` (as tools/release.sh makes it) and the public key it was made with."""
    with tempfile.TemporaryDirectory() as folder:
        key, listed = Path(folder, "key"), Path(folder, "SHA256SUMS.txt")
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", key], check=True)
        listed.write_bytes(text)
        subprocess.run(["ssh-keygen", "-q", "-Y", "sign", "-f", key, "-n", "veylo-release", listed], check=True)
        return Path(f"{listed}.sig").read_bytes(), key.with_suffix(".pub").read_text().split()[1]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tag", required=True)
    ap.add_argument("--repo", default="Aleinto97/veylo-releases")
    ap.add_argument("assets", nargs="+")
    args = ap.parse_args()
    files = {Path(a).name: Path(a).read_bytes() for a in args.assets}
    sums = f"# Veylo {args.tag.lstrip('v')}\n"
    sums += "".join(f"{hashlib.sha256(b).hexdigest()}  {n}\n" for n, b in sorted(files.items()))
    files["SHA256SUMS.txt"] = sums.encode()
    files["SHA256SUMS.txt.sig"], key = sign(sums.encode())

    class Handler(http.server.BaseHTTPRequestHandler):
        def send(self, code, body, kind):
            first = re.fullmatch(r"bytes=(\d+)-", self.headers.get("Range", ""))
            if code == 200 and first and int(first[1]) < len(body):
                at, whole = int(first[1]), len(body)
                code, body = 206, body[at:]
            self.send_response(code)
            if code == 206:
                self.send_header("Content-Range", f"bytes {at}-{whole - 1}/{whole}")
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            base = f"http://127.0.0.1:{self.server.server_port}"
            if self.path.split("?")[0] == f"/repos/{args.repo}/releases/latest":
                release = {
                    "tag_name": args.tag, "name": args.tag, "draft": False, "prerelease": False,
                    "html_url": f"{base}/releases/{args.tag}",
                    "assets": [{"name": n, "size": len(b), "browser_download_url": f"{base}/download/{n}",
                                "digest": "sha256:" + hashlib.sha256(b).hexdigest()}
                               for n, b in files.items()],
                }
                self.send(200, json.dumps(release).encode(), "application/json")
            elif self.path.startswith("/download/") and self.path[10:] in files:
                self.send(200, files[self.path[10:]], "application/octet-stream")
            else:
                self.send(404, b"not found", "text/plain")

        def log_message(self, fmt, *a):
            sys.stderr.write("fake-release: " + fmt % a + "\n")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    print(f"key={key}\nport={server.server_port}", flush=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    sys.exit(main())
