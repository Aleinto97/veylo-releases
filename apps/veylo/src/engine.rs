/// A part of the video the viewer may want to pass over, from the file's chapter names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SegmentKind {
    Intro,
    Recap,
    Credits,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub start: f64,
    pub end: f64,
}
/// A language code (ISO 639-1 or -2, with a region too, as players and the subtitle add-ons write
/// them) in English.
pub fn language_name(code: &str) -> String {
    let c = code.trim().to_lowercase().replace('_', "-");
    if let Some(name) = name_of(&c) {
        return name.into();
    }
    // "en-US", "es-419", "zh-Hant-TW": what the region changes, else the language alone.
    let mut parts = c.split('-');
    let (language, rest) = (parts.next().unwrap_or_default(), parts.collect::<Vec<_>>());
    let is = |names: &[&str]| rest.iter().any(|p| names.contains(p));
    // (Spanish that is not Spain's.)
    let elsewhere = matches!(language, "es" | "spa") && !rest.is_empty() && !is(&["es"]);
    if elsewhere {
        "Spanish (Latin America)".into()
    } else if matches!(language, "zh" | "chi" | "zho") && is(&["hant", "tw", "hk", "mo"]) {
        "Chinese (traditional)".into()
    } else if matches!(language, "pt" | "por") && is(&["br"]) {
        "Portuguese (Brazil)".into()
    } else {
        name_of(language).map_or_else(|| code.to_uppercase(), str::to_owned)
    }
}
fn name_of(code: &str) -> Option<&'static str> {
    Some(match code {
        "en" | "eng" => "English",
        "it" | "ita" => "Italian",
        "es" | "spa" => "Spanish",
        "fr" | "fre" | "fra" => "French",
        "de" | "ger" | "deu" => "German",
        "pt" | "por" => "Portuguese",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "zh" | "chi" | "zho" => "Chinese",
        "ru" | "rus" => "Russian",
        "nl" | "dut" | "nld" => "Dutch",
        "pl" | "pol" => "Polish",
        "sv" | "swe" => "Swedish",
        "da" | "dan" => "Danish",
        "no" | "nor" | "nob" | "nb" => "Norwegian",
        "fi" | "fin" => "Finnish",
        "tr" | "tur" => "Turkish",
        "ar" | "ara" => "Arabic",
        "hi" | "hin" => "Hindi",
        "el" | "gre" | "ell" => "Greek",
        "he" | "heb" => "Hebrew",
        "cs" | "cze" | "ces" => "Czech",
        "hu" | "hun" => "Hungarian",
        "ro" | "rum" | "ron" => "Romanian",
        "pb" | "pob" | "pt-br" => "Portuguese (Brazil)",
        "uk" | "ukr" => "Ukrainian",
        "bg" | "bul" => "Bulgarian",
        "hr" | "hrv" => "Croatian",
        "sr" | "srp" | "scc" => "Serbian",
        "sl" | "slv" => "Slovenian",
        "sk" | "slo" | "slk" => "Slovak",
        "et" | "est" => "Estonian",
        "lv" | "lav" => "Latvian",
        "lt" | "lit" => "Lithuanian",
        "fa" | "per" | "fas" => "Persian",
        "id" | "ind" => "Indonesian",
        "ms" | "may" | "msa" => "Malay",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "ca" | "cat" => "Catalan",
        "eu" | "baq" | "eus" => "Basque",
        "gl" | "glg" => "Galician",
        "is" | "ice" | "isl" => "Icelandic",
        "mk" | "mac" | "mkd" => "Macedonian",
        "sq" | "alb" | "sqi" => "Albanian",
        "bs" | "bos" => "Bosnian",
        "bn" | "ben" => "Bengali",
        "ta" | "tam" => "Tamil",
        "te" | "tel" => "Telugu",
        "ml" | "mal" => "Malayalam",
        "ur" | "urd" => "Urdu",
        "tl" | "tgl" | "fil" => "Filipino",
        "zt" | "zht" => "Chinese (traditional)",
        "ze" => "Chinese (bilingual)",
        "ea" | "spl" | "spn" => "Spanish (Latin America)",
        "ka" | "geo" | "kat" => "Georgian",
        "hy" | "arm" | "hye" => "Armenian",
        "km" | "khm" => "Khmer",
        "my" | "bur" | "mya" => "Burmese",
        "af" | "afr" => "Afrikaans",
        "sw" | "swa" => "Swahili",
        "kk" | "kaz" => "Kazakh",
        "mn" | "mon" => "Mongolian",
        "ne" | "nep" => "Nepali",
        "si" | "sin" => "Sinhala",
        "eo" | "epo" => "Esperanto",
        "ga" | "gle" => "Irish",
        "cy" | "wel" | "cym" => "Welsh",
        "la" | "lat" => "Latin",
        "und" | "" => "",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a track tagged with a region was called "ES-419".
    #[test]
    fn a_language_is_named_whatever_region_comes_with_it() {
        for (code, name) in [
            ("eng", "English"),
            ("en-US", "English"),
            ("EN_gb", "English"),
            ("es-419", "Spanish (Latin America)"),
            ("es-MX", "Spanish (Latin America)"),
            ("es-ES", "Spanish"),
            ("pt-BR", "Portuguese (Brazil)"),
            ("pt-PT", "Portuguese"),
            ("zh-Hant-TW", "Chinese (traditional)"),
            ("zh-Hans", "Chinese"),
            ("sr-Latn", "Serbian"),
            ("und", ""),
            ("", ""),
            ("qaa", "QAA"),
        ] {
            assert_eq!(language_name(code), name, "{code}");
        }
    }
}
