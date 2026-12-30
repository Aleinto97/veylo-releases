//! Hosts: names, and addresses in numbers.

use super::percent::{self, Keep};
use super::NoUrl;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Who is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host<'t> {
    Domain(&'t str),
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}
impl<'t> Host<'t> {
    /// What a host is that was read before.
    pub(super) fn of(host: &'t str, is_special: bool) -> Self {
        let inside = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'));
        if let Some(ip) = inside.and_then(|ip| ip.parse().ok()) {
            return Self::Ipv6(ip);
        }
        let ip = host.parse().ok().filter(|_| is_special);
        ip.map_or(Self::Domain(host), Self::Ipv4)
    }
}

const WRONG: NoUrl = NoUrl("invalid domain character");

/// A host as it is written down in the end.
pub fn read(host: &str, is_special: bool) -> Result<String, NoUrl> {
    if let Some(ip) = host.strip_prefix('[') {
        let ip = ip
            .strip_suffix(']')
            .and_then(v6)
            .ok_or(NoUrl("invalid IPv6 address"))?;
        return Ok(format!("[{}]", written_v6(ip)));
    }
    // (What would be read as something else in an address.)
    let never = |b: u8| {
        matches!(
            b,
            0 | b'\t'
                | b'\n'
                | b'\r'
                | b' '
                | b'#'
                | b'/'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'^'
                | b'|'
        )
    };
    if !is_special {
        if host.bytes().any(never) {
            return Err(WRONG);
        }
        return Ok(percent::written(host, Keep::Opaque));
    }
    let name = String::from_utf8(percent::read(host)).map_err(|_| WRONG)?;
    let name = plain(&name)?;
    if name.is_empty() {
        return Err(NoUrl("empty host"));
    }
    if name
        .bytes()
        .any(|b| never(b) || b == b'%' || b.is_ascii_control())
    {
        return Err(WRONG);
    }
    // A name whose last part is a number has to be an address.
    let end = name.strip_suffix('.').unwrap_or(&name);
    let last = end.rsplit('.').next().unwrap_or(end);
    let is_number =
        !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) || number(last).is_some();
    if !is_number {
        return Ok(name);
    }
    let ip = v4(end).ok_or(NoUrl("invalid IPv4 address"))?;
    Ok(ip.to_string())
}

/// A name in plain letters: small ones, and each part in any other script as `xn--` and what it is in the letters
/// everybody has.
fn plain(name: &str) -> Result<String, NoUrl> {
    if name.is_ascii() {
        return Ok(name.to_ascii_lowercase());
    }
    // (Points of other scripts are points, and letters as wide as Chinese ones are plain ones.)
    let small = name
        .chars()
        .filter(|c| !matches!(c, '\u{ad}' | '\u{200b}' | '\u{2060}' | '\u{feff}'))
        .map(|c| match c {
            '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            c => c,
        });
    let small: String = small.flat_map(char::to_lowercase).collect();
    let parts = small.split('.').map(|part| {
        if part.is_ascii() {
            return Ok(part.to_owned());
        }
        // What nobody sees is refused, and a mark that stands for itself: it would have to be put together with its
        // letter first. (Signs that only look like letters stay what they are. No such name leads anywhere, and
        // none is taken for another one.)
        let is_hidden = |c: char| {
            let of_format = matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202f}' | '\u{205f}'..='\u{206f}');
            let of_nobody = matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{fdd0}'..='\u{fdef}' | '\u{fff0}'..='\u{ffff}' | '\u{e0000}'..);
            let is_mark = ('\u{300}'..'\u{370}').contains(&c);
            of_format || of_nobody || is_mark || c.is_whitespace() || c.is_control()
        };
        let begins_odd = part.starts_with("xn--") || part.starts_with(crate::letters::is_mark);
        if begins_odd || part.chars().any(is_hidden) {
            return Err(WRONG);
        }
        Ok(format!("xn--{}", punycode(part).ok_or(WRONG)?))
    });
    Ok(parts.collect::<Result<Vec<_>, _>>()?.join("."))
}
/// Letters of any script by those of a name (RFC 3492): first the plain ones, then where the others go between them.
fn punycode(part: &str) -> Option<String> {
    let mut out: String = part.chars().filter(char::is_ascii).collect();
    let plain = out.len() as u32;
    if plain > 0 {
        out.push('-');
    }
    let letters: Vec<u32> = part.chars().map(u32::from).collect();
    let (mut from, mut delta, mut bias, mut done) = (0x80, 0u32, 72, plain);
    while (done as usize) < letters.len() {
        let next = letters.iter().copied().filter(|c| *c >= from).min()?;
        delta = delta.checked_add((next - from).checked_mul(done + 1)?)?;
        from = next;
        for c in &letters {
            if *c < from {
                delta = delta.checked_add(1)?;
            }
            if *c != from {
                continue;
            }
            // A number in as many digits as it takes, each saying whether another one comes.
            let mut left = delta;
            for k in (36..).step_by(36) {
                let least = (k as u32).saturating_sub(bias).clamp(1, 26);
                let digit = if left < least {
                    left
                } else {
                    least + (left - least) % (36 - least)
                };
                out.push(char::from(
                    b"abcdefghijklmnopqrstuvwxyz0123456789"[digit as usize],
                ));
                if left < least {
                    break;
                }
                left = (left - least) / (36 - least);
            }
            // The next one will be about as large.
            delta /= if done == plain { 700 } else { 2 };
            done += 1;
            delta += delta / done;
            let mut k = 0;
            while delta > 35 * 26 / 2 {
                delta /= 35;
                k += 36;
            }
            bias = k + 36 * delta / (delta + 38);
            delta = 0;
        }
        delta += 1;
        from += 1;
    }
    Some(out)
}

