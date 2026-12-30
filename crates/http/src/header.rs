//! What stands before the body of a request or an answer: names and what they say, in the order they were given.

use std::borrow::Cow;
use std::fmt;

/// A name, in small letters: it means the same however it is written.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeaderName(Cow<'static, str>);
impl HeaderName {
    /// (In small letters, please.)
    pub const fn from_static(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }
    pub fn from_bytes(name: &[u8]) -> Result<Self, NoHeader> {
        if name.is_empty() || !name.iter().all(|b| is_of_a_name(*b)) {
            return Err(NoHeader("no name for a header"));
        }
        let name = name.iter().map(|b| char::from(b.to_ascii_lowercase()));
        Ok(Self(Cow::Owned(name.collect())))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
/// One that may stand in a name (RFC 9110, 5.6.2).
fn is_of_a_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
/// (In small letters, please.)
impl From<&'static str> for HeaderName {
    fn from(name: &'static str) -> Self {
        Self::from_static(name)
    }
}
impl AsRef<str> for HeaderName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
impl PartialEq<str> for HeaderName {
    fn eq(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }
}
impl PartialEq<&str> for HeaderName {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}
impl fmt::Display for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Debug for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

/// What a header says: any bytes but those that end a line or make a terminal do things.
#[derive(Clone)]
pub struct HeaderValue {
    bytes: Cow<'static, [u8]>,
    is_sensitive: bool,
}
impl HeaderValue {
    pub const fn from_static(text: &'static str) -> Self {
        Self {
            bytes: Cow::Borrowed(text.as_bytes()),
            is_sensitive: false,
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Result<Self, NoHeader> {
        Self::from_bytes(text.as_bytes())
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NoHeader> {
        if bytes
            .iter()
            .any(|b| (*b < b' ' && *b != b'\t') || *b == 127)
        {
            return Err(NoHeader("not to be said in a header"));
        }
        Ok(Self {
            bytes: Cow::Owned(bytes.to_vec()),
            is_sensitive: false,
        })
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    /// As text, if it is plain ASCII.
    pub fn to_str(&self) -> Result<&str, NoHeader> {
        let is_plain = self.bytes.is_ascii();
        let text = std::str::from_utf8(&self.bytes).ok().filter(|_| is_plain);
        text.ok_or(NoHeader("a header that is no plain text"))
    }
    /// It is not to be told when one looks at it with `{:?}`: a password, a key.
    pub fn set_sensitive(&mut self, is_so: bool) {
        self.is_sensitive = is_so;
    }
}
impl std::str::FromStr for HeaderValue {
    type Err = NoHeader;
    fn from_str(text: &str) -> Result<Self, NoHeader> {
        Self::from_bytes(text.as_bytes())
    }
}
impl PartialEq for HeaderValue {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}
impl Eq for HeaderValue {}
impl PartialEq<str> for HeaderValue {
    fn eq(&self, other: &str) -> bool {
        *self.bytes == *other.as_bytes()
    }
}
impl PartialEq<&str> for HeaderValue {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}
impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.is_sensitive {
            true => f.write_str("(sensitive)"),
            false => write!(f, "{:?}", String::from_utf8_lossy(&self.bytes)),
        }
    }
}

/// This cannot stand in a header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoHeader(&'static str);
impl fmt::Display for NoHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for NoHeader {}

/// What can be given for a name.
pub trait IntoName {
    fn name(self) -> Result<HeaderName, NoHeader>;
}
impl IntoName for HeaderName {
    fn name(self) -> Result<HeaderName, NoHeader> {
        Ok(self)
    }
}
impl IntoName for &HeaderName {
    fn name(self) -> Result<HeaderName, NoHeader> {
        Ok(self.clone())
    }
}
impl IntoName for &String {
    fn name(self) -> Result<HeaderName, NoHeader> {
        self.as_str().name()
    }
}
impl IntoName for &str {
    fn name(self) -> Result<HeaderName, NoHeader> {
        HeaderName::from_bytes(self.as_bytes())
    }
}
/// What can be given for what a header says.
pub trait IntoValue {
    fn value(self) -> Result<HeaderValue, NoHeader>;
}
impl IntoValue for HeaderValue {
    fn value(self) -> Result<HeaderValue, NoHeader> {
        Ok(self)
    }
}
impl IntoValue for &HeaderValue {
    fn value(self) -> Result<HeaderValue, NoHeader> {
        Ok(self.clone())
    }
}
impl IntoValue for &str {
    fn value(self) -> Result<HeaderValue, NoHeader> {
        HeaderValue::from_str(self)
    }
}
impl IntoValue for String {
    fn value(self) -> Result<HeaderValue, NoHeader> {
        HeaderValue::from_str(&self)
    }
}
impl IntoValue for &String {
    fn value(self) -> Result<HeaderValue, NoHeader> {
        HeaderValue::from_str(self)
    }
}

/// The headers, in the order in which they came. A name can be there more than once.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HeaderMap(Vec<(HeaderName, HeaderValue)>);
impl HeaderMap {
    pub const fn new() -> Self {
        Self(Vec::new())
    }
    pub fn with_capacity(count: usize) -> Self {
        Self(Vec::with_capacity(count))
    }
    /// What the first one of that name says.
    pub fn get(&self, name: impl AsRef<str>) -> Option<&HeaderValue> {
        self.get_all(name).next()
    }
    pub fn get_all<'a, N: AsRef<str>>(
        &'a self,
        name: N,
    ) -> impl Iterator<Item = &'a HeaderValue> + use<'a, N> {
        let named = self
            .0
            .iter()
            .filter(move |(known, _)| *known == *name.as_ref());
        named.map(|(_, value)| value)
    }
    pub fn contains_key(&self, name: impl AsRef<str>) -> bool {
        self.get(name).is_some()
    }
    /// Says this from now on, whatever was said by that name before.
    pub fn insert(&mut self, name: impl Into<HeaderName>, value: HeaderValue) {
        let name = name.into();
        match self.0.iter().position(|(known, _)| *known == name) {
            Some(at) => {
                self.0[at].1 = value;
                let mut place = 0..;
                self.0
                    .retain(|(known, _)| place.next() <= Some(at) || *known != name);
            }
            None => self.append(name, value),
        }
    }
    /// Says this as well.
    pub fn append(&mut self, name: impl Into<HeaderName>, value: HeaderValue) {
        self.0.push((name.into(), value));
    }
    pub fn remove(&mut self, name: impl AsRef<str>) {
        self.0.retain(|(known, _)| known != name.as_ref());
    }
    pub fn iter(&self) -> impl Iterator<Item = (&HeaderName, &HeaderValue)> {
        self.0.iter().map(|(name, value)| (name, value))
    }
    pub fn keys(&self) -> impl Iterator<Item = &HeaderName> {
        self.0.iter().map(|(name, _)| name)
    }
    pub fn values(&self) -> impl Iterator<Item = &HeaderValue> {
        self.0.iter().map(|(_, value)| value)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl FromIterator<(HeaderName, HeaderValue)> for HeaderMap {
    fn from_iter<I: IntoIterator<Item = (HeaderName, HeaderValue)>>(all: I) -> Self {
        Self(all.into_iter().collect())
    }
}
/// What the first one of that name says, where there is one.
impl<N: AsRef<str>> std::ops::Index<N> for HeaderMap {
    type Output = HeaderValue;
    fn index(&self, name: N) -> &HeaderValue {
        self.get(name).expect("a header of that name")
    }
}
impl fmt::Debug for HeaderMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

macro_rules! names {
    ($($constant:ident $name:literal)+) => {
        $(pub const $constant: HeaderName = HeaderName::from_static($name);)+
    };
}
names! {
    ACCEPT "accept"
    ACCEPT_ENCODING "accept-encoding"
    ACCEPT_LANGUAGE "accept-language"
    ACCEPT_RANGES "accept-ranges"
    AGE "age"
    AUTHORIZATION "authorization"
    CACHE_CONTROL "cache-control"
    CONNECTION "connection"
    CONTENT_LENGTH "content-length"
    CONTENT_RANGE "content-range"
    CONTENT_TYPE "content-type"
    COOKIE "cookie"
    DATE "date"
    ETAG "etag"
    EXPIRES "expires"
    HOST "host"
    IF_NONE_MATCH "if-none-match"
    IF_RANGE "if-range"
    LAST_MODIFIED "last-modified"
    LOCATION "location"
    PROXY_AUTHORIZATION "proxy-authorization"
    RANGE "range"
    REFERER "referer"
    RETRY_AFTER "retry-after"
    SET_COOKIE "set-cookie"
    TRANSFER_ENCODING "transfer-encoding"
    USER_AGENT "user-agent"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_means_the_same_however_it_is_written() {
        let name = HeaderName::from_bytes(b"X-Some-Key").unwrap();
        assert_eq!((name.as_str(), &name == "x-SOME-key"), ("x-some-key", true));
        for bad in ["", "a b", "a:", "é", "a\r\nb"] {
            assert!(HeaderName::from_bytes(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert_eq!("ETag".name().unwrap(), ETAG);
    }
    #[test]
    fn nothing_that_ends_a_line_can_be_said() {
        for bad in ["a\nb", "a\rb", "a\0", "\x7f", "\x1b[2J"] {
            assert!(HeaderValue::from_str(bad).is_err(), "{bad:?}");
        }
        let odd = HeaderValue::from_str("caffè\tcorretto").unwrap();
        assert!(odd.to_str().is_err() && odd == "caffè\tcorretto");
        let mut key = HeaderValue::from_static("abc");
        assert_eq!(format!("{key:?}"), "\"abc\"");
        key.set_sensitive(true);
        assert_eq!(
            (format!("{key:?}").as_str(), key.to_str()),
            ("(sensitive)", Ok("abc"))
        );
    }
    #[test]
    fn they_stay_in_the_order_they_came() {
        let mut all = HeaderMap::new();
        let say = |v: &'static str| HeaderValue::from_static(v);
        all.append(SET_COOKIE, say("a"));
        all.append(ETAG, say("e"));
        all.append(SET_COOKIE, say("b"));
        assert_eq!(all.get("Set-Cookie").unwrap(), &say("a"));
        assert_eq!(all.get_all("set-cookie").count(), 2);
        all.insert(SET_COOKIE, say("c"));
        all.insert(AGE, say("1"));
        let now: Vec<_> = all
            .iter()
            .map(|(n, v)| (n.as_str(), v.to_str().unwrap()))
            .collect();
        assert_eq!(now, [("set-cookie", "c"), ("etag", "e"), ("age", "1")]);
        all.remove(ETAG);
        assert!(!all.contains_key(ETAG) && all.len() == 2);
    }
}
