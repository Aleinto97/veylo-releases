//! Whom the system wants to be asked in place of the servers: a proxy, with the places that are reached without it.

use crate::header::HeaderValue;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use veylo_base::base64;
use veylo_base::url::{Host, Url};

/// The proxies of this system.
#[derive(Clone, Debug, Default)]
pub(crate) struct Proxies {
    http: Option<Proxy>,
    https: Option<Proxy>,
    except: Except,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Proxy {
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    pub login: Option<(String, String)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Http,
    /// It is spoken to in secret itself.
    Https,
    /// SOCKS 5. (`true`: it looks the names up.)
    Socks(bool),
}
impl Proxy {
    fn read(text: &str) -> Option<Self> {
        let text = text.trim();
        let whole = match text.contains("://") {
            true => text.to_owned(),
            false => format!("http://{text}"),
        };
        let url = Url::parse(&whole).ok()?;
        let (kind, usual) = match url.scheme() {
            "http" => (Kind::Http, 80),
            "https" => (Kind::Https, 443),
            "socks" | "socks5" => (Kind::Socks(false), 1080),
            "socks5h" => (Kind::Socks(true), 1080),
            _ => return None,
        };
        let read =
            |text: &str| String::from_utf8_lossy(&veylo_base::url::unescaped(text)).into_owned();
        let password = read(url.password().unwrap_or_default());
        let name = read(url.username());
        Some(Self {
            kind,
            host: url.host_str().filter(|host| !host.is_empty())?.to_owned(),
            port: url.port().unwrap_or(usual),
            login: (!(name.is_empty() && password.is_empty())).then_some((name, password)),
        })
    }
    /// What it wants to hear before it does anything.
    pub fn authorization(&self) -> Option<HeaderValue> {
        let (name, password) = self.login.as_ref()?;
        let login = base64::encode(format!("{name}:{password}"));
        let mut value = HeaderValue::from_str(&format!("Basic {login}")).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}
impl Proxies {
    pub fn of_the_system() -> Self {
        let said = |name: &str| {
            let (small, large) = (name.to_owned(), name.to_uppercase());
            let value = std::env::var(small).or_else(|_| std::env::var(large));
            value.ok().filter(|value| !value.trim().is_empty())
        };
        // (Where a web server runs a program, whoever asks may set HTTP_PROXY by a header.)
        let is_cgi = std::env::var_os("REQUEST_METHOD").is_some();
        let all = said("all_proxy");
        let http = if is_cgi { None } else { said("http_proxy") };
        let mut found = Said {
            http: http.or(all.clone()),
            https: said("https_proxy").or(all),
            except: said("no_proxy"),
        };
        system::add(&mut found);
        let read = |text: Option<String>| Proxy::read(&text?);
        Self {
            http: read(found.http),
            https: read(found.https),
            except: Except::read(&found.except.unwrap_or_default()),
        }
    }
    pub fn of(&self, url: &Url) -> Option<&Proxy> {
        let proxy = match url.scheme() {
            "https" => self.https.as_ref()?,
            _ => self.http.as_ref()?,
        };
        (!self.except.has(url)).then_some(proxy)
    }
    #[cfg(test)]
    pub fn all(address: &str, except: &str) -> Self {
        let proxy = Proxy::read(address);
        Self {
            http: proxy.clone(),
            https: proxy,
            except: Except::read(except),
        }
    }
}
/// As it is written in the system.
struct Said {
    http: Option<String>,
    https: Option<String>,
    except: Option<String>,
}

/// The places that are reached without the proxy.
#[derive(Clone, Debug, Default)]
struct Except {
    all: bool,
    /// Names without a dot in them.
    simple: bool,
    names: Vec<String>,
    /// Addresses, and how many bits of them count.
    nets: Vec<(IpAddr, u32)>,
}
impl Except {
    fn read(text: &str) -> Self {
        let mut found = Self::default();
        let words = text.split([',', ';', ' ']).map(str::trim);
        for word in words.filter(|word| !word.is_empty()) {
            if word == "*" {
                found.all = true;
            } else if word == "<local>" {
                found.simple = true;
            } else if let Some(net) = net(word) {
                found.nets.push(net);
            } else {
                let name = word.trim_start_matches("*").trim_start_matches('.');
                found.names.push(name.to_ascii_lowercase());
            }
        }
        found
    }
    fn has(&self, url: &Url) -> bool {
        let is_in = |ip: IpAddr| {
            self.nets
                .iter()
                .any(|(net, bits)| is_within(ip, *net, *bits))
        };
        self.all
            || match url.host() {
                None => true,
                Some(Host::Ipv4(ip)) => is_in(ip.into()),
                Some(Host::Ipv6(ip)) => is_in(ip.into()),
                Some(Host::Domain(name)) => {
                    let name = name.trim_end_matches('.');
                    let within = |known: &String| {
                        let before = name.strip_suffix(known.as_str());
                        before.is_some_and(|before| before.is_empty() || before.ends_with('.'))
                    };
                    (self.simple && !name.contains('.')) || self.names.iter().any(within)
                }
            }
    }
}
/// An address, and how many bits of it count: `192.0.2.7`, `192.0.2.0/24`, and as Windows and macOS write them,
/// `192.0.2.*` and `169.254/16`.
fn net(word: &str) -> Option<(IpAddr, u32)> {
    let (address, bits) = match word.split_once('/') {
        Some((address, bits)) => (address, Some(bits.parse::<u32>().ok()?)),
        None => (word, None),
    };
    if let Ok(ip) = address.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        return Some((ip.into(), bits.unwrap_or(128).min(128)));
    }
    let known = address.trim_end_matches(".*");
    let (mut octets, mut count) = ([0; 4], 0);
    for part in known.split('.') {
        *octets.get_mut(count)? = part.parse::<u8>().ok()?;
        count += 1;
    }
    let is_said = count == 4 || bits.is_some() || known.len() < address.len();
    let bits = bits.unwrap_or(count as u32 * 8).min(32);
    is_said.then_some((Ipv4Addr::from(octets).into(), bits))
}
fn is_within(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(ip), IpAddr::V4(net)) => {
            let differ = ip.to_bits() ^ net.to_bits();
            differ.checked_shr(32 - bits).unwrap_or(0) == 0
        }
        (IpAddr::V6(ip), IpAddr::V6(net)) => {
            let differ = ip.to_bits() ^ net.to_bits();
            differ.checked_shr(128 - bits).unwrap_or(0) == 0
        }
        _ => false,
    }
}

