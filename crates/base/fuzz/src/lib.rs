//! What is asked of each part with any bytes: that it ends, and that what it says holds together.

use veylo_base::letters::{self, bidi, charset::Charset, tongue};
use veylo_base::pattern::{Pattern, Patterns};
use veylo_base::url::{form, Url};
use veylo_base::{base64, dates, inflate as packed, json as text};

/// Whatever is read is read again as the same from what is written of it.
pub fn json(data: &[u8]) {
    if let Ok(value) = text::from_slice::<text::Value>(data) {
        for written in [text::to_string(&value), text::to_string_pretty(&value)] {
            assert_eq!(text::from_str::<text::Value>(&written).unwrap(), value);
        }
    }
    let Ok(data) = std::str::from_utf8(data) else {
        return;
    };
    assert!(text::several(data).count() <= data.len() + 1);
    let _ = dates::read_from_http(data);
    for read in [base64::decode, base64::decode_for_links] {
        if let Some(bytes) = read(data) {
            assert_eq!(base64::decode(&base64::encode(&bytes)).unwrap(), bytes);
        }
    }
}
/// An address that was read is read as the same one again, also after a change; and a form says what was put in it.
pub fn url(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let (first, second) = text.split_once(' ').unwrap_or((&text, "../a?b#c"));
    let same = |url: &Url| {
        assert_eq!(Url::parse(url.as_str()).as_ref(), Ok(url), "{first:?} {second:?}");
        let _ = (url.host(), url.port_or_known_default(), url.to_file_path());
    };
    if let Ok(mut url) = Url::parse(first) {
        same(&url);
        if let Ok(next) = url.join(second) {
            same(&next);
        }
        if matches!(url.scheme(), "http" | "https") {
            url.push_steps([second, "x"]);
            same(&url);
            url.push_query([(second, first)]);
            assert_eq!(url.query_pairs().last(), Some((second.to_owned(), first.to_owned())));
            same(&url);
            url.set_path(second);
            url.drop_query();
            url.drop_fragment();
            same(&url);
        }
    }
    let pairs = [(first.to_owned(), second.to_owned()), (second.to_owned(), first.to_owned())];
    let written = form::written(pairs.iter().map(|(a, b)| (a, b)));
    assert!(form::read(&written).eq(pairs));
}
/// No more comes out than is wanted, and what we pack comes out as it was.
pub fn inflate(data: &[u8]) {
    const MOST: usize = 1 << 20;
    let bare = packed::bare(data, MOST).map(|(out, _)| out);
    for out in [bare, packed::zlib(data, MOST), packed::gzip(data, MOST)] {
        assert!(out.is_none_or(|out| out.len() <= MOST));
    }
    let again = packed::zlib(&packed::to_zlib(data), data.len());
    assert_eq!(again.as_deref(), Some(data));
}
/// Every page reads anything, and the parts of a line are all of it.
pub fn letters(data: &[u8]) {
    for charset in [
        Charset::Windows1250,
        Charset::Windows1258,
        Charset::ShiftJis,
        Charset::EucKr,
        Charset::Gb18030,
        Charset::Big5,
        tongue::page_of(data),
    ] {
        let text = charset.decode(data);
        let strict = charset.decode_strictly(data);
        assert!(strict.is_none_or(|strict| strict == text));
    }
    let line = String::from_utf8_lossy(data);
    let _ = letters::bare(&line).count();
    for from_right in [false, true] {
        let mut parts = bidi::as_seen(&line, from_right);
        parts.sort_by_key(|(part, _)| part.start);
        let end = parts.iter().fold(0, |end, (part, _)| {
            assert!(part.start == end && part.end > end);
            part.end
        });
        assert_eq!(end, line.len());
    }
}
/// One by one and all in one go find the same, and what is put in place of it leaves the rest as it is.
pub fn pattern(data: &[u8]) {
    const ALL: [&str; 6] = [
        r"(?i)\b(token|key)\s*[:=]\s*[\x22']?[^\s&,\x22'\}]+",
        r"(?i)(?:https?|ftp)://[^\s\x22<>]+",
        r"\b[A-Za-z0-9_\-]{32,}(\.[A-Za-z0-9_\-]{8,}){0,2}\b",
        r"(?i)\bS\d{1,2}[ ._-]?E\d{1,3}\b|\b\d{1,2}x\d{2,3}\b",
        r"((a)|b)+[^\d]é|^\W|\s$",
        r"(\d[\d.,]*)\s*([KMGT]i?B)\b",
    ];
    thread_local! {
        static READ: (Vec<Pattern>, Patterns) =
            (ALL.iter().map(|one| Pattern::new(one)).collect(), Patterns::new(&ALL));
    }
    let text = String::from_utf8_lossy(data);
    READ.with(|(single, all)| {
        let which = all.which(&text);
        for (i, one) in single.iter().enumerate() {
            let mut end = 0;
            let mut left = 0;
            for found in one.find_all(&text) {
                let range = found.range(0).unwrap();
                assert!(range.start >= end && found[0] == text[range.clone()]);
                left += range.start - end;
                end = range.end;
            }
            assert_eq!(which >> i & 1 == 1, one.is_match(&text));
            assert_eq!(one.replace_all(&text, "").len(), left + text.len() - end);
        }
    });
}
