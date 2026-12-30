use super::*;
use crate::inflate::crc_from;
use crate::json::{self, Value};

/// What somebody writes, where it stands, and what it is; nothing where it is no address.
const READ: &[(&str, &str, &str)] = &[
    (
        "",
        " HTTPS://User:Pa%20ss@EXAMPLE.com:443/a b/../c?q=ü#é ",
        "https://User:Pa%20ss@example.com/c?q=%C3%BC#%C3%A9",
    ),
    ("", "http:\\\\host\\path\\..\\x", "http://host/x"),
    ("", "https:host/x", "https://host/x"),
    ("", "http://ho\nst/\ta", "http://host/a"),
    ("", "https://h", "https://h/"),
    ("", "https://h?a=b'\"", "https://h/?a=b%27%22"),
    ("", "stremio://h/a?b'\"", "stremio://h/a?b'%22"),
    ("", "https://a@b@c/", "https://a%40b@c/"),
    ("", "https://h:/", "https://h/"),
    ("", "https://h:0080/", "https://h:80/"),
    ("", "https://h:65536/", ""),
    ("", "https://h:8a/", ""),
    ("", "https://user@/x", ""),
    ("", "https:///", ""),
    ("", "//host/x", ""),
    ("", "1a://x", ""),
    ("", "https://127.1/", "https://127.0.0.1/"),
    ("", "https://0x7f.0.0.0x1./", "https://127.0.0.1/"),
    ("", "https://0300.0.0x201/", "https://192.0.2.1/"),
    ("", "https://4294967295/", "https://255.255.255.255/"),
    ("", "https://4294967296/", ""),
    ("", "https://1.2.3.4.5/", ""),
    ("", "https://a.1/", ""),
    ("", "https://1.a/", "https://1.a/"),
    (
        "",
        "https://[::FFFF:127.0.0.1]:8/",
        "https://[::ffff:7f00:1]:8/",
    ),
    ("", "https://[1:0:0:2:0:0:0:3]/", "https://[1:0:0:2::3]/"),
    (
        "",
        "https://[1:0:2:3:4:5:6:7]/",
        "https://[1:0:2:3:4:5:6:7]/",
    ),
    ("", "https://[::1/", ""),
    ("", "https://[::1%25eth0]/", ""),
    ("", "https://a%41b%2ec/", "https://aab.c/"),
    ("", "https://a b/", ""),
    ("", "https://a%00b/", ""),
    (
        "",
        "https://Bücher.example/",
        "https://xn--bcher-kva.example/",
    ),
    (
        "",
        "https://例え。テスト/",
        "https://xn--r8jz45g.xn--zckzah/",
    ),
    (
        "",
        "https://президент.рф/",
        "https://xn--d1abbgf6aiiy.xn--p1ai/",
    ),
    ("", "https://１２７.0.0.1/", "https://127.0.0.1/"),
    ("", "https://a\u{200b}b/", "https://ab/"),
    ("", "https://a\u{202e}b/", ""),
    (
        "",
        "magnet:?xt=urn:btih:ABC&dn=a b",
        "magnet:?xt=urn:btih:ABC&dn=a%20b",
    ),
    ("", "mailto:a@b c", "mailto:a@b c"),
    (
        "",
        "stremio:///detail/movie/tt1",
        "stremio:///detail/movie/tt1",
    ),
    ("", "x:/..//a", "x:/.//a"),
    ("", "file:///C|/x/../..", "file:///C:/"),
    ("", "file://localhost/x", "file:///x"),
    ("", "file://srv/x", "file://srv/x"),
    ("https://u:p@h:8/a/b?q#f", "", "https://u:p@h:8/a/b?q"),
    ("https://u:p@h:8/a/b?q#f", "#g", "https://u:p@h:8/a/b?q#g"),
    ("https://u:p@h:8/a/b?q#f", "?r", "https://u:p@h:8/a/b?r"),
    ("https://u:p@h:8/a/b?q#f", "c", "https://u:p@h:8/a/c"),
    ("https://u:p@h:8/a/b?q#f", "../../c/.", "https://u:p@h:8/c/"),
    ("https://u:p@h:8/a/b?q#f", "%2E%2e/%2e", "https://u:p@h:8/"),
    ("https://u:p@h:8/a/b?q#f", "/c", "https://u:p@h:8/c"),
    ("https://u:p@h:8/a/b?q#f", "//i/c", "https://i/c"),
    ("https://u:p@h:8/a/b?q#f", "\\\\i\\c", "https://i/c"),
    ("https://u:p@h:8/a/b?q#f", "https:c", "https://u:p@h:8/a/c"),
    ("https://u:p@h:8/a/b?q#f", "http:c", "http://c/"),
    ("https://u:p@h:8/a/b?q#f", "x:y", "x:y"),
    ("stremio://h", "a", "stremio://h/a"),
    ("mailto:a", "#b", "mailto:a#b"),
    ("mailto:a", "b", ""),
    ("file:///C:/a/b", "/c", "file:///C:/c"),
    ("file:///C:/a/b", "../../../c", "file:///C:/c"),
    ("file:///a/b", "C|/c", "file:///C:/c"),
];
fn read_at(base: &str, text: &str) -> String {
    let read = match base {
        "" => Url::parse(text),
        base => Url::parse(base).unwrap().join(text),
    };
    read.map(String::from).unwrap_or_default()
}

