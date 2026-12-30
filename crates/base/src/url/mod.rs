//! Addresses, read and written the way browsers do (https://url.spec.whatwg.org): however somebody writes one,
//! every part of Veylo sees the same place in it.

pub mod form;
mod host;
mod percent;
#[cfg(test)]
mod tests;

pub use host::Host;
pub use percent::read as unescaped;
use percent::Keep;
use std::fmt;
use std::path::{Path, PathBuf};

/// An address that was read: whole, and where its parts are.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Url {
    text: String,
    /// Behind the scheme, the user's name, and in front of and behind the host; without a host all of them stand
    /// where the path begins.
    scheme_end: usize,
    name_end: usize,
    host: (usize, usize),
    port: Option<u16>,
    path: usize,
    query: Option<usize>,
    fragment: Option<usize>,
}
/// Why a text is no address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoUrl(&'static str);
impl fmt::Display for NoUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for NoUrl {}

/// The port that goes without saying; of those schemes whose addresses always have a host.
fn usual_port(scheme: &str) -> Option<u16> {
    Some(match scheme {
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        "ftp" => 21,
        _ => return None,
    })
}
fn is_special(scheme: &str) -> bool {
    scheme == "file" || usual_port(scheme).is_some()
}

/// An address in its parts, each already as it is written.
#[derive(Clone, Default)]
struct Parts {
    scheme: String,
    name: String,
    password: String,
    host: Option<String>,
    port: Option<u16>,
    path: Way,
    query: Option<String>,
    fragment: Option<String>,
}
/// Steps from a root, or something only the scheme knows how to read (`mailto:`).
#[derive(Clone)]
enum Way {
    Steps(Vec<String>),
    Opaque(String),
}
impl Default for Way {
    fn default() -> Self {
        Self::Steps(Vec::new())
    }
}