/// A number as C writes one: `0x7f`, `0177`, `127`.
fn number(text: &str) -> Option<u32> {
    let (digits, base) = match text.as_bytes() {
        [] => return None,
        [b'0', b'x' | b'X', ..] => (&text[2..], 16),
        [b'0', _, ..] => (&text[1..], 8),
        _ => (text, 10),
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|c| c.is_digit(base)) {
        return None;
    }
    // (More than there can be is too much, but a number.)
    Some(
        u64::from_str_radix(digits, base)
            .ok()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(u32::MAX),
    )
}
fn v4(text: &str) -> Option<Ipv4Addr> {
    let parts: Vec<u32> = text.split('.').map(number).collect::<Option<_>>()?;
    let (last, first) = parts.split_last()?;
    if first.len() > 3 || first.iter().any(|part| *part > 255) {
        return None;
    }
    // The last one stands for all that are not there.
    let room = 4 - first.len() as u32;
    if u64::from(*last) >= 1 << (8 * room) {
        return None;
    }
    // (4,294,967,295 itself is an address too, but for what is more than it.)
    let too_much = text.rsplit('.').next().is_some_and(is_too_much);
    let ip = first
        .iter()
        .zip([24, 16, 8])
        .fold(*last, |ip, (part, by)| ip | part << by);
    (!too_much).then(|| ip.into())
}
fn is_too_much(text: &str) -> bool {
    let (digits, base) = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&text[2..], 16),
        [b'0', _, ..] => (&text[1..], 8),
        _ => (text, 10),
    };
    !digits.is_empty() && !u64::from_str_radix(digits, base).is_ok_and(|v| v <= u32::MAX.into())
}
/// (The library's own reader knows all forms but one: a zone, which has no place in an address.)
fn v6(text: &str) -> Option<Ipv6Addr> {
    text.parse().ok()
}
/// Without the numbers of an older address in it, which the library writes in their own way.
fn written_v6(ip: Ipv6Addr) -> String {
    let parts = ip.segments();
    // The longest run of nothing, if it is longer than one, is left out.
    let mut longest = 0..0;
    let mut from = 0;
    for (i, part) in parts.iter().enumerate() {
        if *part != 0 {
            from = i + 1;
        } else if i + 1 - from > longest.len().max(1) {
            longest = from..i + 1;
        }
    }
    let written = |parts: &[u16]| {
        parts
            .iter()
            .map(|part| format!("{part:x}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    match longest.is_empty() {
        true => written(&parts),
        false => format!(
            "{}::{}",
            written(&parts[..longest.start]),
            written(&parts[longest.end..])
        ),
    }
}
