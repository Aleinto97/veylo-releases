//! What a program needs before it starts: ELF (Linux, Android, televisions) and PE (Windows).

use std::path::Path;

use veylo_base::error::{Context, Result};
use veylo_base::pattern::Pattern;
use veylo_base::{bail, ensure};

use super::{name_of, read};
use crate::bytes::{contains, find, Bytes};

/// What is asked of an ELF file.
#[derive(Default)]
pub struct Wishes {
    /// It may need these libraries and no others.
    pub needed: Option<Vec<String>>,
    pub newest_glibc: Option<String>,
    pub has_no_debug: bool,
    /// Its parts lie on pages so large.
    pub pages: Option<usize>,
    pub contains: Vec<String>,
}
#[derive(Debug, Default, PartialEq)]
pub struct Elf {
    pub is_64: bool,
    pub pages: Vec<usize>,
    pub needed: Vec<String>,
    pub debug: Vec<String>,
    /// The newest version of the C library it asks for.
    pub glibc: Option<Vec<u32>>,
}
fn version(text: &str) -> Option<Vec<u32>> {
    text.split('.').map(|part| part.parse().ok()).collect()
}
/// (The lowest byte first: whatever Veylo runs on is so.)
pub fn read_elf(data: &[u8]) -> Option<Elf> {
    let bytes = Bytes(data);
    if bytes.some(0, 4)? != b"\x7fELF" || data.get(5) != Some(&1) {
        return None;
    }
    let is_64 = *data.get(4)? == 2;
    let whole = |at| if is_64 { bytes.u64(at) } else { bytes.u32(at) };
    let (parts, sections, sizes) = match is_64 {
        true => (bytes.u64(0x20)?, bytes.u64(0x28)?, 0x36),
        false => (bytes.u32(0x1c)?, bytes.u32(0x20)?, 0x2a),
    };
    let size = |which: usize| bytes.u16(sizes + 2 * which);
    let mut elf = Elf {
        is_64,
        ..Elf::default()
    };
    let mut dynamic = None;
    for which in 0..size(1)? {
        let at = parts.checked_add(which * size(0)?)?;
        let (from, long, pages) = match is_64 {
            true => (at + 8, at + 32, at + 48),
            false => (at + 4, at + 16, at + 28),
        };
        match bytes.u32(at)? {
            1 => elf.pages.push(whole(pages)?),
            2 => dynamic = Some((whole(from)?, whole(long)?)),
            _ => {}
        }
    }
    let section = |which: usize| -> Option<(usize, usize, usize)> {
        let at = sections.checked_add(which * size(2)?)?;
        let (from, long) = if is_64 {
            (at + 24, at + 32)
        } else {
            (at + 16, at + 20)
        };
        Some((bytes.u32(at)?, whole(from)?, whole(long)?))
    };
    let mut names = None;
    if size(3)? > size(4)? {
        let (_, all_names, _) = section(size(4)?)?;
        for which in 0..size(3)? {
            let (name, from, long) = section(which)?;
            let name = bytes.name(all_names.checked_add(name)?)?;
            if name == ".dynstr" {
                names = Some((from, long));
            } else if name.starts_with(".debug_") || name.starts_with(".zdebug_") {
                elf.debug.push(name.to_owned());
            }
        }
    }
    let Some((names, long)) = names else {
        return Some(elf);
    };
    if let Some((from, long)) = dynamic {
        let entry = if is_64 { 16 } else { 8 };
        for at in (from..from.checked_add(long)?).step_by(entry) {
            match whole(at)? {
                0 => break,
                // `DT_NEEDED`
                1 => {
                    let name = names.checked_add(whole(at + entry / 2)?)?;
                    elf.needed.push(bytes.name(name)?.to_owned());
                }
                _ => {}
            }
        }
    }
    let names = bytes.some(names, long)?.split(|byte| *byte == 0);
    let asked = names.filter_map(|name| std::str::from_utf8(name).ok()?.strip_prefix("GLIBC_"));
    elf.glibc = asked.filter_map(version).max();
    Some(elf)
}
fn holds(data: &[u8], texts: &[String], name: &str) -> Result<()> {
    for text in texts {
        ensure!(
            contains(data, text),
            "{name} does not contain {text:?}: is it of this version?"
        );
    }
    Ok(())
}
pub fn elf(path: &Path, wishes: &Wishes) -> Result<()> {
    let (data, name) = (read(path)?, name_of(path));
    let elf = read_elf(&data).with_context(|| format!("{name} is no ELF file that can be read"))?;
    if let Some(needed) = &wishes.needed {
        let others: Vec<_> = elf
            .needed
            .iter()
            .filter(|name| !needed.contains(name))
            .collect();
        ensure!(
            others.is_empty(),
            "{name} needs libraries a release does not bring and a system may not have: {others:?}"
        );
    }
    let glibc = elf.glibc.as_ref().map(|version| {
        let version: Vec<_> = version.iter().map(u32::to_string).collect();
        version.join(".")
    });
    if let (Some(newest), Some(is)) = (&wishes.newest_glibc, &elf.glibc) {
        let most = version(newest).with_context(|| format!("{newest}: no version"))?;
        ensure!(
            *is <= most,
            "{name} needs glibc {}, newer than {newest}: build it where releases are built (ubuntu-24.04)",
            glibc.unwrap_or_default()
        );
    }
    ensure!(
        !wishes.has_no_debug || elf.debug.is_empty(),
        "{name} still has what only a debugger wants: {:?}",
        elf.debug
    );
    if let Some(pages) = wishes.pages {
        ensure!(
            !elf.pages.is_empty() && elf.pages.iter().all(|is| *is >= pages),
            "{name} lies on pages of {:?}, not of {pages} (Android 15 and later)",
            elf.pages
        );
    }
    holds(&data, &wishes.contains, &name)?;
    let bits = if elf.is_64 { 64 } else { 32 };
    let glibc = glibc.map_or_else(String::new, |version| format!(", glibc ≤ {version}"));
    println!(
        "elf ok: {name} ({bits} bits, needs {}{glibc})",
        elf.needed.join(", ")
    );
    Ok(())
}

