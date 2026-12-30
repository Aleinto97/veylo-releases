//! Which way each part of a line is read, and in which order the parts stand (Unicode's bidirectional algorithm,
//! UAX #9). The names of its rules stand beside what they became here.

use std::ops::Range;

/// The ways letters go, as Unicode names them.
#[allow(clippy::upper_case_acronyms)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Way {
    L,
    R,
    AL,
    EN,
    ES,
    ET,
    AN,
    CS,
    NSM,
    BN,
    B,
    S,
    WS,
    ON,
    LRE,
    LRO,
    RLE,
    RLO,
    PDF,
    LRI,
    RLI,
    FSI,
    PDI,
}
use Way::*;
impl Way {
    const ALL: [Self; 23] = [
        L, R, AL, EN, ES, ET, AN, CS, NSM, BN, B, S, WS, ON, LRE, LRO, RLE, RLO, PDF, LRI, RLI,
        FSI, PDI,
    ];
    fn of(c: char) -> Self {
        // (The first letter of each stretch, and the way in the uppermost byte.)
        let many = WAYS.len() / 4;
        let (mut from, mut to) = (0, many);
        while from < to {
            let middle = (from + to) / 2;
            match super::four(WAYS, middle) & 0xff_ffff <= c as u32 {
                true => from = middle + 1,
                false => to = middle,
            }
        }
        let way = super::four(WAYS, from - 1) >> 24;
        Self::ALL[way as usize]
    }
    /// Opens a part that is read by itself.
    fn opens(self) -> bool {
        matches!(self, LRI | RLI | FSI)
    }
    /// Not a letter, but only said how letters are to be read. ("Removed by X9")
    fn is_told(self) -> bool {
        matches!(self, LRE | LRO | RLE | RLO | PDF | BN)
    }
    fn of_level(level: u8) -> Self {
        if level % 2 == 1 {
            R
        } else {
            L
        }
    }
}
static WAYS: &[u8] = include_bytes!("ways.bin");
/// Brackets that open, each with the one that closes it.
static BRACKETS: &[u8] = include_bytes!("brackets.bin");

/// A bracket by the one that opens it, and whether it is that one.
fn bracket(c: char) -> Option<(u16, bool)> {
    let c = u16::try_from(c as u32).ok()?;
    // (Two are the same as two others.)
    let c = match c {
        0x2329 => 0x3008,
        0x232a => 0x3009,
        c => c,
    };
    (0..BRACKETS.len() / 4).find_map(|i| {
        let (open, close) = (super::two(BRACKETS, 2 * i), super::two(BRACKETS, 2 * i + 1));
        (c == open || c == close).then_some((open, c == open))
    })
}

/// The parts of a line as they stand from left to right, each with whether its letters are read from the right.
/// `from_right`: the line as a whole is.
pub fn as_seen(line: &str, from_right: bool) -> Vec<(Range<usize>, bool)> {
    let letters: Vec<(usize, char)> = line.char_indices().collect();
    let ways: Vec<Way> = letters.iter().map(|(_, c)| Way::of(*c)).collect();
    let chars: Vec<char> = letters.iter().map(|(_, c)| *c).collect();
    let levels = levels(&chars, &ways, from_right.into());
    let at = |i: usize| letters.get(i).map_or(line.len(), |(at, _)| *at);
    let seen = in_order(&levels).into_iter();
    seen.map(|part| (at(part.start)..at(part.end), levels[part.start] % 2 == 1))
        .collect()
}
/// Parts of one level each, from left to right. (L2)
fn in_order(levels: &[u8]) -> Vec<Range<usize>> {
    let mut parts: Vec<Range<usize>> = Vec::new();
    for (i, level) in levels.iter().enumerate() {
        match parts.last_mut() {
            Some(part) if levels[part.start] == *level => part.end = i + 1,
            _ => parts.push(i..i + 1),
        }
    }
    let highest = levels.iter().max().copied().unwrap_or(0);
    let Some(lowest) = levels.iter().filter(|level| *level % 2 == 1).min() else {
        return parts;
    };
    for level in (*lowest..=highest).rev() {
        parts
            .chunk_by_mut(|a, b| (levels[a.start] >= level) == (levels[b.start] >= level))
            .filter(|parts| levels[parts[0].start] >= level)
            .for_each(<[_]>::reverse);
    }
    parts
}
/// Whether a line begins with a letter that is read from the right; those inside of parts read by themselves do
/// not count. (P2, P3)
fn begins_from_right(ways: &[Way], pairs: &[usize]) -> Option<bool> {
    let mut i = 0;
    while let Some(way) = ways.get(i) {
        match way {
            L => return Some(false),
            R | AL => return Some(true),
            LRI | RLI | FSI => i = pairs[i],
            _ => i += 1,
        }
    }
    None
}

