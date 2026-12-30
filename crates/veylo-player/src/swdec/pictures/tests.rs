//! Small pictures that other people's programs made of one scene (`samples/make.sh`), whole and damaged; and what we
//! write ourselves.

use super::*;
use crate::robust::{hammer, Rng};

/// A name, the picture it is of ([`SCENE`], or [`CLEAR`]), how far off it may be in the mean (in hundredths), and a
/// sum over all its bytes.
struct Sample(&'static str, &'static [u8], &'static [u8], u64, u64);
macro_rules! sample {
    ($name:literal, $of:ident, $far:literal, $sum:literal) => {
        Sample(
            $name,
            include_bytes!(concat!("samples/", $name)),
            $of,
            $far,
            $sum,
        )
    };
}
const SCENE: &[u8] = include_bytes!("samples/scene.png");
const CLEAR: &[u8] = include_bytes!("samples/clear.png");
const SAMPLES: [Sample; 24] = [
    sample!("scene.png", SCENE, 0, 0x6ad9_bd06_c2bd_89c1),
    sample!("clear.png", CLEAR, 0, 0x6411_e84e_573b_a922),
    // Light and colour in full, half as much of it both ways, across, and down.
    sample!("full.jpg", SCENE, 250, 0x0967_5338_d0d5_b57a),
    sample!("halves.jpg", SCENE, 500, 0x4735_d5ed_d25e_8eb4),
    sample!("across.jpg", SCENE, 400, 0x3211_2e95_d8db_b82d),
    sample!("down.jpg", SCENE, 450, 0x1568_0430_c7f9_64e3),
    // In several passes, and each part in one of its own.
    sample!("passes.jpg", SCENE, 500, 0x4735_d5ed_d25e_8eb4),
    sample!("apart.jpg", SCENE, 500, 0x4735_d5ed_d25e_8eb4),
    sample!("rgb.jpg", SCENE, 100, 0x029b_7b4a_61e4_f8d6),
    // Inks, without colours, and with few of them.
    sample!("inks.jpg", SCENE, 200, 0xb3f9_8f93_b42f_fedb),
    sample!("grey.jpg", SCENE, 2150, 0x5b1f_6f1a_d773_fff4),
    sample!("one-bit.png", SCENE, 7700, 0x38e8_1381_a75d_476c),
    sample!("grey-16.png", SCENE, 2150, 0xb227_f2c7_1f25_08e0),
    sample!("grey-clear.png", CLEAR, 2100, 0xb9f7_5cc9_88b2_9e9f),
    sample!("table.png", CLEAR, 7650, 0x24e1_7c38_39cc_4f18),
    sample!("mean.png", SCENE, 450, 0xa012_def6_6290_b6f2),
    sample!("in-parts.png", CLEAR, 0, 0x6411_e84e_573b_a922),
    sample!("rgba-16.png", CLEAR, 0, 0x6411_e84e_573b_a922),
    sample!("loss.webp", SCENE, 450, 0xfe17_bd75_2855_5c86),
    sample!("loss-clear.webp", CLEAR, 500, 0x4fe0_8091_ca79_0597),
    sample!("loss-raw.webp", CLEAR, 550, 0x5ebf_680e_e70a_0743),
    sample!("without.webp", SCENE, 0, 0x6ad9_bd06_c2bd_89c1),
    sample!("without-clear.webp", CLEAR, 0, 0x6411_e84e_573b_a922),
    sample!("few.webp", SCENE, 450, 0x186a_d2d4_0d58_d48f),
];
fn whole(bytes: &[u8]) -> Option<Picture> {
    read(bytes, |size, _| size)
}
fn sum(picture: &Picture) -> u64 {
    let bytes = picture.bytes.iter();
    bytes.fold(0xcbf2_9ce4_8422_2325, |sum, b| {
        (sum ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    })
}
/// How far they are from each other in the mean of what can be seen, in hundredths.
fn far(one: &Picture, other: &Picture) -> u64 {
    let (one, other) = (one.clone().with_four(), other.clone().with_four());
    let (mut sum, mut seen) = (0, 0);
    for (a, b) in one.bytes.chunks_exact(4).zip(other.bytes.chunks_exact(4)) {
        let share = u64::from(b[3]);
        sum += share * (0..3).map(|i| u64::from(a[i].abs_diff(b[i]))).sum::<u64>();
        sum += 255 * u64::from(a[3].abs_diff(b[3]));
        seen += 3 * share;
    }
    sum * 100 / seen.max(1)
}

#[test]
fn every_kind_is_read() {
    let mut wrong = Vec::new();
    for Sample(name, bytes, of, most, right) in &SAMPLES {
        let (picture, of) = (whole(bytes).expect(name), whole(of).expect("the scene"));
        assert_eq!([picture.wide, picture.high], [61, 47], "{name}");
        let (far, sum) = (far(&picture, &of), sum(&picture));
        if far > *most || sum != *right {
            wrong.push(format!(
                "{name}: {} parts, {far} off, {sum:#x}",
                picture.parts
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Made smaller on the way it is what it is when it is made smaller afterwards.
#[test]
fn a_picture_is_made_smaller_while_it_is_read() {
    for Sample(name, bytes, ..) in &SAMPLES {
        let all = whole(bytes).expect(name);
        for size in [[30, 23], [7, 40], [61, 1], [100, 80]] {
            let made = read(bytes, |from, parts| {
                assert_eq!((from, parts), ([61, 47], all.parts), "{name}");
                size
            });
            assert_eq!(made, Some(all.in_size(size)), "{name}");
        }
    }
}

/// Of one that moves the first picture is shown, at its place.
#[test]
fn a_picture_that_moves_shows_its_first() {
    let piece = |name: &[u8], body: &[u8]| {
        let mut out = [name, &(body.len() as u32).to_le_bytes(), body].concat();
        out.resize(out.len().next_multiple_of(2), 0);
        out
    };
    let three = |v: usize| (v as u32).to_le_bytes()[..3].to_vec();
    let moving = |still: &[u8], [x, y]: [usize; 2], canvas: [usize; 2]| {
        let own = [
            three(x / 2),
            three(y / 2),
            three(60),
            three(46),
            vec![100, 0, 0, 0],
        ]
        .concat();
        let frame = piece(b"ANMF", &[&own, &still[12..]].concat());
        let head = [
            vec![0b1_0010, 0, 0, 0],
            three(canvas[0] - 1),
            three(canvas[1] - 1),
        ]
        .concat();
        let all = [
            piece(b"VP8X", &head),
            piece(b"ANIM", &[0; 6]),
            frame.clone(),
            frame,
        ]
        .concat();
        [
            b"RIFF",
            &(all.len() as u32 + 4).to_le_bytes()[..],
            b"WEBP",
            &all,
        ]
        .concat()
    };
    for name in [
        "loss.webp",
        "loss-clear.webp",
        "without.webp",
        "without-clear.webp",
    ] {
        let Sample(_, still, ..) = SAMPLES.iter().find(|sample| sample.0 == name).expect(name);
        let own = whole(still).expect(name);
        assert_eq!(
            whole(&moving(still, [0, 0], [61, 47])),
            Some(own.clone()),
            "{name}"
        );
        let placed = whole(&moving(still, [8, 4], [80, 60])).expect(name);
        assert_eq!([placed.wide, placed.high, placed.parts], [80, 60, 4]);
        assert_eq!(placed.cut([8, 4], [61, 47]), own.with_four(), "{name}");
        let seen = |[x, y]: [usize; 2]| placed.cut([x, y], [1, 1]).bytes[3];
        assert_eq!([[7, 10], [69, 10], [20, 3], [20, 51]].map(seen), [0; 4]);
        // It does not go past the edge.
        assert_eq!(whole(&moving(still, [20, 4], [80, 60])), None);
    }
}

#[test]
fn what_we_write_is_what_it_was() {
    let mut rng = Rng(11);
    for (wide, high) in [(1, 1), (1, 9), (8, 8), (9, 1), (16, 17), (61, 47), (100, 3)] {
        for parts in [3, 4] {
            // (Something that goes slowly, and something that does not.)
            let all = [4, 1, 1, 300].map(|most| {
                let bytes =
                    (0..wide * high * parts).map(|i| (i / parts * 3 + rng.below(most)) as u8);
                Picture::new(wide, high, parts, bytes.collect()).expect("a picture")
            });
            for picture in all {
                assert_eq!(
                    whole(&picture.as_png()).as_ref(),
                    Some(&picture),
                    "{wide} x {high}"
                );
                let jpeg = whole(&picture.as_jpeg(100)).expect("a JPEG");
                assert_eq!([jpeg.wide, jpeg.high, jpeg.parts], [wide, high, 3]);
            }
        }
    }
    // The better it is to be, the nearer it comes, and the more it takes.
    let scene = whole(SCENE).expect("the scene");
    let made = [20, 60, 82, 86, 92, 100].map(|quality| {
        let jpeg = scene.as_jpeg(quality);
        (far(&whole(&jpeg).expect("a JPEG"), &scene), jpeg.len())
    });
    assert!(made.is_sorted_by(|a, b| a.0 > b.0 && a.1 < b.1), "{made:?}");
    assert!(made[2].0 < 320 && made[5].0 < 60, "{made:?}");
}
/// Codes as long as they come: each thing twice as often as the one before.
#[test]
fn a_picture_that_needs_long_codes_is_written() {
    let bytes = (0..512 * 512 * 3).map(|i: usize| {
        let place = i / 3;
        (place.trailing_zeros() * 23 * (place as u32 >> 9 & 1)) as u8
    });
    let picture = Picture::new(512, 512, 3, bytes.collect()).expect("a picture");
    for quality in [30, 82, 100] {
        assert!(far(&whole(&picture.as_jpeg(quality)).expect("a JPEG"), &picture) < 1500);
    }
}

/// (One of each kind that is read in a way of its own.)
fn damaged<const N: usize>(names: [&str; N]) {
    for Sample(name, bytes, ..) in SAMPLES.iter().filter(|sample| names.contains(&sample.0)) {
        hammer(name, bytes, |bytes| {
            read(&bytes, |[wide, high], _| [wide.min(200), high.min(200)]).is_some()
        });
    }
}
#[test]
fn damage_does_no_harm_to_jpeg() {
    damaged(["halves.jpg", "passes.jpg", "inks.jpg"]);
}
#[test]
fn damage_does_no_harm_to_png() {
    damaged(["clear.png", "table.png", "in-parts.png"]);
}
#[test]
fn damage_does_no_harm_to_webp() {
    damaged(["loss-clear.webp", "without-clear.webp", "few.webp"]);
}
/// Numbers of up to fifteen bits, which no JPEG of eight bits has.
#[test]
fn a_table_may_say_more_than_it_should() {
    let bytes = SAMPLES[2].1;
    let table = bytes
        .windows(5)
        .position(|some| some[..2] == [0xff, 0xc4] && some[4] == 0x10);
    let values = table.expect("a table") + 21;
    for value in [0x0f, 0x1f, 0xef, 0xf0, 0xff] {
        let mut bytes = bytes.to_vec();
        bytes[values..values + 16].fill(value);
        assert!(whole(&bytes).is_some());
    }
}
/// Sizes that nothing in the file stands for, and sizes that nobody asks for.
#[test]
fn a_picture_is_no_larger_than_it_can_be() {
    let with = |bytes: &[u8], at: usize, new: &[u8]| {
        let mut bytes = bytes.to_vec();
        bytes[at..at + new.len()].copy_from_slice(new);
        bytes
    };
    let png = with(SCENE, 16, &[0, 0, 31, 0, 0, 0, 7, 0]);
    let jpeg = SAMPLES[2].1;
    let frame = jpeg
        .windows(2)
        .position(|two| two == [0xff, 0xc0])
        .expect("a frame");
    let jpeg = with(jpeg, frame + 5, &[31, 0, 31, 0]);
    let webp = with(SAMPLES[21].1, 21, &[0xff; 3]);
    for bytes in [png, jpeg, webp] {
        assert_eq!(read(&bytes, |_, _| [10, 10]), None);
    }
    for size in [[0, 10], [10, 0], [MOST_SIDE + 1, 1]] {
        assert_eq!(read(SCENE, |_, _| size), None);
    }
}

#[test]
fn a_picture_in_another_size() {
    let grey = |values: &[u8], wide: usize| {
        let bytes = values.iter().flat_map(|v| [*v; 3]).collect();
        Picture::new(wide, values.len() / wide, 3, bytes).unwrap()
    };
    let values = |picture: &Picture| picture.bytes.iter().step_by(3).copied().collect::<Vec<_>>();
    let four = grey(
        &[
            0, 100, 200, 40, 10, 20, 30, 40, 90, 90, 90, 90, 0, 0, 255, 255,
        ],
        4,
    );
    assert_eq!(values(&four.in_size([2, 2])), [33, 78, 45, 173]);
    assert_eq!(values(&four.in_size([1, 1])), [82]);
    assert_eq!(four.in_size([4, 4]), four);
    // Two and two thirds of a point each.
    let eight = grey(&[0, 30, 60, 90, 120, 150, 180, 210], 8);
    assert_eq!(values(&eight.in_size([3, 1])), [26, 105, 184]);
    // Larger: between the two that are nearest.
    assert_eq!(
        values(&grey(&[0, 100], 2).in_size([4, 1])),
        [0, 25, 75, 100]
    );
    assert_eq!(
        values(&grey(&[0, 100], 1).in_size([1, 4])),
        [0, 25, 75, 100]
    );
    assert_eq!(values(&grey(&[7], 1).in_size([3, 5])), [7; 15]);
    // What cannot be seen gives no colour to what can.
    let edge = Picture::new(2, 1, 4, vec![200, 100, 50, 255, 0, 0, 0, 0]).unwrap();
    assert_eq!(edge.in_size([1, 1]).bytes, [200, 100, 50, 128]);
    assert_eq!(edge.cut([1, 0], [1, 1]).bytes, [0; 4]);
    // Every size of the one from every other: as many lines as there should be, and none of them black.
    for from in 1..12 {
        for to in 1..30 {
            let one = grey(&vec![200; from * from], from).in_size([to, 30 - to]);
            assert_eq!(
                (one.bytes.len(), one.bytes.iter().all(|v| *v == 200)),
                (to * (30 - to) * 3, true)
            );
        }
    }
}
