//! Text encoding detection for subtitle files that are not UTF-8: UTF-16
//! without a byte order mark, the Windows single-byte code pages and the
//! East Asian multi-byte encodings. A heuristic: it looks at how plausible
//! the decoded letters are, not at a language the file never declares.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{
    Encoding, BIG5, EUC_KR, GB18030, ISO_8859_13, ISO_8859_2, ISO_8859_4, SHIFT_JIS, WINDOWS_1250,
    WINDOWS_1251, WINDOWS_1253, WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257,
    WINDOWS_1258,
};

/// How many bytes of a file the detection looks at.
const SAMPLE: usize = 256 * 1024;

/// Whether `bytes` (no byte order mark) look like UTF-16 text: mostly ASCII
/// letters, so one byte of each pair is zero. `Some(true)` for little
/// endian, `Some(false)` for big endian.
pub(super) fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    let sample = &bytes[..bytes.len().min(SAMPLE) & !1];
    let pairs = sample.len() / 2;
    if pairs < 4 {
        return None;
    }
    let (mut zero_even, mut zero_odd) = (0usize, 0usize);
    for pair in sample.chunks_exact(2) {
        zero_even += usize::from(pair[0] == 0);
        zero_odd += usize::from(pair[1] == 0);
    }
    if zero_odd * 10 >= pairs * 6 && zero_even * 20 <= pairs {
        Some(true)
    } else if zero_even * 10 >= pairs * 6 && zero_odd * 20 <= pairs {
        Some(false)
    } else {
        None
    }
}

/// `bytes` as UTF-8 when nearly all of it is: a few stray bytes (a Latin-1
/// credit line in a merged file, a file cut short) must not turn every other
/// accent into rubbish. A stray byte reads as Windows-1252. `None` when the
/// text beyond ASCII is not clearly UTF-8.
pub(super) fn damaged_utf8(bytes: &[u8]) -> Option<String> {
    let (mut good, mut bad) = (0usize, 0usize);
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        good += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        text.push_str(chunk.valid());
        match chunk.invalid() {
            [] => {}
            [byte] => {
                bad += 1;
                text.push(super::windows_1252(*byte));
            }
            // The start of a character that was cut off.
            _ => {
                bad += 1;
                text.push('\u{FFFD}');
            }
        }
    }
    // Legacy text only hits upon a valid sequence now and then.
    (good >= 4 * bad).then_some(text)
}

/// Letters that are frequent in a code page's languages and tell it apart
/// from the other pages reading the same bytes (detection only).
fn telltale(encoding: &'static Encoding) -> &'static str {
    if encoding == WINDOWS_1251 {
        "оеаинтсрвл"
    } else if encoding == WINDOWS_1253 {
        "αοιετσνηάέίό"
    } else if encoding == WINDOWS_1255 {
        "יוהאלמרבנת"
    } else {
        "اليمونهرتب"
    }
}

/// How many of the high bytes of `sample` read as `encoding`'s telltale
/// letters, and their share of all high bytes.
fn telltale_share(encoding: &'static Encoding, sample: &[u8], high: usize) -> (usize, f64) {
    let (text, _) = encoding.decode_without_bom_handling(sample);
    let letters = telltale(encoding);
    let hits = text
        .chars()
        .filter(|c| !c.is_ascii() && letters.contains(*c))
        .count();
    (hits, hits as f64 / high as f64)
}

/// The legacy encoding `bytes` (not valid UTF-8, no byte order mark) most
/// plausibly use; `None` when nothing stands out, which means
/// Windows-1252.
pub(super) fn legacy_encoding(bytes: &[u8]) -> Option<&'static Encoding> {
    let sample = &bytes[..bytes.len().min(SAMPLE)];
    let high = sample.iter().filter(|&&b| b >= 0x80).count();
    if high == 0 {
        return None;
    }
    let letters = sample.iter().filter(|b| b.is_ascii_alphabetic()).count();

    if high * 100 >= (high + letters) * 40 {
        // Most letters are high bytes: a non-Latin script in a single-byte
        // page, or East Asian text in a multi-byte one.
        let mut best: Option<(&'static Encoding, f64)> = None;
        for encoding in [WINDOWS_1251, WINDOWS_1253, WINDOWS_1255, WINDOWS_1256] {
            let (hits, share) = telltale_share(encoding, sample, high);
            if hits >= 2 && best.is_none_or(|(_, b)| share > b) {
                best = Some((encoding, share));
            }
        }
        if let Some((encoding, _)) = best.filter(|&(_, s)| s >= 0.35) {
            return Some(encoding);
        }
        if let Some(encoding) = cjk_encoding(sample) {
            return Some(encoding);
        }
    }

    // Latin scripts share most of their bytes: which letters stand beside which tells them apart.
    // (Not without a few of them: a name or two in an English film may be of any language.)
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(sample, true);
    let guess = detector.guess(None, Utf8Detection::Deny);
    let latin = [
        WINDOWS_1250,
        ISO_8859_2,
        WINDOWS_1254,
        WINDOWS_1257,
        WINDOWS_1258,
        ISO_8859_4,
        ISO_8859_13,
    ];
    (latin.contains(&guess)).then_some(guess)
}

/// CJK punctuation and full-width forms, which Asian text is full of.
fn is_cjk_punctuation(c: char) -> bool {
    matches!(c as u32, 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF) || is_cjk_punctuation(c)
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0xFF66..=0xFF9F)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3 | 0x3130..=0x318F) || is_cjk_punctuation(c)
}

