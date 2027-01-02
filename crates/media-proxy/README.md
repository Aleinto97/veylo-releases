# Link checks

`rustmedia_media_proxy::MediaProxy` checks that a source really delivers a film before Play opens
it. The player opens the link itself; no video passes through this crate.

`probe(url, headers)` asks for how the file begins (32 KB) and answers with
`{ok, status, bytes, debrid_status, playlist, resolved_url, retry_after_ms}` and that beginning, which
says what is in the film without another request. Error pages, debrid status clips ("downloading",
"failed") and files too small to be a film are not `ok`. Its connections are in common with the
player's (`ClientBuilder::in_common`): the one a link was checked over is there when it plays.

The rules every link and every redirect is held to:

- http or https. A redirect goes wherever the player would follow it (`veylo_http::may_lead`): to
  plain http as well, but not from the internet into the home network or to this machine.
- At most eight redirects. On another host only headers without a credential are sent
  (`is_public_header`: `Referer`, `User-Agent` and the like).
- Configured headers must be well formed; `Host`, `Range` and the connection's own are left out
  (`is_request_header`).
- An error never carries the link: it may hold an account token.

`record_bandwidth_sample` and `estimated_mbps` keep a rolling estimate of the connection's speed.