#[test]
fn addresses_are_read_as_the_standard_says() {
    for (base, text, is) in READ {
        assert_eq!(read_at(base, text), *is, "{text:?} at {base:?}");
        // What is written is read as the same.
        assert!(is.is_empty() || Url::parse(is).unwrap().as_str() == *is);
    }
    // The browsers' own 987 (WPT, `url/resources/urltestdata.json`), if somebody has them.
    let Ok(all) = std::env::var("VEYLO_URL_TESTS") else {
        return;
    };
    let all: Value = json::from_str(&std::fs::read_to_string(all).unwrap()).unwrap();
    let (mut right, mut wrong) = (0, 0);
    let all = all.as_array().unwrap().iter();
    for test in all.filter(|test| test["input"].is_string()) {
        let (base, input) = (test["base"].as_str(), test["input"].as_str().unwrap());
        let is = read_at(base.unwrap_or_default(), input);
        if is == test["href"].as_str().unwrap_or_default() {
            right += 1;
        } else {
            wrong += 1;
            println!("{input:?} at {base:?}: {is:?}, not {}", test["href"]);
        }
    }
    println!("{right} right, {wrong} not");
}
/// Texts of pieces that mean something, with the schemes of the web: the sum when each was compared with what the
/// library read that was here before, part by part.
#[test]
fn addresses_of_the_web_are_read_as_ever() {
    const PIECES: [&str; 72] = [
        "http:",
        "https:",
        "HTTPS:",
        "ftp:",
        "ws:",
        ":",
        "/",
        "//",
        "\\",
        "\\\\",
        "?",
        "#",
        "@",
        ":",
        "[",
        "]",
        "[::1]",
        "[1:2::ffff:1.2.3.4]",
        "[::ffff:127.0.0.1]",
        "127.0.0.1",
        "0x7f.1",
        "127.1",
        "1.2.3",
        "256.1.1.1",
        "4294967295",
        "4294967296",
        "0300.0250.1",
        "1.2.3.4.",
        "localhost",
        "example.com",
        "EXAMPLE.Com",
        "a..b",
        "x_y-z",
        "bücher.example",
        ".",
        "..",
        "%2e",
        "%2E%2e",
        "C|",
        "file.mkv",
        "a b",
        "é",
        "日本",
        "😀",
        "%",
        "%zz",
        "%41",
        "%2F",
        "%C3%A9",
        "+",
        "&",
        "=",
        ";",
        "'",
        "\"",
        "<",
        ">",
        "`",
        "{",
        "}",
        "|",
        "^",
        "~",
        "\t",
        "\n",
        " ",
        "\0",
        "\u{7f}",
        "443",
        "65536",
        "user",
        "k=v+w%20x",
    ];
    let mut dice = 1u64;
    let mut below = |most: usize| {
        dice = dice
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(0x1405_7b7e_f767_814f);
        (dice >> 33) as usize % most
    };
    let bases = [
        "",
        "",
        "http://user:pass@host.example:8080/a/b/c?q=1#f",
        "https://h/",
    ];
    let mut sum = 0;
    let mut good = 0;
    for _ in 0..60_000 {
        let base = bases[below(4)];
        let text: String = (0..1 + below(8))
            .map(|_| PIECES[below(PIECES.len())])
            .collect();
        let text = if base.is_empty() {
            format!("{}{text}", ["http://", "https://", "ws://"][below(3)])
        } else {
            text
        };
        let is = read_at(base, &text);
        good += usize::from(!is.is_empty());
        if let Ok(url) = Url::parse(&is) {
            let parts = (
                url.scheme(),
                url.username(),
                url.password(),
                url.host(),
                url.port(),
                url.path(),
                url.query(),
                url.fragment(),
            );
            sum = crc_from(sum, format!("{parts:?}").as_bytes());
        }
        sum = crc_from(sum, is.as_bytes());
    }
    assert_eq!((good, sum), (36_549, 0x62c2_a767));
}
#[test]
fn an_address_is_changed_part_by_part() {
    let change = |url: &str, with: &dyn Fn(&mut Url)| {
        let mut url = Url::parse(url).unwrap();
        with(&mut url);
        assert_eq!(Url::parse(url.as_str()).unwrap(), url);
        String::from(url)
    };
    let steps = ["subtitles", "a/b?c#d", "é%", ".."];
    let step = |url: &mut Url| url.push_steps(steps);
    assert_eq!(
        change("https://h/x/", &step),
        "https://h/x/subtitles/a%2Fb%3Fc%23d/%C3%A9%25"
    );
    assert_eq!(
        change("https://h?q", &step),
        "https://h/subtitles/a%2Fb%3Fc%23d/%C3%A9%25?q"
    );
    let ask = |url: &mut Url| url.push_query([("a b", "c&d"), ("e", "ü+")]);
    assert_eq!(
        change("https://h/x?y=1#z", &ask),
        "https://h/x?y=1&a+b=c%26d&e=%C3%BC%2B#z"
    );
    assert_eq!(
        change("https://h/x", &ask),
        "https://h/x?a+b=c%26d&e=%C3%BC%2B"
    );
    assert_eq!(
        change("https://h/x?y#z", &|url| url.set_path("a/../b?c")),
        "https://h/b%3Fc?y#z"
    );
    assert_eq!(change("https://h/x?y#z", &Url::drop_query), "https://h/x#z");
    assert_eq!(
        change("https://h/x?y#z", &Url::drop_fragment),
        "https://h/x?y"
    );
    let url = Url::parse("https://h/a/b%20c?a=1&b=x+y%26&&c#a=2").unwrap();
    let pairs = [("a", "1"), ("b", "x y&"), ("c", "")].map(|(a, b)| (a.to_owned(), b.to_owned()));
    assert_eq!(url.query_pairs().collect::<Vec<_>>(), pairs);
    assert_eq!(
        url.path_segments().unwrap().collect::<Vec<_>>(),
        ["a", "b%20c"]
    );
    let same = |other: &str| url.is_same_origin(&Url::parse(other).unwrap());
    assert!(same("https://user@H:443/") && !same("http://h/") && !same("https://h:8/"));
    assert!(!Url::parse("file:///a")
        .unwrap()
        .is_same_origin(&Url::parse("file:///a").unwrap()));
}
#[test]
fn a_file_has_an_address() {
    let folder = std::env::temp_dir().join("Ein Ördner #1");
    let file = folder.join("a%b?.mkv");
    let url = Url::of_file(&file, false).unwrap();
    assert!(
        url.as_str().starts_with("file:///")
            && url
                .as_str()
                .ends_with("/Ein%20%C3%96rdner%20%231/a%25b%3F.mkv")
    );
    assert_eq!(url.to_file_path(), Some(file.clone()));
    let inside = Url::of_file(&folder, true)
        .unwrap()
        .join("a%25b%3F.mkv")
        .unwrap();
    assert_eq!(inside.to_file_path(), Some(file));
    assert!(Url::of_file(Path::new("a/b"), false).is_none());
    assert!(Url::parse("file://srv/x").unwrap().to_file_path().is_none());
    assert!(Url::parse("https://h/x").unwrap().to_file_path().is_none());
}
