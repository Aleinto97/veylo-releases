//! Where an address leads: one rule for every part of the app that opens addresses somebody else
//! wrote (an add-on's pictures, films and subtitles, a redirect).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use veylo_base::url::{Host, Url};

/// The kind of place a host is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Somewhere on the internet.
    Public,
    /// In the home network: a router, a server, a printer.
    Home,
    /// This device itself.
    Here,
}

/// Where `url` leads, as far as its text says. (A name is taken for public unless it says
/// otherwise: what it resolves to is only known to who opens it.)
pub fn place_of(url: &Url) -> Place {
    match url.host() {
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            let bare = name.trim_matches(['[', ']']);
            if let Ok(ip) = bare.parse::<IpAddr>() {
                return ip_place(ip);
            }
            let ends =
                |s: &str| name == s || name.strip_suffix(s).is_some_and(|r| r.ends_with('.'));
            if ends("localhost") {
                Place::Here
            } else if !name.contains('.')
                || [
                    "local",
                    "internal",
                    "lan",
                    "home",
                    "localdomain",
                    "home.arpa",
                ]
                .iter()
                .any(|s| ends(s))
            {
                Place::Home
            } else {
                Place::Public
            }
        }
        Some(Host::Ipv4(ip)) => ip_place(ip.into()),
        Some(Host::Ipv6(ip)) => ip_place(ip.into()),
        None => Place::Here,
    }
}

/// Where an IP address is.
pub fn ip_place(ip: IpAddr) -> Place {
    fn v4(ip: Ipv4Addr) -> Place {
        let o = ip.octets();
        if ip.is_loopback() || o[0] == 0 {
            Place::Here
        } else if ip.is_private()
            || ip.is_link_local()
            || ip.is_broadcast()
            || ip.is_multicast()
            || (o[0] == 100 && (64..128).contains(&o[1]))
        {
            Place::Home
        } else {
            Place::Public
        }
    }
    fn v6(ip: Ipv6Addr) -> Place {
        let first = ip.segments()[0];
        if ip.is_loopback() || ip.is_unspecified() {
            Place::Here
        } else if ip.is_multicast() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
            Place::Home
        } else {
            Place::Public
        }
    }
    match ip.to_canonical() {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => v6(ip),
    }
}

/// Whether an address somebody in the internet wrote may be opened without asking: a public
/// one, or one in the same home, or on the same device, as whoever wrote it.
pub fn may_name(writer: &Url, target: &Url) -> bool {
    match (place_of(writer), place_of(target)) {
        (_, Place::Public) | (Place::Here, _) => true,
        (writer, target) => writer == target,
    }
}

/// This device, by one of its names or addresses.
pub fn is_here(url: &Url) -> bool {
    url.host().is_some() && place_of(url) == Place::Here
}

/// Whether a redirect from one address may be followed to the next: never from https to plain
/// http, nor from the internet into the home.
pub fn may_follow(from: &Url, to: &Url) -> bool {
    matches!(to.scheme(), "https" | "http")
        && (from.scheme() != "https" || to.scheme() == "https" || is_here(from))
        && may_name(from, to)
}

/// The same for a film's link, which its server may lead on to plain http: it is no secret, and
/// what is one, the add-on's headers, stays with the first address. The check before Play, the
/// player and the downloads follow a link by this one rule.
pub fn may_lead(from: &Url, to: &Url) -> bool {
    matches!(to.scheme(), "https" | "http") && may_name(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_film_may_come_over_plain_http_but_not_out_of_the_home() {
        let go = |a: &str, b: &str| may_lead(&Url::parse(a).unwrap(), &Url::parse(b).unwrap());
        assert!(go("https://a.example/", "http://b.example/film.mkv"));
        assert!(!go("https://a.example/", "http://192.168.1.1/film.mkv"));
        assert!(!go("https://a.example/", "http://localhost:8080/film.mkv"));
        assert!(!go("https://a.example/", "ftp://b.example/film.mkv"));
        assert!(go("http://192.168.1.5/", "http://192.168.1.6/film.mkv"));
    }

    #[test]
    fn a_redirect_keeps_to_https_and_out_of_the_home() {
        let go = |a: &str, b: &str| may_follow(&Url::parse(a).unwrap(), &Url::parse(b).unwrap());
        assert!(go("https://a.example/", "https://b.example/"));
        assert!(go("http://a.example/", "https://b.example/"));
        assert!(!go("https://a.example/", "http://a.example/"));
        assert!(!go("https://a.example/", "https://192.168.1.1/"));
        assert!(!go("http://a.example/", "http://127.0.0.1:80/"));
        assert!(!go("https://a.example/", "file:///etc/passwd"));
        assert!(go("http://192.168.1.5/", "http://192.168.1.6/"));
    }

    fn at(url: &str) -> Place {
        place_of(&Url::parse(url).unwrap())
    }

    #[test]
    fn a_host_says_where_it_is() {
        for here in [
            "http://localhost/",
            "http://foo.localhost/",
            "http://API.Localhost./",
            "http://127.9.9.9/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://0.0.0.0/",
        ] {
            assert_eq!(at(here), Place::Here, "{here}");
        }
        for home in [
            "http://192.168.1.1/a.jpg",
            "http://10.0.0.7:8096/",
            "http://169.254.1.1/",
            "http://100.90.1.2/",
            "http://nas/",
            "http://nas.local/",
            "http://box.home.arpa/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
        ] {
            assert_eq!(at(home), Place::Home, "{home}");
        }
        for public in [
            "https://example.com/",
            "https://notlocalhost.example/",
            "https://localhost.example.com/",
            "http://8.8.8.8/",
            "http://[2606:4700::1111]/",
            "http://homelocal.net/",
        ] {
            assert_eq!(at(public), Place::Public, "{public}");
        }
    }

    #[test]
    fn who_writes_an_address_must_be_as_near_as_it() {
        let url = |u: &str| Url::parse(u).unwrap();
        let (far, near, here) = (
            url("https://addon.example/manifest.json"),
            url("http://192.168.1.5:7000/manifest.json"),
            url("http://127.0.0.1:7000/manifest.json"),
        );
        assert!(may_name(&far, &url("https://cdn.example/film.mkv")));
        assert!(!may_name(&far, &url("http://192.168.1.1/reboot")));
        assert!(!may_name(&far, &url("http://127.0.0.1:9/x")));
        assert!(may_name(&near, &url("http://192.168.1.5:8096/film.mkv")));
        assert!(!may_name(&near, &url("http://127.0.0.1:9/x")));
        assert!(may_name(&here, &url("http://192.168.1.5:8096/film.mkv")));
    }
}