impl Url {
    pub fn parse(text: &str) -> Result<Self, NoUrl> {
        read(text, None)
    }
    /// Where a text leads that stands at this address.
    pub fn join(&self, text: &str) -> Result<Self, NoUrl> {
        read(text, Some(self))
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    /// In small letters, without the colon.
    pub fn scheme(&self) -> &str {
        &self.text[..self.scheme_end]
    }
    pub fn username(&self) -> &str {
        let from = self.scheme_end + "://".len();
        self.text.get(from..self.name_end).unwrap_or_default()
    }
    pub fn password(&self) -> Option<&str> {
        // (Behind the name, and in front of the `@`.)
        let between = self.text.get(self.name_end..self.host.0)?;
        between.strip_prefix(':')?.strip_suffix('@')
    }
    /// (It may be an empty one.)
    fn has_host(&self) -> bool {
        self.text[self.scheme_end..].starts_with("://")
    }
    pub fn host_str(&self) -> Option<&str> {
        Some(&self.text[self.host.0..self.host.1]).filter(|host| !host.is_empty())
    }
    pub fn host(&self) -> Option<Host<'_>> {
        self.host_str()
            .map(|host| Host::of(host, is_special(self.scheme())))
    }
    /// The port, unless it is the usual one.
    pub fn port(&self) -> Option<u16> {
        self.port
    }
    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| usual_port(self.scheme()))
    }
    pub fn path(&self) -> &str {
        let end = self.query.or(self.fragment).unwrap_or(self.text.len());
        &self.text[self.path..end]
    }
    /// The steps of the path, as they are written.
    pub fn path_segments(&self) -> Option<std::str::Split<'_, char>> {
        self.path().strip_prefix('/').map(|path| path.split('/'))
    }
    pub fn query(&self) -> Option<&str> {
        let end = self.fragment.unwrap_or(self.text.len());
        self.query.map(|at| &self.text[at + 1..end])
    }
    /// What is asked for, by name.
    pub fn query_pairs(&self) -> impl Iterator<Item = (String, String)> + '_ {
        form::read(self.query().unwrap_or_default())
    }
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.map(|at| &self.text[at + 1..])
    }
    /// Whether another one leads to the same server.
    pub fn is_same_origin(&self, other: &Self) -> bool {
        let of = |url: &Self| {
            (
                url.scheme().to_owned(),
                url.host_str().map(str::to_owned),
                url.port_or_known_default(),
            )
        };
        usual_port(self.scheme()).is_some() && of(self) == of(other)
    }

    fn change(&mut self, with: impl FnOnce(&mut Parts)) {
        let mut parts = self.parts();
        with(&mut parts);
        *self = parts.together();
    }
    pub fn drop_fragment(&mut self) {
        self.text
            .truncate(self.fragment.take().unwrap_or(self.text.len()));
    }
    pub fn drop_query(&mut self) {
        self.change(|parts| parts.query = None);
    }
    /// Another path, in which nothing begins a query.
    pub fn set_path(&mut self, path: &str) {
        self.change(|parts| match &mut parts.path {
            Way::Opaque(old) => *old = percent::written(path, Keep::Opaque),
            Way::Steps(steps) => {
                steps.clear();
                let path = path.replace(['\t', '\n', '\r'], "");
                if !path.is_empty() || is_special(&parts.scheme) {
                    parts.walk(parts.after_slash(&path));
                }
            }
        });
    }
    /// More steps behind the path, each written so that it is one whatever is in it.
    pub fn push_steps<'a>(&mut self, more: impl IntoIterator<Item = &'a str>) {
        self.change(|parts| {
            let is_special = is_special(&parts.scheme);
            let Way::Steps(steps) = &mut parts.path else {
                return;
            };
            // (A path that ends with a slash goes on there.)
            if steps.last().is_some_and(String::is_empty) {
                steps.pop();
            }
            let more = more.into_iter().filter(|step| !matches!(*step, "." | ".."));
            steps.extend(more.map(|step| percent::step(step, is_special)));
        });
    }
    /// More that is asked for.
    pub fn push_query<K: AsRef<str>, V: AsRef<str>>(
        &mut self,
        pairs: impl IntoIterator<Item = (K, V)>,
    ) {
        let more = form::written(pairs);
        self.change(|parts| {
            let query = parts.query.get_or_insert_default();
            if !query.is_empty() && !more.is_empty() {
                query.push('&');
            }
            query.push_str(&more);
        });
    }

    /// The file an address names on this device.
    pub fn to_file_path(&self) -> Option<PathBuf> {
        let is_here =
            self.scheme() == "file" && matches!(self.host_str(), None | Some("localhost"));
        let path = percent::read(self.path());
        #[cfg(windows)]
        let path = {
            let text = String::from_utf8(path).ok()?;
            let path = text.strip_prefix('/')?;
            is_drive(path.get(..2)?).then(|| path.replace('/', "\\"))?
        };
        #[cfg(unix)]
        let path = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path);
        is_here.then(|| path.into())
    }
    /// The address of a file, or of a folder in which others are found; its whole path has to be known.
    pub fn of_file(path: &Path, is_folder: bool) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let mut steps = Vec::new();
        for part in path.components() {
            match part {
                #[cfg(windows)]
                std::path::Component::Prefix(prefix) => {
                    let drive = prefix.as_os_str().to_str()?;
                    steps.push(drive.strip_prefix(r"\\?\").unwrap_or(drive).to_owned());
                }
                std::path::Component::Normal(step) => {
                    steps.push(percent::written_bytes(step.as_encoded_bytes(), Keep::Step));
                }
                _ => {}
            }
        }
        if is_folder || steps.is_empty() {
            steps.push(String::new());
        }
        let parts = Parts {
            scheme: "file".into(),
            host: Some(String::new()),
            path: Way::Steps(steps),
            ..Parts::default()
        };
        Some(parts.together())
    }

    fn parts(&self) -> Parts {
        let path = self.path();
        Parts {
            scheme: self.scheme().to_owned(),
            name: self.username().to_owned(),
            password: self.password().unwrap_or_default().to_owned(),
            host: self
                .has_host()
                .then(|| self.text[self.host.0..self.host.1].to_owned()),
            port: self.port,
            path: match path.strip_prefix('/') {
                Some(steps) => Way::Steps(steps.split('/').map(str::to_owned).collect()),
                None if path.is_empty() && self.has_host() => Way::default(),
                None => Way::Opaque(path.to_owned()),
            },
            query: self.query().map(str::to_owned),
            fragment: self.fragment().map(str::to_owned),
        }
    }
}

