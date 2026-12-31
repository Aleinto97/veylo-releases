use std::env;
fn main() {
    println!("cargo:rerun-if-env-changed=VEYLO_FIREBASE_API_KEY");
    println!("cargo:rerun-if-env-changed=VEYLO_FIREBASE_PROJECT");
    println!("cargo:rerun-if-env-changed=VEYLO_GOOGLE_WEB_CLIENT");
    // Set by tools/release.sh: only such a build looks for updates (`updater::enabled`).
    println!("cargo:rerun-if-env-changed=VEYLO_RELEASE_BUILD");
    let has_firebase = ["VEYLO_FIREBASE_API_KEY", "VEYLO_FIREBASE_PROJECT"]
        .iter()
        .all(|k| env::var(k).is_ok_and(|v| !v.trim().is_empty()));
    if !has_firebase {
        println!("cargo:warning=Built without VEYLO_FIREBASE_API_KEY / VEYLO_FIREBASE_PROJECT; sign-in and sync will be disabled");
    }
    let target = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if target == "windows" {
        // The app icon in veylo-dx.exe (Explorer, the taskbar, install.ps1's shortcuts).
        println!("cargo:rerun-if-changed=windows/veylo.ico");
        let icon = std::fs::read("windows/veylo.ico").expect("windows/veylo.ico is there");
        let to = std::path::Path::new(&env::var_os("OUT_DIR").unwrap()).join("veylo.res");
        std::fs::write(&to, resources(&icon).expect("windows/veylo.ico is an icon")).unwrap();
        println!("cargo:rustc-link-arg-bins={}", to.display());
    }
}

/// An icon file as resources (`.res`), which the linker puts in the program: each of its pictures, and the list of
/// them as number one.
fn resources(icon: &[u8]) -> Option<Vec<u8>> {
    const ICON: u16 = 3;
    const LIST_OF_ICONS: u16 = 14;
    let number = |at: usize| Some(u16::from_le_bytes(icon.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| {
        let four = icon.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(four) as usize)
    };
    // (It begins with an empty one, by which it is known for what it is.)
    let mut all = Vec::new();
    add(&mut all, 0, 0, &[]);
    let many = number(4).filter(|_| number(0) == Some(0) && number(2) == Some(1))?;
    let mut list = icon.get(..6)?.to_vec();
    for i in 0..many {
        // Sixteen bytes to each: what it is like, how long it is and where. In the list there is its number instead.
        let at = 6 + 16 * usize::from(i);
        let from = long(at + 12)?;
        add(&mut all, ICON, i + 1, icon.get(from..from + long(at + 8)?)?);
        list.extend(icon.get(at..at + 12)?);
        list.extend((i + 1).to_le_bytes());
    }
    add(&mut all, LIST_OF_ICONS, 1, &list);
    Some(all)
}
fn add(all: &mut Vec<u8>, kind: u16, name: u16, bytes: &[u8]) {
    all.extend((bytes.len() as u32).to_le_bytes());
    all.extend(32_u32.to_le_bytes());
    // (Numbers and no words: that is what the first of each says. Then what an old Windows may do with it in memory, and
    // that it is English.)
    let (how, language) = match kind {
        0 => (0, 0),
        3 => (0x1010, 0x409),
        _ => (0x1030, 0x409),
    };
    for word in [0xffff, kind, 0xffff, name, 0, 0, how, language] {
        all.extend(u16::to_le_bytes(word));
    }
    all.extend([0; 8]);
    all.extend(bytes);
    all.resize(all.len().next_multiple_of(4), 0);
}
