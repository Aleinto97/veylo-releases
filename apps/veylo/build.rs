use std::{env, fs, path::PathBuf};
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
    println!("cargo:rustc-env=VEYLO_MODEL_ROOT=picks-ai");
    let target = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if target == "windows" {
        // The app icon in veylo-dx.exe (Explorer, the taskbar, install.ps1's shortcuts). MSVC
        // hosts use rc.exe; other hosts llvm-rc (or RC_<target>), as the Dioxus build did.
        println!("cargo:rerun-if-changed=windows/veylo.rc");
        println!("cargo:rerun-if-changed=windows/veylo.ico");
        embed_resource::compile("windows/veylo.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("compile the Windows icon resource (windows/veylo.rc)");
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let platform = match (target.as_str(), arch.as_str()) {
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", "x86_64") => "linux-x64",
        ("macos", "aarch64") => "macos-arm64",
        ("windows", "x86_64") => "windows-x64",
        _ => return,
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let assets = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|x| x == "build"))
        .unwrap()
        .parent()
        .unwrap()
        .join("picks-ai");
    for (from, to) in [
        ("model", assets.clone()),
        (platform, assets.join("runtime")),
    ] {
        let dir = PathBuf::from("picks-ai").join(from);
        println!("cargo:rerun-if-changed={}", dir.display());
        if !dir.is_dir() {
            println!("cargo:warning=Missing local recommendation assets");
            continue;
        }
        fs::create_dir_all(&to).unwrap();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_file() {
                fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }
}