/// Windows says it in its registry, where its own programs look, too.
#[cfg(windows)]
mod system {
    use super::Said;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: isize,
            place: *const u16,
            name: *const u16,
            kinds: u32,
            kind: *mut u32,
            data: *mut u16,
            size: *mut u32,
        ) -> i32;
    }
    /// The settings of whoever is at the computer.
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 2;
    const RRF_RT_REG_DWORD: u32 = 0x10;

    fn value<const N: usize>(name: &str, kinds: u32) -> Option<([u16; N], usize)> {
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let place = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
        let (name, mut data) = (wide(name), [0_u16; N]);
        let mut size = u32::try_from(N * 2).ok()?;
        // SAFETY: both texts end with a zero, and the size of `data` is said in bytes; what is written there is no
        // longer than that, and a text among it ends with a zero.
        let failed = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                place.as_ptr(),
                name.as_ptr(),
                kinds,
                std::ptr::null_mut(),
                data.as_mut_ptr(),
                &mut size,
            )
        };
        (failed == 0).then_some((data, size as usize / 2))
    }
    fn text(name: &str) -> Option<String> {
        let (data, size) = value::<2048>(name, RRF_RT_REG_SZ)?;
        let text = String::from_utf16_lossy(data.get(..size)?);
        let text = text.trim_end_matches('\0').trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
    pub fn add(said: &mut Said) {
        let is_on =
            value::<2>("ProxyEnable", RRF_RT_REG_DWORD).is_some_and(|(data, _)| data != [0; 2]);
        let Some(server) = text("ProxyServer").filter(|_| is_on) else {
            return;
        };
        // One for all, or "http=a:1;https=b:2;socks=c:3".
        let of = |kind: &str| {
            let mut parts = server.split(';').map(str::trim);
            match server.contains('=') {
                true => parts.find_map(|part| {
                    part.strip_prefix(kind)?
                        .strip_prefix('=')
                        .map(str::to_owned)
                }),
                false => parts.next().map(str::to_owned),
            }
        };
        let socks = || {
            let place = of("socks").filter(|_| server.contains('='))?;
            Some(format!("socks5://{place}"))
        };
        said.http = said.http.take().or_else(|| of("http")).or_else(socks);
        said.https = said.https.take().or_else(|| of("https")).or_else(socks);
        said.except = said.except.take().or_else(|| text("ProxyOverride"));
    }
}
/// macOS tells it by a framework of its own.
#[cfg(target_os = "macos")]
mod system {
    use super::Said;
    use std::ffi::{c_char, c_void, CStr};

