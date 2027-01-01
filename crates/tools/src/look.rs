//! What can be told of a screenshot without anybody looking at it: that something was drawn, that an interface is there,
//! that the test clip plays in it, and that it is not what was there before.

use std::collections::BTreeSet;
use std::path::Path;

use veylo_base::error::{Context, Result};
use veylo_base::{ensure, inflate};

use crate::Words;

pub const HOW: &str = "<shot.png> [--compare <other.png>] …   numbers about a screenshot, and no where it is not
    --require-picture                  it is not black, nor of one colour
    --require-ui                       light detail (words, buttons) is away from its edges, where a phone's own bars are
    --require-video [--min-saturated 0.25]   so much of it is strongly coloured, as the bars of the test clip are
    --compare <other.png> --min-changed 0.01   so much of it is different";

pub struct Picture {
    pub wide: usize,
    pub high: usize,
    /// Red, green and blue.
    pub dots: Vec<[u8; 3]>,
}
/// Reads a PNG of eight or sixteen bits, not interlaced: what screenshots are.
pub fn png(data: &[u8]) -> Option<Picture> {
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let number = |at: &[u8]| Some(u32::from_be_bytes(*at.first_chunk()?) as usize);
    let (mut head, mut packed, mut colours) = (None, Vec::new(), &[][..]);
    loop {
        let long = number(rest)?;
        let kind = rest.get(4..8)?;
        let part = rest.get(8..8usize.checked_add(long)?)?;
        match kind {
            b"IHDR" => head = Some(<[u8; 13]>::try_from(part).ok()?),
            b"PLTE" => colours = part,
            b"IDAT" => packed.extend(part),
            b"IEND" => break,
            _ => {}
        }
        rest = rest.get(12 + long..)?;
    }
    let head = head?;
    let (wide, high) = (number(&head)?, number(&head[4..])?);
    let (bits, kind) = (head[8], head[9]);
    let many = match (kind, bits) {
        (0, 8 | 16) | (3, 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    if head[12] != 0 || wide.checked_mul(high)? > 1 << 27 || wide == 0 || high == 0 {
        return None;
    }
    let step = many * usize::from(bits / 8);
    let row = wide * step;
    let raw = inflate::zlib_of(&packed, (row + 1) * high)?;
    let mut before = vec![0; row];
    let mut dots = Vec::with_capacity(wide * high);
    for line in raw.chunks_exact(row + 1) {
        let mut now = line[1..].to_vec();
        for at in 0..row {
            let left = if at < step { 0 } else { now[at - step] };
            let above = before[at];
            let corner = if at < step { 0 } else { before[at - step] };
            let guess = match line[0] {
                0 => 0,
                1 => left,
                2 => above,
                3 => ((u16::from(left) + u16::from(above)) / 2) as u8,
                4 => {
                    let [a, b, c] = [left, above, corner].map(i16::from);
                    let far = [(b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs()];
                    if far[0] <= far[1] && far[0] <= far[2] {
                        left
                    } else if far[1] <= far[2] {
                        above
                    } else {
                        corner
                    }
                }
                _ => return None,
            };
            now[at] = now[at].wrapping_add(guess);
        }
        let deep = usize::from(bits / 8);
        for dot in now.chunks_exact(step) {
            dots.push(match kind {
                3 => *colours.get(3 * usize::from(dot[0])..)?.first_chunk()?,
                0 | 4 => [dot[0]; 3],
                _ => [dot[0], dot[deep], dot[2 * deep]],
            });
        }
        before = now;
    }
    Some(Picture { wide, high, dots })
}

fn light([r, g, b]: [u8; 3]) -> f64 {
    (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) / 255.
}
/// What is told of one. (All but the first three are shares of its dots.)
#[derive(Debug, Default, PartialEq)]
struct About {
    mean: f64,
    /// Different colours, of 32 steps each way: in all of it, and between the bars of a system.
    colours: usize,
    colours_inside: usize,
    dark: f64,
    saturated: f64,
    /// Light, between the bars of a system.
    lit: f64,
}
fn about(picture: &Picture) -> About {
    let rough = |dot: &[u8; 3]| dot.map(|part| part >> 3);
    let (mut all, mut inside) = (BTreeSet::new(), BTreeSet::new());
    let mut about = About::default();
    let mut many_inside = 0_u32;
    for (at, dot) in picture.dots.iter().enumerate() {
        let light = light(*dot);
        about.mean += light;
        about.dark += f64::from(u8::from(light < 0.04));
        let (least, most) = (dot.iter().min(), dot.iter().max());
        let far = most.zip(least).map_or(0, |(most, least)| most - least);
        about.saturated += f64::from(u8::from(far > 100));
        all.insert(rough(dot));
        let row = (at / picture.wide) as f64 / picture.high as f64;
        if (0.06..0.94).contains(&row) {
            many_inside += 1;
            about.lit += f64::from(u8::from(light > 0.5));
            inside.insert(rough(dot));
        }
    }
    let many = picture.dots.len() as f64;
    about.mean /= many;
    about.dark /= many;
    about.saturated /= many;
    about.lit /= f64::from(many_inside.max(1));
    (about.colours, about.colours_inside) = (all.len(), inside.len());
    about
}
/// How much of one is not as in the other.
fn changed(one: &Picture, other: &Picture) -> f64 {
    if (one.wide, one.high) != (other.wide, other.high) {
        return 1.;
    }
    let pairs = one.dots.iter().zip(&other.dots);
    let other = pairs.filter(|(one, other)| (light(**one) - light(**other)).abs() > 0.06);
    other.count() as f64 / one.dots.len() as f64
}

fn open(path: &Path) -> Result<Picture> {
    let data = std::fs::read(path).with_context(|| path.display().to_string())?;
    png(&data).with_context(|| format!("{} is no picture that can be read", path.display()))
}
pub fn look(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let number = |word: Option<String>, or: f64| match word {
        Some(word) => word
            .parse()
            .ok()
            .with_context(|| format!("{word}: no number")),
        None => Ok(or),
    };
    let other = words.option("--compare")?;
    let least_changed = number(words.option("--min-changed")?, 0.)?;
    let least_coloured = number(words.option("--min-saturated")?, 0.25)?;
    let [picture, ui, video] =
        ["--require-picture", "--require-ui", "--require-video"].map(|name| words.flag(name));
    let path = words.path()?;
    let shot = open(&path)?;
    let about = about(&shot);
    let other = other.map(|other| open(Path::new(&other))).transpose()?;
    let changed = other.map(|other| changed(&shot, &other));
    let more = changed.map_or_else(String::new, |changed| format!(", changed {changed:.4}"));
    println!(
        "{} x {}: mean {:.4}, {} colours, dark {:.4}, saturated {:.4}, lit {:.4}{more}",
        shot.wide, shot.high, about.mean, about.colours, about.dark, about.saturated, about.lit
    );
    let name = path.display();
    ensure!(
        !picture || about.mean >= 0.02 && about.colours >= 8,
        "{name}: it is black, or of one colour: nothing was drawn"
    );
    ensure!(
        !ui || about.lit >= 0.001 && about.colours_inside >= 8,
        "{name}: there is no interface (no light detail between the system's bars)"
    );
    ensure!(
        !video || about.saturated >= least_coloured,
        "{name}: there is no film (the test clip's bars are not on the screen)"
    );
    ensure!(
        changed.unwrap_or(1.) >= least_changed,
        "{name}: too little is different from the other one"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG of these rows, each said in another of the ways a row can be said.
    fn made(wide: u32, kind: u8, step: usize, rows: &[Vec<u8>], palette: &[u8]) -> Vec<u8> {
        let mut raw = Vec::new();
        let mut before = vec![0; rows[0].len()];
        for (which, row) in rows.iter().enumerate() {
            let which = which % 5;
            raw.push(which as u8);
            for at in 0..row.len() {
                let left = if at < step { 0 } else { row[at - step] };
                let corner = if at < step { 0 } else { before[at - step] };
                let guess = match which {
                    0 => 0,
                    1 => left,
                    2 => before[at],
                    3 => ((u16::from(left) + u16::from(before[at])) / 2) as u8,
                    _ => {
                        let near = i16::from(left) + i16::from(before[at]) - i16::from(corner);
                        let of = [left, before[at], corner];
                        *of.iter()
                            .min_by_key(|one| (i16::from(**one) - near).abs())
                            .unwrap()
                    }
                };
                raw.push(row[at].wrapping_sub(guess));
            }
            before.clone_from(row);
        }
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut part = |name: &[u8], is: &[u8]| {
            out.extend((is.len() as u32).to_be_bytes());
            out.extend(name);
            out.extend(is);
            out.extend([0; 4]);
        };
        let mut head = [wide.to_be_bytes(), (rows.len() as u32).to_be_bytes()].concat();
        head.extend([8, kind, 0, 0, 0]);
        part(b"IHDR", &head);
        if !palette.is_empty() {
            part(b"PLTE", palette);
        }
        let packed = inflate::to_zlib(&raw);
        let (one, two) = packed.split_at(packed.len() / 2);
        part(b"IDAT", one);
        part(b"IDAT", two);
        part(b"IEND", b"");
        out
    }

    #[test]
    fn a_picture_is_read_however_its_rows_are_said() {
        let row = |y: u8| {
            (0..7)
                .flat_map(|x| [x * 30, y * 20, x ^ y, 255])
                .collect::<Vec<u8>>()
        };
        let rows: Vec<_> = (0..11).map(row).collect();
        let data = made(7, 6, 4, &rows, &[]);
        let picture = png(&data).unwrap();
        assert_eq!(
            (picture.wide, picture.high, picture.dots.len()),
            (7, 11, 77)
        );
        for (at, dot) in picture.dots.iter().enumerate() {
            let (x, y) = ((at % 7) as u8, (at / 7) as u8);
            assert_eq!(*dot, [x * 30, y * 20, x ^ y]);
        }
        let few = png(&made(3, 3, 1, &[vec![0, 1, 1]], &[1, 2, 3, 4, 5, 6])).unwrap();
        assert_eq!(few.dots, [[1, 2, 3], [4, 5, 6], [4, 5, 6]]);
        assert!(png(&made(3, 3, 1, &[vec![0, 1, 2]], &[1, 2, 3, 4, 5, 6])).is_none());
        for long in 0..data.len() - 8 {
            assert!(png(&data[..long]).is_none());
        }
    }
    fn flat(dot: impl Fn(usize, usize) -> [u8; 3]) -> Picture {
        let dots = (0..100 * 100).map(|at| dot(at % 100, at / 100)).collect();
        Picture {
            wide: 100,
            high: 100,
            dots,
        }
    }
    #[test]
    fn what_is_on_it_is_told() {
        let black = about(&flat(|_, _| [0; 3]));
        assert_eq!((black.mean, black.colours, black.dark), (0., 1, 1.));
        // A phone's own bar, on an empty page.
        let empty = about(&flat(
            |x, y| if y < 5 { [(x * 2) as u8; 3] } else { [9; 3] },
        ));
        assert_eq!((empty.lit, empty.colours_inside), (0., 1));
        let bars = about(&flat(|x, _| [[200, 0, 0], [0, 200, 0]][x / 50]));
        assert_eq!((bars.saturated, bars.colours), (1., 2));
        let (one, other) = (
            flat(|_, _| [9; 3]),
            flat(|x, _| [if x < 25 { 99 } else { 9 }; 3]),
        );
        assert_eq!((changed(&one, &other), changed(&one, &one)), (0.25, 0.));
    }
}
