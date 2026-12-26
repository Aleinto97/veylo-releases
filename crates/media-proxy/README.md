# Link checks

`rustmedia_media_proxy::MediaProxy` checks that a source really delivers a film before Play opens
it. The player opens the link itself; no video passes through this crate.

`probe(url, headers, allow_http)` asks for one byte of the file and answers with
`{ok, status, bytes, debrid_status, playlist, resolved_url, retry_after_ms}`. Error pages, debrid
status clips ("downloading", "failed") and files too small to be a film are not `ok`.

The rules every link and every redirect is held to:

- https, or plain http when `allow_http` says so (or the link is on this machine). A redirect never
  goes from https to http, nor from another host to this machine.
- No user name or password in the link, and no spelling that hides one.
- At most eight redirects. On another host only headers without a credential are sent
  (`is_public_header`: `Referer`, `User-Agent` and the like).
- Configured headers must be well formed; `Host`, `Range` and the connection's own are left out
  (`is_request_header`).
- An error never carries the link: it may hold an account token.

`record_bandwidth_sample` and `estimated_mbps` keep a rolling estimate of the connection's speed.
