use super::*;
use crate::inflate::crc_from;
use std::collections::HashMap;

/// Numbers nobody would guess, the same each time.
struct Dice(u64);
impl Dice {
    fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d);
        self.0 = self.0.wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) as usize % most
    }
    fn text(&mut self) -> String {
        let letters = [
            "a",
            "b",
            "name",
            "\"",
            "\\",
            "/",
            "\n",
            "\r",
            "\t",
            "\u{8}",
            "\u{c}",
            "\u{0}",
            "\u{1f}",
            "\u{7f}",
            "é",
            "\u{2028}",
            "😀",
            "{",
            "]",
            " ",
            "a longer piece of text of plain letters",
        ];
        let most = if self.below(9) == 0 { 40 } else { 5 };
        let many = self.below(most);
        (0..many)
            .map(|_| letters[self.below(letters.len())])
            .collect()
    }
    fn value(&mut self, deep: usize) -> Value {
        match self.below(if deep > 4 { 7 } else { 9 }) {
            0 => Value::Null,
            1 => json!(self.below(2) == 0),
            2 => json!(self.below(1000)),
            3 => match self.below(4) {
                0 => json!(-(self.below(1 << 31) as i64)),
                1 => json!(i64::MIN + self.below(9) as i64),
                2 => json!(u64::MAX - self.below(9) as u64),
                _ => json!((self.below(1 << 31) as u64) << self.below(32)),
            },
            4 => {
                let v =
                    f64::from_bits((self.below(1 << 31) as u64) << 33 | self.below(1 << 31) as u64);
                let near = self.below(100_000) as f64
                    / [1.0, 8.0, 10.0, 1e3, 1e-3, 1e9, 1e22][self.below(7)];
                json!(if self.below(2) == 0 { v } else { near })
            }
            5 | 6 => json!(self.text()),
            7 => (0..self.below(5)).map(|_| self.value(deep + 1)).collect(),
            _ => {
                let fields = (0..self.below(6)).map(|_| (self.text(), self.value(deep + 1)));
                fields.collect::<Vec<_>>().into_iter().collect()
            }
        }
    }
}
#[test]
fn what_is_written_is_read_again_and_as_it_was_always_written() {
    let mut dice = Dice(1);
    let mut proof = 0;
    for _ in 0..20_000 {
        let v = dice.value(0);
        let (line, page) = (to_string(&v), to_string_pretty(&v));
        assert_eq!(long(&v), line.len());
        assert_eq!(from_str::<Value>(&line).unwrap(), v, "{line}");
        assert_eq!(from_str::<Value>(&page).unwrap(), v, "{line}");
        proof = crc_from(proof, line.as_bytes());
        proof = crc_from(proof, page.as_bytes());
        assert_eq!((v.to_string(), format!("{v:#}")), (line, page));
    }
    // (The sum when each was compared with what `serde_json` writes.)
    assert_eq!(proof, 0xf626_974b);
}
/// What is damaged is refused where it was always refused, and what is not is the same as ever.
#[test]
fn a_damaged_text_is_refused_where_it_was_before() {
    let mut dice = Dice(2);
    let (mut good, mut bad) = (0, 0);
    let mut proof = 0;
    for round in 0..60_000 {
        let v = dice.value(0);
        let mut text = if round % 2 == 0 {
            to_string(&v)
        } else {
            to_string_pretty(&v)
        }
        .into_bytes();
        for _ in 0..dice.below(3) {
            let at = dice.below(text.len() + 1);
            let some = [
                &b"0"[..],
                b"1",
                b"-",
                b".",
                b"e",
                b"E+",
                b"\"",
                b"\\",
                b"\\u00",
                b"\\ud83d",
                b"\\ude00",
                b",",
                b":",
                b"[",
                b"]",
                b"{",
                b"}",
                b" ",
                b"\n",
                b"null",
                b"true",
                b"1e999",
                b"-0",
                b"01",
                b"\x01",
                b"\xff",
                b"/",
                b"NaN",
                b"'",
                b"\\/",
                b"\\x",
            ];
            match dice.below(4) {
                0 => text.truncate(at),
                1 if at < text.len() => drop(text.remove(at)),
                _ => drop(text.splice(at..at, some[dice.below(some.len())].iter().copied())),
            }
        }
        let ours = from_slice::<Value>(&text);
        match ours {
            Ok(_) => good += 1,
            Err(_) => bad += 1,
        }
        let ours = ours.map_or("refused".into(), |v| v.to_string());
        proof = crc_from(proof, ours.as_bytes());
    }
    // (The sum when `serde_json` refused the same ones, and read the others so.)
    assert_eq!(proof, 0xa163_e43d);
    assert!(good > 10_000 && bad > 10_000, "{good} {bad}");
}

