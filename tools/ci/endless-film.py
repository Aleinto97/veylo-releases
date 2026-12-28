"""A film that never ends, for the walk through the app (ui-walk.sh): 60 MB come at once, the rest as
slowly as on a bad line. Writes the list of queued downloads Veylo starts with, so that it fetches it.

  python3 endless-film.py <store>/downloads-queue.json
"""

import http.server
import json
import sys
import time

SIZE = 3 * 1024**3
AT_ONCE = 60 * 1024**2
PIECE = bytes(range(256)) * 256


class Film(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "video/x-matroska")
        self.send_header("Content-Length", str(SIZE))
        self.end_headers()
        sent = 0
        try:
            # (As a Matroska file begins, so that it is taken for a film.)
            self.wfile.write(b"\x1a\x45\xdf\xa3" + PIECE[4:])
            while sent < SIZE:
                self.wfile.write(PIECE)
                sent += len(PIECE)
                if sent > AT_ONCE:
                    time.sleep(0.1)
        except OSError:
            print("the app has let go", flush=True)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Film)
film = {
    "media": {
        "id": "tt0000001",
        "type": "movie",
        "name": "A film for the walk",
        "releaseInfo": "2020",
        "addon_url": "https://v3-cinemeta.strem.io/manifest.json",
    },
    "video_id": "tt0000001",
    "title": "A film for the walk",
    "subtitle": "",
    "url": f"http://127.0.0.1:{server.server_port}/film.mkv",
    "headers": [],
    "filename": "film.mkv",
    "least": 0,
    "failed": None,
}
with open(sys.argv[1], "w", encoding="utf-8") as queue:
    json.dump([film], queue)
server.serve_forever()