/// A drive of Windows: `C:`, or `C|` as it was written once.
fn is_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && matches!(bytes[1], b':' | b'|')
}
/// Whether a path begins with a drive.
fn begins_with_drive(text: &str) -> bool {
    let ends = |rest: &str| rest.is_empty() || rest.starts_with(['/', '\\', '?', '#']);
    text.get(..2).is_some_and(is_drive) && ends(&text[2..])
}

/// The scheme in front of a colon, and what stands behind it.
fn scheme(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let is_one = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    is_one.then_some((scheme, rest))
}

fn read(text: &str, base: Option<&Url>) -> Result<Url, NoUrl> {
    // (What stands around it is no part of it, nor is a break anywhere in it.)
    let text = text.trim_matches(|c: char| c <= ' ');
    let text = text.replace(['\t', '\n', '\r'], "");
    let base = base.map(Url::parts);
    let mut parts = Parts::default();
    let Some((scheme, left)) = scheme(&text) else {
        let base = base.ok_or(NoUrl("relative URL without a base"))?;
        parts.scheme.clone_from(&base.scheme);
        if matches!(base.path, Way::Opaque(_)) {
            let fragment = text.strip_prefix('#');
            let fragment = fragment.ok_or(NoUrl("relative URL with a cannot-be-a-base base"))?;
            parts = Parts {
                fragment: Some(percent::written(fragment, Keep::Fragment)),
                ..base
            };
        } else if base.scheme == "file" {
            parts.file(&text, Some(base))?;
        } else {
            parts.relative(&text, base)?;
        }
        return Ok(parts.together());
    };
    parts.scheme = scheme.to_ascii_lowercase();
    let base = base.filter(|base| base.scheme == parts.scheme);
    if parts.scheme == "file" {
        parts.file(left, base)?;
    } else if is_special(&parts.scheme) {
        match base {
            Some(base) if !left.starts_with("//") => parts.relative(left, base)?,
            _ => parts.authority(left.trim_start_matches(['/', '\\']))?,
        }
    } else if let Some(left) = left.strip_prefix("//") {
        parts.authority(left)?;
    } else if let Some(left) = left.strip_prefix('/') {
        parts.walk_on(left);
    } else {
        let (path, _) = parts.behind(left);
        let mut path = percent::written(path, Keep::Opaque);
        // (A space in front of what stands behind would be lost when that goes.)
        if path.ends_with(' ') {
            path.replace_range(path.len() - 1.., "%20");
        }
        parts.path = Way::Opaque(path);
    }
    Ok(parts.together())
}