#[test]
fn an_error_says_what_and_where() {
    let e = from_str::<Value>("{\n  \"a\": nothing\n}").unwrap_err();
    assert_eq!(
        e.to_string(),
        "something that is no value at line 2 column 8"
    );
    let e = from_str::<Value>("[1,2 ").unwrap_err();
    assert_eq!(e.to_string(), "an end inside of a value at line 1 column 6");
    let deep = "[".repeat(4000);
    assert!(from_str::<Value>(&deep).is_err());
    let deep = format!("{}{}", "[".repeat(100), "]".repeat(100));
    assert!(from_str::<Value>(&deep).is_ok());
    assert!(from_str::<HashMap<String, bool>>(r#"{"a":1}"#).is_err());
    assert_eq!(
        from_str::<HashMap<String, bool>>(r#"{"a":true}"#)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(from_str::<[String; 2]>(r#"["a","b"]"#).unwrap(), ["a", "b"]);
    assert!(from_str::<[String; 2]>(r#"["a"]"#).is_err());
    assert_eq!(from_str::<Value>("\u{feff}[]").unwrap(), json!([]));
}
#[test]
fn values_that_stand_one_behind_the_other_are_read_as_far_as_they_go() {
    let read = |text| several(text).map(Result::ok).collect::<Vec<_>>();
    assert_eq!(
        read("{} [1]\n2"),
        [Some(json!({})), Some(json!([1])), Some(json!(2))]
    );
    assert_eq!(read("{}{\"a\""), [Some(json!({})), None]);
    assert!(read("  ").is_empty());
}

#[test]
fn a_value_is_written_down_with_what_the_program_has() {
    let (id, seen, none) = (String::from("tt1"), [1i64, -2], None::<&str>);
    let key = "named";
    let more = json!({"x": true});
    let v = json!({
        "id": id, "seen": seen, "none": none, "null": null, (key): 1.5, "more": more, "sum": 1 + 2,
        "list": [null, [], {}, [1, {"a": [2]}], {"b": null}, id.len(), "text",], "pair": (1, "a"),
    });
    let told =
        r#"{"id":"tt1","list":[null,[],{},[1,{"a":[2]}],{"b":null},3,"text"],"more":{"x":true},"#;
    let told = format!(
        r#"{told}"named":1.5,"none":null,"null":null,"pair":[1,"a"],"seen":[1,-2],"sum":3}}"#
    );
    assert_eq!(v.to_string(), told);
    assert_eq!(
        json!({key.trim(): null, "a": 1}).to_string(),
        r#"{"a":1,"named":null}"#
    );
    assert_eq!(id, "tt1", "it was only looked at");
    assert_eq!(json!(f64::NAN), Value::Null);
    assert_eq!(json!([1, 2]).to_string(), "[1,2]");
}
#[test]
fn the_parts_of_a_value_are_reached_by_name_and_place() {
    let mut v = json!({"a": [1, {"b": "c"}], "n/m": 1, "f": 2.0, "i": -3});
    assert_eq!(v["a"][1]["b"].as_str(), Some("c"));
    assert!(v["x"][7]["y"].is_null() && v["a"]["b"].is_null());
    assert_eq!(v.pointer("/a/1/b"), Some(&json!("c")));
    assert_eq!(v.pointer("/n~1m"), Some(&json!(1)));
    assert!(v.pointer("a").is_none() && v.pointer("/a/x").is_none());
    assert_eq!(
        (v["f"].as_i64(), v["f"].as_f64(), v["i"].as_u64()),
        (None, Some(2.0), None)
    );
    assert!(
        v["a"][0] == 1 && v["f"] == 2.0 && v["i"] == -3 && v["a"][1]["b"] == "c" && v["f"] != 2
    );
    v["new"]["deeper"] = json!(1);
    v["a"][0] = Value::Null;
    assert_eq!(v["new"].take(), json!({"deeper": 1}));
    assert!(v["new"].is_null() && v["a"][0].is_null());
    *v.get_mut("f").unwrap() = "g".into();
    let map = v.as_object_mut().unwrap();
    assert_eq!(
        map.keys().collect::<Vec<_>>(),
        ["a", "f", "i", "n/m", "new"]
    );
    *map.entry("i").or_insert(json!(0)) = json!(4);
    map.entry("j").or_insert_with(|| json!(5));
    map.retain(|name, v| name != "a" && !v.is_null());
    assert_eq!(v.to_string(), r#"{"f":"g","i":4,"j":5,"n/m":1}"#);
}
/// Of two fields with one name the last one counts, wherever they stand.
#[test]
fn a_field_that_is_there_twice_is_the_last_one() {
    let v: Value = from_str(r#"{"b":1,"a":1,"b":2,"a":2,"b":3}"#).unwrap();
    assert_eq!(v.to_string(), r#"{"a":2,"b":3}"#);
    let mut map: Map<String, Value> = [("b".into(), json!(1)), ("a".into(), json!(2))]
        .into_iter()
        .collect();
    map.extend([("b".to_owned(), json!(9)), ("0".to_owned(), json!(0))]);
    assert_eq!(
        Value::Object(map.clone()).to_string(),
        r#"{"0":0,"a":2,"b":9}"#
    );
    assert_eq!(
        (
            map.remove("a"),
            map.remove("a"),
            map.insert("b".into(), json!(1))
        ),
        (Some(json!(2)), None, Some(json!(9)))
    );
    assert_eq!(map.len(), 2);
}