#[derive(Debug, Default, PartialEq)]
struct Pe {
    machine: usize,
    kind: usize,
    imports: Vec<String>,
    /// Looked for only when they are used.
    later: Vec<String>,
}
fn read_pe(data: &[u8]) -> Option<Pe> {
    let bytes = Bytes(data);
    let head = bytes.u32(0x3c)?;
    if bytes.some(0, 2)? != b"MZ" || bytes.some(head, 4)? != b"PE\0\0" {
        return None;
    }
    let more = head + 24;
    let tables = more + if bytes.u16(more)? == 0x20b { 112 } else { 96 };
    let sections = more + bytes.u16(head + 20)?;
    let mut places = Vec::new();
    for which in 0..bytes.u16(head + 6)? {
        let at = sections + 40 * which;
        let (long, from) = (bytes.u32(at + 8)?, bytes.u32(at + 12)?);
        let (long_there, there) = (bytes.u32(at + 16)?, bytes.u32(at + 20)?);
        places.push((from..from.checked_add(long.max(long_there))?, there));
    }
    // Where in the file what the program has at an address is.
    let place = |address: usize| {
        let (range, there) = places.iter().find(|(range, _)| range.contains(&address))?;
        there.checked_add(address - range.start)
    };
    let list = |which: usize, long: usize, name: usize| -> Option<Vec<String>> {
        let mut names = Vec::new();
        let table = tables + 8 * which;
        if which >= bytes.u32(tables - 4)? || bytes.u32(table)? == 0 || bytes.u32(table + 4)? == 0 {
            return Some(names);
        }
        let mut at = place(bytes.u32(table)?)?;
        while bytes.some(at, long)?.iter().any(|byte| *byte != 0) {
            names.push(bytes.name(place(bytes.u32(at + name)?)?)?.to_owned());
            at += long;
        }
        Some(names)
    };
    Some(Pe {
        machine: bytes.u16(head + 4)?,
        kind: bytes.u16(more + 68)?,
        imports: list(1, 20, 12)?,
        later: list(13, 32, 4)?,
    })
}
/// `deny`: patterns of libraries that not every Windows has.
pub fn pe(path: &Path, deny: &[String], is_window: bool, texts: &[String]) -> Result<()> {
    let (data, name) = (read(path)?, name_of(path));
    let Some(pe) = read_pe(&data) else {
        bail!("{name} is no program of Windows' that can be read");
    };
    ensure!(
        pe.machine == 0x8664,
        "{name} is not for x64 ({:#x})",
        pe.machine
    );
    let deny = deny
        .iter()
        .map(|one| Pattern::new(&format!("(?i)^(?:{one})$")));
    let deny: Vec<_> = deny.collect();
    let bad = pe.imports.iter();
    let bad: Vec<_> = bad
        .filter(|name| deny.iter().any(|deny| deny.is_match(name)))
        .collect();
    ensure!(
        bad.is_empty(),
        "{name} wants {bad:?} before it starts: it would not where they are missing"
    );
    if is_window && pe.kind != 2 {
        println!("::warning::{name} is a program for a console: one opens with it (main.rs: windows_subsystem)");
    }
    holds(&data, texts, &name)?;
    let later = match pe.later.is_empty() {
        true => String::new(),
        false => format!("; later {}", pe.later.join(", ")),
    };
    println!("pe ok: {name} wants {}{later}", pe.imports.join(", "));
    Ok(())
}
/// Whether a file of Android's classes has one.
pub fn has_class(dex: &[u8], class: &str) -> bool {
    find(dex, format!("L{class};").as_bytes(), 0).is_some()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The smallest library there is: one part, the libraries it needs, and the names of its sections.
    pub fn library(needed: &[&str], pages: u64, debug: bool) -> Vec<u8> {
        let mut names = vec![0];
        let mut dynamic = Vec::new();
        for name in needed {
            dynamic.extend(1_u64.to_le_bytes());
            dynamic.extend((names.len() as u64).to_le_bytes());
            names.extend(name.as_bytes());
            names.push(0);
        }
        names.extend(b"GLIBC_2.4\0GLIBC_2.28\0");
        dynamic.extend([0; 16]);
        let of_sections = b"\0.dynstr\0.shstrtab\0.debug_info\0";
        let at_dynamic = 64 + 2 * 56;
        let at_names = at_dynamic + dynamic.len();
        let at_sections_names = at_names + names.len();
        let at_sections = (at_sections_names + of_sections.len()).next_multiple_of(8);

        let mut file = b"\x7fELF\x02\x01\x01".to_vec();
        file.resize(32, 0);
        file.extend(64_u64.to_le_bytes());
        file.extend((at_sections as u64).to_le_bytes());
        file.extend([0; 6]);
        for size in [56_u16, 2, 64, 3 + u16::from(debug), 2] {
            file.extend(size.to_le_bytes());
        }
        let mut part = |kind: u32, from: usize, long: usize, pages: u64| {
            file.extend(kind.to_le_bytes());
            file.extend([0; 4]);
            file.extend((from as u64).to_le_bytes());
            file.extend([0; 16]);
            file.extend((long as u64).to_le_bytes());
            file.extend([0; 8]);
            file.extend(pages.to_le_bytes());
        };
        part(1, 0, at_sections, pages);
        part(2, at_dynamic, dynamic.len(), 8);
        file.extend(dynamic);
        file.extend(&names);
        file.extend(of_sections);
        file.resize(at_sections, 0);
        let mut section = |name: u32, from: usize, long: usize| {
            file.extend(name.to_le_bytes());
            file.extend([0; 20]);
            file.extend((from as u64).to_le_bytes());
            file.extend((long as u64).to_le_bytes());
            file.extend([0; 24]);
        };
        section(0, 0, 0);
        section(1, at_names, names.len());
        section(9, at_sections_names, of_sections.len());
        if debug {
            section(19, 0, 0);
        }
        file
    }

    #[test]
    fn a_library_says_what_it_needs() {
        let data = library(&["libc.so", "libandroid.so"], 0x4000, false);
        let elf = read_elf(&data).unwrap();
        assert_eq!((elf.is_64, &elf.pages[..]), (true, &[0x4000][..]));
        assert_eq!(elf.needed, ["libc.so", "libandroid.so"]);
        assert_eq!((elf.glibc, elf.debug.len()), (Some(vec![2, 28]), 0));
        for long in 0..data.len() {
            let _ = read_elf(&data[..long]);
        }
        for at in 0..data.len() {
            let mut data = data.clone();
            data[at] ^= 0xff;
            let _ = read_elf(&data);
        }
    }
    #[test]
    fn a_library_is_refused_for_what_it_needs() {
        let folder = veylo_base::temp::folder().unwrap();
        let path = folder.path().join("libveylo.so");
        std::fs::write(
            &path,
            library(&["libc.so", "libc++_shared.so"], 0x1000, true),
        )
        .unwrap();
        elf(&path, &Wishes::default()).unwrap();
        let no = |wishes| assert!(elf(&path, &wishes).is_err());
        no(Wishes {
            needed: Some(vec!["libc.so".into()]),
            ..Wishes::default()
        });
        no(Wishes {
            newest_glibc: Some("2.9".into()),
            ..Wishes::default()
        });
        no(Wishes {
            has_no_debug: true,
            ..Wishes::default()
        });
        no(Wishes {
            pages: Some(0x4000),
            ..Wishes::default()
        });
        no(Wishes {
            contains: vec!["Veylo/1.0".into()],
            ..Wishes::default()
        });
        elf(
            &path,
            &Wishes {
                newest_glibc: Some("2.39".into()),
                ..Wishes::default()
            },
        )
        .unwrap();
    }
    #[test]
    fn this_very_program_can_be_read() {
        let data = read(&std::env::current_exe().unwrap()).unwrap();
        if cfg!(target_os = "linux") {
            let elf = read_elf(&data).unwrap();
            assert!(elf.needed.iter().any(|name| name.starts_with("libc.so")));
            assert!(elf.glibc.is_some());
        } else if cfg!(windows) {
            let pe = read_pe(&data).unwrap();
            assert!(pe
                .imports
                .iter()
                .any(|name| name.eq_ignore_ascii_case("kernel32.dll")));
        }
    }
}