fn cjk_encoding(sample: &[u8]) -> Option<&'static Encoding> {
    // (encoding, accepts) in order of preference when several decode.
    let decode = |encoding: &'static Encoding| {
        encoding
            .decode_without_bom_handling_and_without_replacement(sample)
            .map(|t| t.into_owned())
    };
    let ratio = |text: &str, class: fn(char) -> bool| {
        let (mut total, mut hits) = (0usize, 0usize);
        for c in text.chars().filter(|c| !c.is_ascii() && !c.is_whitespace()) {
            total += 1;
            hits += usize::from(class(c));
        }
        (total, hits)
    };
    if let Some(text) = decode(SHIFT_JIS) {
        let (total, kana_or_han) = ratio(&text, |c| is_kana(c) || is_han(c));
        let kana = text
            .chars()
            .filter(|&c| is_kana(c) && !is_cjk_punctuation(c))
            .count();
        if total >= 2 && kana > 0 && kana_or_han * 100 >= total * 95 {
            return Some(SHIFT_JIS);
        }
    }
    if let Some(text) = decode(EUC_KR) {
        let (total, hangul) = ratio(&text, is_hangul);
        if total >= 2 && hangul * 100 >= total * 90 {
            return Some(EUC_KR);
        }
    }
    let gb = decode(GB18030);
    let big5 = decode(BIG5);
    let han_ok = |text: &Option<String>| {
        text.as_ref().is_some_and(|t| {
            let (total, hits) = ratio(t, is_han);
            total >= 2 && hits * 100 >= total * 95
        })
    };
    match (han_ok(&gb), han_ok(&big5)) {
        (true, true) => {
            // Both decode: GB text has both bytes of most pairs in
            // 0xA1..=0xFE; Big5 text often has a trail byte below 0x7F.
            let low_trails = sample
                .windows(2)
                .filter(|w| w[0] >= 0xA1 && (0x40..=0x7E).contains(&w[1]))
                .count();
            Some(if low_trails * 10 >= sample.len() / 20 {
                BIG5
            } else {
                GB18030
            })
        }
        (true, false) => Some(GB18030),
        (false, true) => Some(BIG5),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subs::decode_text;

    fn srt(text: &str) -> String {
        format!("1\n00:00:01,000 --> 00:00:03,000\n{text}\n\n2\n00:00:04,000 --> 00:00:06,000\n{text}\n")
    }

    fn encoded(encoding: &'static Encoding, text: &str) -> Vec<u8> {
        let (bytes, _, unmappable) = encoding.encode(text);
        assert!(!unmappable, "{text:?}");
        bytes.into_owned()
    }

    #[test]
    fn utf16_without_a_bom_is_found() {
        let text = srt("Hello there, general");
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(utf16_without_bom(&le), Some(true));
        assert_eq!(utf16_without_bom(&be), Some(false));
        assert_eq!(decode_text(&le), text);
        assert_eq!(decode_text(&be), text);
        assert_eq!(utf16_without_bom(text.as_bytes()), None);
        assert_eq!(utf16_without_bom(b"ab"), None);
    }

    #[test]
    fn legacy_code_pages_are_told_apart() {
        let cases: [(&'static Encoding, &str); 8] = [
            (
                WINDOWS_1251,
                "Привет, как дела? Это тестовый субтитр для проверки.",
            ),
            (
                WINDOWS_1250,
                "Zażółć gęślą jaźń, święty Mikołaju, dobry wieczór.",
            ),
            (
                WINDOWS_1253,
                "Καλημέρα κόσμε, αυτό είναι ένας υπότιτλος δοκιμής.",
            ),
            (
                SHIFT_JIS,
                "こんにちは、これはテスト用の字幕です。ありがとう。",
            ),
            (EUC_KR, "안녕하세요, 이것은 시험용 자막입니다. 감사합니다."),
            (GB18030, "你好，这是一个测试字幕。谢谢你的观看，再见。"),
            (BIG5, "你好，這是一個測試字幕。謝謝你的觀看，再見。"),
            (
                WINDOWS_1254,
                "Günaydın, bu bir deneme altyazısıdır; çok teşekkürler.",
            ),
        ];
        for (encoding, text) in cases {
            let file = srt(text);
            let bytes = encoded(encoding, &file);
            assert!(std::str::from_utf8(&bytes).is_err() || file.is_ascii());
            assert_eq!(decode_text(&bytes), file, "{}", encoding.name());
        }
    }

    /// Regression: these were read as Western text: "Pøíliš žluouèký kùò".
    #[test]
    fn the_languages_of_central_europe_are_told_from_the_western_ones() {
        for text in [
            "Příliš žluťoučký kůň úpěl ďábelské ódy, ještě že tě mám. Děkuji, to nic.",
            "Kde si bol? Čakám ťa už hodinu, prečo si mi nezavolal? Všetko je v poriadku, ďakujem.",
            "Őrült űrhajós, jó estét kívánok. Hol voltál? Már egy órája várok rád, köszönöm szépen.",
            "Unde ai fost? Te aştept de o oră. Mulţumesc, nu-i nimic, îţi spun mâine dimineaţă.",
            "Čekam te već sat vremena, zašto me nisi nazvao? Sve je u redu, đavo ga odnio.",
            "Zażółć gęślą jaźń, święty Mikołaju, dobry wieczór.",
        ] {
            let file = srt(text);
            assert_eq!(decode_text(&encoded(WINDOWS_1250, &file)), file);
        }
        for text in [
            "Hvar varstu? Ég er búinn að bíða í klukkutíma. Það er allt í lagi, þakka þér fyrir.",
            "¿Dónde estabas? Llevo una hora esperándote. Mañana será otro día, señor.",
            "Perché è così, più o meno? Non lo so, però verrà lunedì. Sì, papà.",
            "Où étais-tu ? Je t'attends depuis une heure, ça va. À bientôt, mon garçon.",
            "Wo warst du? Ich warte schon über eine Stunde. Schönes Wochenende, großer Bär.",
            "Onde estavas? Não sei, está tudo bem, até amanhã. Obrigação é obrigação.",
            "Var var du? Jag har väntat på dig länge. Det är ingen fara, hör du mig?",
            "Hvor var du? Jeg har ventet på dig længe, det gør ikke noget. Værsgo.",
        ] {
            let file = srt(text);
            let bytes = encoded(encoding_rs::WINDOWS_1252, &file);
            assert_eq!(decode_text(&bytes), file);
        }
    }

    #[test]
    fn a_stray_byte_does_not_garble_a_utf8_file() {
        let line = "Perché è così, più o meno";
        let mut bytes = srt(line).into_bytes();
        bytes.extend(b"\n3\n00:00:07,000 --> 00:00:08,000\nTradotto da Nicol\xF2\n");
        // Cut in the middle of a character.
        bytes.extend(b"\n4\n00:00:09,000 --> 00:00:10,000\nFin\xE2\x80");
        let text = decode_text(&bytes);
        assert_eq!(text.matches(line).count(), 2, "{text}");
        assert!(text.contains("Tradotto da Nicolò\n"), "{text}");
        assert!(text.ends_with("Fin\u{FFFD}"), "{text}");
    }

    #[test]
    fn western_text_stays_windows_1252() {
        let file = srt("Il était une fois, à Noël, un garçon très âgé.");
        let bytes = encoded(encoding_rs::WINDOWS_1252, &file);
        assert_eq!(legacy_encoding(&bytes), None);
        assert_eq!(decode_text(&bytes), file);
        // Pure ASCII has nothing to detect.
        assert_eq!(legacy_encoding(b"plain ascii"), None);
    }
}
