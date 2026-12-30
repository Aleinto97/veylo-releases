//! The cookies that the servers of one film hand out, for its later requests.
//!
//! A link may be good for one request alone and answer it with a cookie, by
//! which the playlists and the segments behind it are then given out (signed
//! cookies of the large delivery networks). They stay with the film they came
//! with: two films share none, and none is written down or logged.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use veylo_base::url::Url;
use veylo_http::header::{HeaderMap, HeaderValue, COOKIE, SET_COOKIE};

/// Most cookies kept, and the longest one taken.
const MOST: usize = 50;
const LONGEST: usize = 4096;

struct Cookie {
    name: String,
    value: String,
    /// The host it came from, or the domain it is for.
    domain: String,
    /// Not for the hosts below that domain.
    host_only: bool,
    path: String,
    secure: bool,
    until: Option<SystemTime>,
}

impl Cookie {
    /// Reads a `Set-Cookie` header that `from` answered with (RFC 6265, 5.2
    /// and 5.3). `None` for one that is not to be kept.
    fn read(header: &str, from: &Url) -> Option<Self> {
        if header.len() > LONGEST {
            return None;
        }
        let host = from.host_str()?.to_ascii_lowercase();
        let mut parts = header.split(';');
        let (name, value) = parts.next()?.split_once('=')?;
        let mut cookie = Self {
            name: name.trim().to_owned(),
            value: value.trim().to_owned(),
            domain: host.clone(),
            host_only: true,
            path: own_path(from),
            secure: false,
            until: None,
        };
        if cookie.name.is_empty() {
            return None;
        }
        let mut for_secs = None;
        for part in parts {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let value = value.trim();
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" => {
                    let domain = value.trim_start_matches('.').to_ascii_lowercase();
                    if domain.is_empty() || domain == host {
                        cookie.host_only = domain.is_empty();
                    } else if domain.contains('.') && is_below(&host, &domain) {
                        (cookie.domain, cookie.host_only) = (domain, false);
                    } else {
                        // For somebody else.
                        return None;
                    }
                }
                "path" if value.starts_with('/') => cookie.path = value.to_owned(),
                "secure" => cookie.secure = true,
                "max-age" => for_secs = value.parse::<i64>().ok(),
                "expires" => cookie.until = cookie.until.or_else(|| http_date(value)),
                _ => {}
            }
        }
        if let Some(secs) = for_secs {
            let span = Duration::from_secs(u64::try_from(secs).unwrap_or(0));
            cookie.until = SystemTime::now().checked_add(span);
        }
        (!cookie.secure || from.scheme() == "https").then_some(cookie)
    }

    fn is_over(&self) -> bool {
        self.until.is_some_and(|u| u <= SystemTime::now())
    }

    fn goes_to(&self, to: &Url) -> bool {
        let Some(host) = to.host_str().map(str::to_ascii_lowercase) else {
            return false;
        };
        let here = host == self.domain || !self.host_only && is_below(&host, &self.domain);
        let path = to.path();
        let below = path.strip_prefix(self.path.as_str());
        let within = below.is_some_and(|rest| {
            rest.is_empty() || self.path.ends_with('/') || rest.starts_with('/')
        });
        here && within && (!self.secure || to.scheme() == "https") && !self.is_over()
    }
}

/// Whether `host` lies below `domain` (an address of numbers below none).
fn is_below(host: &str, domain: &str) -> bool {
    let numbers = host.contains(':') || host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let above = host.strip_suffix(domain);
    !numbers && above.is_some_and(|rest| rest.ends_with('.'))
}

/// The path a cookie without one is for: that of its page, up to the last `/`.
fn own_path(from: &Url) -> String {
    let path = from.path();
    match path.rfind('/') {
        Some(i) if i > 0 => path[..i].to_owned(),
        _ => "/".to_owned(),
    }
}

/// `Wed, 21 Oct 2026 07:28:00 GMT`, also with dashes in the date.
fn http_date(text: &str) -> Option<SystemTime> {
    const MONTHS: &str = "janfebmaraprmayjunjulaugsepoctnovdec";
    let after = text.split_once(',').map_or(text, |(_, rest)| rest);
    let words: Vec<&str> = after.split([' ', '-']).filter(|w| !w.is_empty()).collect();
    let [day, month, year, time, ..] = words[..] else {
        return None;
    };
    let day: i64 = day.parse().ok().filter(|d| (1..=31).contains(d))?;
    let month = MONTHS.find(&month.get(..3)?.to_ascii_lowercase())? as i64 / 3 + 1;
    let year: i64 = year.parse().ok()?;
    let year = match year {
        0..=69 => year + 2000,
        70..=99 => year + 1900,
        _ => year,
    };
    let mut clock = time.split(':').map(|n| n.parse::<i64>().ok());
    let (h, m, s) = (clock.next()??, clock.next()??, clock.next()??);
    // Days since 1970, in years that begin in March.
    let (y, m0) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days = y * 365 + y.div_euclid(4) - y.div_euclid(100)
        + y.div_euclid(400)
        + (153 * m0 + 2) / 5
        + day
        - 719_469;
    let secs = u64::try_from(days * 86_400 + h * 3600 + m * 60 + s).unwrap_or(0);
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

/// The cookies of one film. Clones share them.
#[derive(Clone, Default)]
pub(crate) struct Cookies(Arc<Mutex<Vec<Cookie>>>);

impl fmt::Debug for Cookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cookies({})", self.lock().len())
    }
}