    type Ref = *const c_void;
    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        fn SCDynamicStoreCopyProxies(store: Ref) -> Ref;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(of: Ref);
        fn CFGetTypeID(of: Ref) -> usize;
        fn CFDictionaryGetValue(of: Ref, key: Ref) -> Ref;
        fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(of: Ref, into: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(of: Ref, kind: isize, into: *mut c_void) -> u8;
        fn CFArrayGetTypeID() -> usize;
        fn CFArrayGetCount(of: Ref) -> isize;
        fn CFArrayGetValueAtIndex(of: Ref, at: isize) -> Ref;
    }
    const UTF8: u32 = 0x0800_0100;
    const SINT32: isize = 3;

    /// Something of CoreFoundation's that is ours, and given back with this.
    struct Owned(Ref);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: it came from a call that gives it to whoever asks, and is not null.
            unsafe { CFRelease(self.0) }
        }
    }
    impl Owned {
        fn new(what: Ref) -> Option<Self> {
            (!what.is_null()).then_some(Self(what))
        }
        /// What the dictionary has by this name; it stays the dictionary's.
        fn get(&self, name: &CStr) -> Option<Ref> {
            // SAFETY: the name ends with a zero, and both are there while the call looks at them.
            let found = unsafe {
                let key = Self::new(CFStringCreateWithCString(
                    std::ptr::null(),
                    name.as_ptr(),
                    UTF8,
                ))?;
                CFDictionaryGetValue(self.0, key.0)
            };
            (!found.is_null()).then_some(found)
        }
        fn number(&self, name: &CStr) -> Option<i32> {
            let (found, mut value) = (self.get(name)?, 0_i32);
            // SAFETY: it is a number, asked for as the kind of number that `value` is.
            let is_read = unsafe {
                CFGetTypeID(found) == CFNumberGetTypeID()
                    && CFNumberGetValue(found, SINT32, (&raw mut value).cast()) != 0
            };
            is_read.then_some(value)
        }
        fn text(&self, name: &CStr) -> Option<String> {
            text(self.get(name)?)
        }
    }
    fn text(of: Ref) -> Option<String> {
        let mut bytes = [0_u8; 1024];
        // SAFETY: it is a text, and no more is written than there is room for, with a zero at its end.
        let is_read = unsafe {
            CFGetTypeID(of) == CFStringGetTypeID()
                && CFStringGetCString(of, bytes.as_mut_ptr().cast(), 1024, UTF8) != 0
        };
        let text = CStr::from_bytes_until_nul(&bytes).ok()?;
        text.to_str().ok().filter(|_| is_read).map(str::to_owned)
    }
    pub fn add(said: &mut Said) {
        // SAFETY: no store is needed for this, and the answer is ours or null.
        let Some(found) = Owned::new(unsafe { SCDynamicStoreCopyProxies(std::ptr::null()) }) else {
            return;
        };
        let of = |is_on: &CStr, host: &CStr, port: &CStr| {
            let host = found
                .text(host)
                .filter(|_| found.number(is_on) == Some(1))?;
            let port = found
                .number(port)
                .map_or(String::new(), |port| format!(":{port}"));
            Some(format!("{host}{port}"))
        };
        let http = of(c"HTTPEnable", c"HTTPProxy", c"HTTPPort");
        let https = of(c"HTTPSEnable", c"HTTPSProxy", c"HTTPSPort");
        let socks = of(c"SOCKSEnable", c"SOCKSProxy", c"SOCKSPort");
        let socks = socks.map(|place| format!("socks5h://{place}"));
        said.http = said.http.take().or(http).or(socks.clone());
        said.https = said.https.take().or(https).or(socks);
        if said.except.is_none() {
            let mut all = Vec::new();
            if let Some(list) = found.get(c"ExceptionsList") {
                // SAFETY: it is a list, and is asked only for as many as it has.
                unsafe {
                    if CFGetTypeID(list) == CFArrayGetTypeID() {
                        let count = CFArrayGetCount(list);
                        all.extend(
                            (0..count).filter_map(|at| text(CFArrayGetValueAtIndex(list, at))),
                        );
                    }
                }
            }
            if found.number(c"ExcludeSimpleHostnames") == Some(1) {
                all.push("<local>".into());
            }
            said.except = Some(all.join(","));
        }
    }
}
/// Elsewhere the environment says it, and nobody else.
#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    pub fn add(_: &mut super::Said) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_is_read_however_it_is_written() {
        let read = |text: &str| Proxy::read(text).map(|p| (p.kind, p.host, p.port, p.login));
        let plain = |host: &str, port| Some((Kind::Http, host.to_owned(), port, None));
        assert_eq!(read("proxy.lan:3128"), plain("proxy.lan", 3128));
        assert_eq!(read(" http://192.0.2.1/ "), plain("192.0.2.1", 80));
        let login = Some(("me".to_owned(), "a:b".to_owned()));
        assert_eq!(
            read("https://me:a%3Ab@p.example"),
            Some((Kind::Https, "p.example".into(), 443, login))
        );
        assert_eq!(read("socks5h://p.example").unwrap().0, Kind::Socks(true));
        assert_eq!((read(""), read("ftp://a"), read("://")), (None, None, None));
        let proxy = Proxy::read("http://Aladdin:open%20sesame@p").unwrap();
        assert_eq!(
            proxy.authorization().unwrap(),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
    }
    #[test]
    fn some_places_are_reached_without_it() {
        let except = "localhost, .lan,*.Example.org;198.51.0.0/16 192.0.2.7,fd00::/8 <local>;203.0.*;169.254/16";
        let proxies = Proxies::all("http://p:1", except);
        let is_asked = |url: &str| proxies.of(&Url::parse(url).unwrap()).is_some();
        for with in [
            "http://a.example/",
            "https://notexample.org/",
            "http://192.0.2.8/",
            "http://198.52.0.1/",
            "http://[fe80::1]/",
            "http://203.1.0.9/",
            "http://10.example/",
            "http://plan.example/",
        ] {
            assert!(is_asked(with), "{with}");
        }
        for without in [
            "http://localhost:81/",
            "https://nas.lan/",
            "http://lan./",
            "http://a.b.example.org/",
            "http://198.51.7.9/",
            "http://192.0.2.7/",
            "http://[fd12::1]/",
            "http://203.0.113.9/",
            "http://169.254.7.7/",
            "http://router/",
        ] {
            assert!(!is_asked(without), "{without}");
        }
        assert!(Proxies::all("p:1", "*")
            .of(&Url::parse("http://a.example/").unwrap())
            .is_none());
        assert!(Proxies::all("p:1", "0.0.0.0/0")
            .of(&Url::parse("http://9.9.9.9/").unwrap())
            .is_none());
    }
}