const DEEPEST: u8 = 125;
/// How deep each letter lies: even ones are read from the left, odd ones from the right.
fn levels(chars: &[char], ways: &[Way], line: u8) -> Vec<u8> {
    let many = ways.len();
    // Where each part that is read by itself ends, and where each end's part begins. (BD9)
    let mut pairs = vec![many; many];
    let mut open = Vec::new();
    for (i, way) in ways.iter().enumerate() {
        if way.opens() {
            open.push(i);
        } else if *way == PDI {
            if let Some(opened) = open.pop() {
                (pairs[opened], pairs[i]) = (i, opened);
            }
        } else if *way == B {
            open.clear();
        }
    }

    // What was said about the letters. (X1 to X8)
    #[derive(Clone, Copy)]
    struct Told {
        level: u8,
        all: Option<Way>,
        by_itself: bool,
    }
    let begin = Told {
        level: line,
        all: None,
        by_itself: false,
    };
    let (mut told, mut levels, mut now) = (vec![begin], vec![line; many], ways.to_vec());
    let (mut too_deep_parts, mut too_deep, mut parts) = (0usize, 0usize, 0usize);
    for (i, way) in ways.iter().enumerate() {
        let last = *told.last().unwrap_or(&begin);
        let next = |right: bool| {
            if right {
                (last.level + 1) | 1
            } else {
                (last.level + 2) & !1
            }
        };
        match way {
            RLE | LRE | RLO | LRO => {
                levels[i] = last.level;
                let right = matches!(way, RLE | RLO);
                let level = next(right);
                if level <= DEEPEST && too_deep_parts == 0 && too_deep == 0 {
                    let all = matches!(way, RLO | LRO).then_some(if right { R } else { L });
                    told.push(Told {
                        level,
                        all,
                        by_itself: false,
                    });
                } else if too_deep_parts == 0 {
                    too_deep += 1;
                }
            }
            RLI | LRI | FSI => {
                levels[i] = last.level;
                now[i] = last.all.unwrap_or(*way);
                let right = match way {
                    FSI => {
                        let inside = &ways[i + 1..pairs[i]];
                        let of_inside: Vec<usize> = pairs[i + 1..pairs[i]]
                            .iter()
                            .map(|pair| pair.wrapping_sub(i + 1))
                            .collect();
                        begins_from_right(inside, &of_inside) == Some(true)
                    }
                    way => *way == RLI,
                };
                let level = next(right);
                if level <= DEEPEST && too_deep_parts == 0 && too_deep == 0 {
                    parts += 1;
                    told.push(Told {
                        level,
                        all: None,
                        by_itself: true,
                    });
                } else {
                    too_deep_parts += 1;
                }
            }
            PDI => {
                if too_deep_parts > 0 {
                    too_deep_parts -= 1;
                } else if parts > 0 {
                    too_deep = 0;
                    while told.pop().is_some_and(|told| !told.by_itself) {}
                    parts -= 1;
                }
                let last = *told.last().unwrap_or(&begin);
                levels[i] = last.level;
                now[i] = last.all.unwrap_or(PDI);
            }
            PDF => {
                levels[i] = last.level;
                if too_deep_parts > 0 {
                } else if too_deep > 0 {
                    too_deep -= 1;
                } else if !last.by_itself && told.len() > 1 {
                    told.pop();
                }
            }
            B => {
                levels[i] = line;
                (told, too_deep_parts, too_deep, parts) = (vec![begin], 0, 0, 0);
            }
            BN => levels[i] = last.level,
            _ => {
                levels[i] = last.level;
                now[i] = last.all.unwrap_or(*way);
            }
        }
    }

    // Letters of one level that follow each other, without what was only said; and those stretches that belong
    // together, though a part that is read by itself lies between them. (X9, X10)
    let letters: Vec<usize> = (0..many).filter(|i| !ways[*i].is_told()).collect();
    let stretches: Vec<&[usize]> = letters.chunk_by(|a, b| levels[*a] == levels[*b]).collect();
    let whole = levels.clone();
    for (n, first) in stretches.iter().enumerate() {
        let is_end = |i: usize| ways[i] == PDI && pairs[i] < many;
        if is_end(first[0]) {
            continue;
        }
        let mut together = first.to_vec();
        let mut last_stretch = n;
        while let Some(last) = together.last().copied() {
            if !ways[last].opens() || pairs[last] == many {
                break;
            }
            let after = stretches
                .iter()
                .position(|stretch| stretch[0] == pairs[last]);
            // (Its end may stand in the midst of a stretch where nothing lies between.)
            let Some(after) = after else {
                break;
            };
            together.extend(stretches[after]);
            last_stretch = after;
        }
        let level = whole[first[0]];
        let before = n.checked_sub(1).map_or(line, |n| whole[stretches[n][0]]);
        let last = together[together.len() - 1];
        let behind = match stretches.get(last_stretch + 1) {
            Some(next) if !ways[last].opens() => whole[next[0]],
            _ => line,
        };
        let edges = (
            Way::of_level(level.max(before)),
            Way::of_level(level.max(behind)),
        );
        let mut of_these: Vec<Way> = together.iter().map(|i| now[*i]).collect();
        weak(&mut of_these, edges.0);
        neutral(&mut of_these, &together, chars, ways, level, edges);
        for (i, way) in together.iter().zip(&of_these) {
            // (I1, I2)
            levels[*i] = level
                + match (level % 2, way) {
                    (0, R) => 1,
                    (0, AN | EN) => 2,
                    (1, L | AN | EN) => 1,
                    _ => 0,
                };
        }
    }
    // What was only said lies where the letter before it does.
    for i in 0..many {
        if ways[i].is_told() {
            levels[i] = i.checked_sub(1).map_or(line, |i| levels[i]);
        }
    }
    // Spaces at the end, and in front of what parts the line, lie as the line does. (L1)
    let mut at_end = true;
    for i in (0..many).rev() {
        match ways[i] {
            B | S => {
                levels[i] = line;
                at_end = true;
            }
            WS | FSI | LRI | RLI | PDI if at_end => levels[i] = line,
            way if at_end && way.is_told() => levels[i] = line,
            _ => at_end = false,
        }
    }
    levels
}