impl Cookies {
    fn lock(&self) -> MutexGuard<'_, Vec<Cookie>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes in what an answer of `from` sets.
    pub fn note(&self, from: &Url, answer: &HeaderMap) {
        for header in answer.get_all(SET_COOKIE) {
            let cookie = header.to_str().ok().and_then(|h| Cookie::read(h, from));
            let Some(cookie) = cookie else { continue };
            let mut all = self.lock();
            let same = |c: &Cookie| {
                c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path
            };
            all.retain(|c| !same(c));
            if all.len() < MOST && !cookie.is_over() {
                all.push(cookie);
            }
        }
    }

    /// Adds those that go to `to` to the headers of a request there, behind
    /// what is configured.
    pub fn add_to(&self, headers: &mut HeaderMap, to: &Url) {
        let mut all = Vec::new();
        for c in self.lock().iter().filter(|c| c.goes_to(to)) {
            all.push(format!("{}={}", c.name, c.value));
        }
        if all.is_empty() {
            return;
        }
        if let Some(own) = headers.get(COOKIE).and_then(|v| v.to_str().ok()) {
            all.insert(0, own.trim_end_matches([';', ' ']).to_owned());
        }
        if let Ok(mut value) = HeaderValue::from_str(&all.join("; ")) {
            value.set_sensitive(true);
            headers.insert(COOKIE, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    /// What goes to `to` once `from` answered with these headers.
    fn sent(from: &str, set: &[&str], to: &str) -> String {
        let cookies = Cookies::default();
        let mut answer = HeaderMap::new();
        for s in set {
            answer.append(SET_COOKIE, HeaderValue::from_str(s).unwrap());
        }
        cookies.note(&url(from), &answer);
        let mut headers = HeaderMap::new();
        cookies.add_to(&mut headers, &url(to));
        let value = headers.get(COOKIE).map(|v| v.to_str().unwrap().to_owned());
        value.unwrap_or_default()
    }

    #[test]
    fn a_cookie_goes_back_to_where_it_is_for() {
        let page = "https://cdn.example.com/films/one/master.m3u8?t=1";
        let here = "https://cdn.example.com/films/one/seg0.ts";
        assert_eq!(sent(page, &["s=1; HttpOnly", "b=x=y"], here), "s=1; b=x=y");
        // By its page's path when it names none, else by its own.
        assert_eq!(
            sent(page, &["s=1"], "https://cdn.example.com/other/seg0.ts"),
            ""
        );
        assert_eq!(
            sent(page, &["s=1; Path=/"], "https://cdn.example.com/other/a"),
            "s=1"
        );
        assert_eq!(sent(page, &["s=1; Path=/films/o"], here), "");
        // By its host, or the domain it names.
        let other = "https://media.example.com/films/one/a.ts";
        assert_eq!(sent(page, &["s=1"], other), "");
        assert_eq!(sent(page, &["s=1; Domain=.example.com"], other), "s=1");
        assert_eq!(sent(page, &["s=1; Domain=elsewhere.com"], here), "");
        assert_eq!(sent(page, &["s=1; Domain=com"], here), "");
        assert_eq!(
            sent(
                "http://192.0.2.1/a",
                &["s=1; Domain=0.2.1"],
                "http://192.0.2.1/b"
            ),
            ""
        );
        // Not over an open line when it says so.
        let open = "http://cdn.example.com/films/one/seg0.ts";
        assert_eq!(sent(page, &["s=1; Secure"], here), "s=1");
        assert_eq!(sent(page, &["s=1; Secure"], open), "");
        assert_eq!(sent(page, &["s=1"], open), "s=1");
    }

    #[test]
    fn it_is_replaced_taken_back_and_runs_out() {
        let page = "https://a.example/x";
        assert_eq!(sent(page, &["s=1", "s=2"], page), "s=2");
        assert_eq!(sent(page, &["s=1", "s=; Max-Age=0"], page), "");
        assert_eq!(sent(page, &["s=1; Max-Age=60"], page), "s=1");
        let past = "s=1; Expires=Thu, 01 Jan 1970 00:00:00 GMT";
        assert_eq!(sent(page, &[past], page), "");
        assert_eq!(
            sent(page, &["s=1; expires=Wed, 21-Oct-2099 07:28:00 GMT"], page),
            "s=1"
        );
        assert_eq!(sent(page, &["nothing", "=1"], page), "");
        let long = format!("s={}", "x".repeat(LONGEST));
        assert_eq!(sent(page, &[&long], page), "");
    }

    #[test]
    fn dates_and_what_is_configured() {
        let secs = |t: &str| {
            let at = http_date(t).unwrap();
            at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()
        };
        assert_eq!(secs("Wed, 21 Oct 2015 07:28:00 GMT"), 1_445_412_480);
        assert_eq!(secs("Tue, 29-Feb-24 00:00:01 GMT"), 1_709_164_801);
        assert_eq!(http_date("soon"), None);
        let cookies = Cookies::default();
        let page = url("https://a.example/x");
        let mut answer = HeaderMap::new();
        answer.insert(SET_COOKIE, HeaderValue::from_static("s=1"));
        cookies.note(&page, &answer);
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("mine=2;"));
        cookies.add_to(&mut headers, &page);
        assert_eq!(headers[COOKIE], "mine=2; s=1");
        assert_eq!(format!("{cookies:?}"), "Cookies(1)");
    }
}