impl Parts {
    fn is_slash(&self, c: char) -> bool {
        c == '/' || c == '\\' && is_special(&self.scheme)
    }
    /// A path without the slash it begins with.
    fn after_slash<'t>(&self, path: &'t str) -> &'t str {
        path.strip_prefix(|c| self.is_slash(c)).unwrap_or(path)
    }
    /// Takes the query and the fragment from the end of a text; the path is left, and whether there was a query.
    fn behind<'t>(&mut self, text: &'t str) -> (&'t str, bool) {
        let (text, fragment) = match text.split_once('#') {
            Some((text, fragment)) => (text, Some(fragment)),
            None => (text, None),
        };
        self.fragment = fragment.map(|text| percent::written(text, Keep::Fragment));
        let Some((path, query)) = text.split_once('?') else {
            return (text, false);
        };
        let keep = if is_special(&self.scheme) {
            Keep::SpecialQuery
        } else {
            Keep::Query
        };
        self.query = Some(percent::written(query, keep));
        (path, true)
    }

    /// An address without a scheme, at another one.
    fn relative(&mut self, text: &str, base: Self) -> Result<(), NoUrl> {
        let is_slash = |c| c == '/' || c == '\\' && is_special(&base.scheme);
        if let Some(left) = text.strip_prefix(is_slash) {
            // (`//` leads to another host.)
            if let Some(host) = left.strip_prefix(is_slash) {
                let host = if is_special(&base.scheme) {
                    host.trim_start_matches(is_slash)
                } else {
                    host
                };
                return self.authority(host);
            }
            (self.name, self.password, self.host, self.port) =
                (base.name, base.password, base.host, base.port);
            self.walk_on(left);
            return Ok(());
        }
        (self.name, self.password, self.host, self.port) =
            (base.name, base.password, base.host, base.port);
        self.path = base.path;
        let (path, has_query) = self.behind(text);
        if path.is_empty() {
            if !has_query {
                self.query = base.query;
            }
            return Ok(());
        }
        self.step_back();
        self.walk(path);
        Ok(())
    }
    /// What stands behind `file:`.
    fn file(&mut self, text: &str, base: Option<Self>) -> Result<(), NoUrl> {
        self.host = Some(String::new());
        let drive_of = |base: &Self| match &base.path {
            Way::Steps(steps) => steps
                .first()
                .filter(|step| is_drive(step) && step.ends_with(':'))
                .cloned(),
            Way::Opaque(_) => None,
        };
        let Some(left) = text.strip_prefix(['/', '\\']) else {
            let Some(base) = base else {
                self.walk_on(text);
                return Ok(());
            };
            self.host = base.host;
            self.path = base.path;
            let (path, has_query) = self.behind(text);
            if path.is_empty() {
                if !has_query {
                    self.query = base.query;
                }
                return Ok(());
            }
            match begins_with_drive(path) {
                true => self.path = Way::default(),
                false => self.step_back(),
            }
            self.walk(path);
            return Ok(());
        };
        let Some(left) = left.strip_prefix(['/', '\\']) else {
            // (From the root of the same drive.)
            if let Some(base) = base {
                if let Some(drive) = drive_of(&base).filter(|_| !begins_with_drive(left)) {
                    self.path = Way::Steps(vec![drive]);
                }
                self.host = base.host;
            }
            self.walk_on(left);
            return Ok(());
        };
        let end = left.find(['/', '\\', '?', '#']).unwrap_or(left.len());
        let (host, path) = left.split_at(end);
        if is_drive(host) {
            self.walk_on(left);
            return Ok(());
        }
        if !host.is_empty() {
            let host = host::read(host, true)?;
            self.host = Some(if host == "localhost" {
                String::new()
            } else {
                host
            });
        }
        self.walk_on(self.after_slash(path));
        Ok(())
    }
    /// Who is asked: a name and a password, the host and the port; and what stands behind them.
    fn authority(&mut self, text: &str) -> Result<(), NoUrl> {
        let is_special = is_special(&self.scheme);
        let end = text.find(|c| matches!(c, '/' | '?' | '#') || c == '\\' && is_special);
        let (authority, path) = text.split_at(end.unwrap_or(text.len()));
        let (who, server) = match authority.rsplit_once('@') {
            Some((who, server)) => (Some(who), server),
            None => (None, authority),
        };
        if let Some(who) = who {
            let (name, password) = who.split_once(':').unwrap_or((who, ""));
            self.name = percent::written(name, Keep::Who);
            self.password = percent::written(password, Keep::Who);
        }
        // (An address of the newer kind has colons of its own, in brackets.)
        let mut in_brackets = false;
        let colon = server.find(|c| {
            in_brackets = c == '[' || in_brackets && c != ']';
            c == ':' && !in_brackets
        });
        let (host, port) = match colon {
            Some(at) => (&server[..at], Some(&server[at + 1..])),
            None => (server, None),
        };
        if host.is_empty() && (is_special || port.is_some() || who.is_some()) {
            return Err(NoUrl("empty host"));
        }
        self.host = Some(if host.is_empty() {
            String::new()
        } else {
            host::read(host, is_special)?
        });
        if let Some(port) = port.filter(|port| !port.is_empty()) {
            let digits = port.bytes().all(|b| b.is_ascii_digit());
            let port = digits
                .then(|| port.trim_start_matches('0'))
                .filter(|port| port.len() <= 5);
            let port = port.map(|port| if port.is_empty() { Ok(0) } else { port.parse() });
            let port = port
                .and_then(Result::ok)
                .ok_or(NoUrl("invalid port number"))?;
            self.port = Some(port).filter(|port| usual_port(&self.scheme) != Some(*port));
        }
        if is_special || !path.is_empty() && !path.starts_with(['?', '#']) {
            self.walk_on(self.after_slash(path));
        } else {
            self.behind(path);
        }
        Ok(())
    }

    /// Goes the steps of a text from where one is, and takes what stands behind them.
    fn walk_on(&mut self, text: &str) {
        let (path, _) = self.behind(text);
        self.walk(path);
    }
    fn walk(&mut self, path: &str) {
        let is_special = is_special(&self.scheme);
        let mut left = Some(path);
        while let Some(text) = left {
            let end = text.find(|c| c == '/' || c == '\\' && is_special);
            let step = &text[..end.unwrap_or(text.len())];
            left = end.map(|end| &text[end + 1..]);
            let dots = step.to_ascii_lowercase().replace("%2e", ".");
            match dots.as_str() {
                ".." => self.step_back(),
                "." => {}
                _ => {
                    let is_first = matches!(&self.path, Way::Steps(steps) if steps.is_empty());
                    let step = match self.scheme == "file" && is_first && is_drive(step) {
                        true => format!("{}:", &step[..1]),
                        false => percent::written(step, Keep::Path),
                    };
                    self.step(step);
                    continue;
                }
            }
            if left.is_none() {
                self.step(String::new());
            }
        }
    }
    fn step(&mut self, step: String) {
        if let Way::Steps(steps) = &mut self.path {
            steps.push(step);
        }
    }
    fn step_back(&mut self) {
        let is_file = self.scheme == "file";
        if let Way::Steps(steps) = &mut self.path {
            // (A drive is where all begins.)
            let at_drive =
                is_file && steps.len() == 1 && is_drive(&steps[0]) && steps[0].ends_with(':');
            if !at_drive {
                steps.pop();
            }
        }
    }

    fn together(self) -> Url {
        let mut text = self.scheme;
        let scheme_end = text.len();
        text.push(':');
        let (mut name_end, mut host) = (text.len(), (text.len(), text.len()));
        if let Some(name) = &self.host {
            text.push_str("//");
            text.push_str(&self.name);
            name_end = text.len();
            if !self.password.is_empty() {
                text.push(':');
                text.push_str(&self.password);
            }
            if !self.name.is_empty() || !self.password.is_empty() {
                text.push('@');
            }
            host.0 = text.len();
            text.push_str(name);
            host.1 = text.len();
            if let Some(port) = self.port {
                text.push_str(&format!(":{port}"));
            }
        }
        let mut path = text.len();
        match &self.path {
            Way::Opaque(way) => text.push_str(way),
            Way::Steps(steps) => {
                // (Two slashes would begin a host.)
                if self.host.is_none() && steps.len() > 1 && steps[0].is_empty() {
                    text.push_str("/.");
                    path = text.len();
                }
                for step in steps {
                    text.push('/');
                    text.push_str(step);
                }
            }
        }
        if self.host.is_none() {
            (name_end, host) = (path, (path, path));
        }
        let mut behind = |sign: char, part: &Option<String>| {
            let part = part.as_ref()?;
            let at = text.len();
            text.push(sign);
            text.push_str(part);
            Some(at)
        };
        let query = behind('?', &self.query);
        let fragment = behind('#', &self.fragment);
        Url {
            text,
            scheme_end,
            name_end,
            host,
            port: self.port,
            path,
            query,
            fragment,
        }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Url({:?})", self.text)
    }
}
impl AsRef<str> for Url {
    fn as_ref(&self) -> &str {
        &self.text
    }
}
impl From<Url> for String {
    fn from(url: Url) -> Self {
        url.text
    }
}
impl std::str::FromStr for Url {
    type Err = NoUrl;
    fn from_str(text: &str) -> Result<Self, NoUrl> {
        Self::parse(text)
    }
}