/// Numbers, what stands between them, and marks. (W1 to W7)
fn weak(ways: &mut [Way], before: Way) {
    let mut last = before;
    for way in &mut *ways {
        if *way == NSM {
            *way = if last.opens() || last == PDI {
                ON
            } else {
                last
            };
        }
        last = *way;
    }
    let mut letter = before;
    for way in &mut *ways {
        match way {
            L | R | AL => letter = *way,
            EN if letter == AL => *way = AN,
            _ => {}
        }
    }
    ways.iter_mut()
        .filter(|way| **way == AL)
        .for_each(|way| *way = R);
    for i in 1..ways.len().saturating_sub(1) {
        let (a, b) = (ways[i - 1], ways[i + 1]);
        match ways[i] {
            ES if a == EN && b == EN => ways[i] = EN,
            CS if a == b && matches!(a, EN | AN) => ways[i] = a,
            _ => {}
        }
    }
    let mut i = 0;
    while i < ways.len() {
        let to = i + ways[i..].iter().take_while(|way| **way == ET).count();
        if to == i {
            i += 1;
            continue;
        }
        let beside = i > 0 && ways[i - 1] == EN || ways.get(to) == Some(&EN);
        ways[i..to].fill(if beside { EN } else { ON });
        i = to;
    }
    let mut letter = before;
    for way in ways {
        match way {
            L | R => letter = *way,
            ES | CS => *way = ON,
            EN if letter == L => *way = L,
            _ => {}
        }
    }
}
/// Brackets, and what belongs to no way by itself. (N0 to N2)
fn neutral(
    ways: &mut [Way],
    at: &[usize],
    chars: &[char],
    first_ways: &[Way],
    level: u8,
    (before, behind): (Way, Way),
) {
    let line = Way::of_level(level);
    let strong = |way: Way| match way {
        L => Some(L),
        R | EN | AN => Some(R),
        _ => None,
    };
    // Pairs of brackets, by the one that opens. (BD16)
    let (mut open, mut pairs) = (Vec::new(), Vec::new());
    for (i, way) in ways.iter().enumerate() {
        let Some((kind, opens)) = bracket(chars[at[i]]).filter(|_| *way == ON) else {
            continue;
        };
        if opens {
            if open.len() == 63 {
                break;
            }
            open.push((kind, i));
        } else if let Some(n) = open.iter().rposition(|(known, _)| *known == kind) {
            pairs.push((open[n].1, i));
            open.truncate(n);
        }
    }
    pairs.sort_unstable();
    for (from, to) in pairs {
        let mut other = false;
        let inside = ways[from + 1..to].iter().filter_map(|way| strong(*way));
        let as_line = inside.into_iter().any(|way| {
            other |= way != line;
            way == line
        });
        let way = if as_line {
            line
        } else if other {
            let of_before = ways[..from].iter().rev().find_map(|way| strong(*way));
            match of_before.unwrap_or(before) {
                way if way != line => way,
                _ => line,
            }
        } else {
            continue;
        };
        for bracket in [from, to] {
            ways[bracket] = way;
            // (Marks on a bracket go with it.)
            for i in bracket + 1..ways.len() {
                if first_ways[at[i]] != NSM {
                    break;
                }
                ways[i] = way;
            }
        }
    }
    let mut i = 0;
    while i < ways.len() {
        let is_none = |way: &&Way| matches!(way, B | S | WS | ON | FSI | LRI | RLI | PDI);
        let to = i + ways[i..].iter().take_while(is_none).count();
        if to == i {
            i += 1;
            continue;
        }
        let a = i.checked_sub(1).map_or(Some(before), |i| strong(ways[i]));
        let b = ways.get(to).map_or(Some(behind), |way| strong(*way));
        ways[i..to].fill(if a == b { a.unwrap_or(line) } else { line });
        i = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of Unicode's own test, `BidiCharacterTest.txt`: letters, the way of the line (0: from the left, 1: from
    /// the right, 2: by its first letter), its level, the level of each letter, and their order from the left.
    fn check(test: &str) {
        let fields: Vec<&str> = test.split(';').collect();
        let numbers = |text: &str| -> Vec<Option<u8>> {
            text.split_whitespace().map(|n| n.parse().ok()).collect()
        };
        let chars: Vec<char> = fields[0]
            .split(' ')
            .map(|c| char::from_u32(u32::from_str_radix(c, 16).unwrap()).unwrap())
            .collect();
        let ways: Vec<Way> = chars.iter().map(|c| Way::of(*c)).collect();
        let line: u8 = fields[2].parse().unwrap();
        if fields[1] != "2" {
            assert_eq!(fields[1], fields[2]);
        }
        let levels = levels(&chars, &ways, line);
        let right = numbers(fields[3]);
        assert_eq!(levels.len(), right.len());
        for (level, right) in levels.iter().zip(&right) {
            assert!(
                right.is_none_or(|right| right == *level),
                "{test}: {levels:?}"
            );
        }
        let order: Vec<usize> = in_order(&levels)
            .into_iter()
            .flat_map(|part| {
                let rtl = levels[part.start] % 2 == 1;
                let mut part: Vec<usize> = part.collect();
                if rtl {
                    part.reverse();
                }
                part
            })
            .filter(|i| right[*i].is_some())
            .collect();
        let of_test: Vec<usize> = fields[4]
            .split_whitespace()
            .map(|i| i.parse().unwrap())
            .collect();
        assert_eq!(order, of_test, "{test}: {levels:?}");
    }
    #[test]
    fn lines_are_read_as_unicode_says() {
        include_str!("bidi-tests.txt")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .for_each(check);
        // (All of its 91,000 by hand.)
        if let Ok(all) = std::env::var("VEYLO_BIDI_TESTS") {
            let all = std::fs::read_to_string(all).unwrap();
            let all = all
                .lines()
                .filter(|line| !line.starts_with('#') && !line.is_empty());
            println!("{} lines", all.inspect(|line| check(line)).count());
        }
    }
    #[test]
    fn the_parts_of_a_line_stand_in_order() {
        let seen = |line: &str, from_right| -> String {
            let parts = as_seen(line, from_right).into_iter();
            parts
                .map(|(part, right)| {
                    if right {
                        line[part].chars().rev().collect()
                    } else {
                        line[part].to_owned()
                    }
                })
                .collect()
        };
        assert_eq!(seen("abc", false), "abc");
        assert_eq!(seen("אבג 123 דהו", true), "והד 123 גבא");
        assert_eq!(seen("say אבג!", false), "say גבא!");
        assert_eq!(seen("אבג (abc) ד", true), "ד )abc( גבא");
        assert_eq!(seen("", true), "");
    }
}
