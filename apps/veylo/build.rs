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
    // `eframe`: the window is eframe's, and not our own (crates/window). `wgpu`: there is a second renderer.
    println!("cargo::rustc-check-cfg=cfg(eframe, wgpu)");
    if env::var_os("CARGO_FEATURE_WEBOS").is_none() && target != "linux" {
        println!("cargo::rustc-cfg=eframe");
        if target != "android" {
            println!("cargo::rustc-cfg=wgpu");
        }
    }
    if target == "windows" {
        // The app icon in veylo-dx.exe (Explorer, the taskbar, install.ps1's shortcuts). MSVC
        // hosts use rc.exe; other hosts llvm-rc (or RC_<target>), as the Dioxus build did.
        println!("cargo:rerun-if-changed=windows/veylo.rc");
        println!("cargo:rerun-if-changed=windows/veylo.ico");
        embed_resource::compile("windows/veylo.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("compile the Windows icon resource (windows/veylo.rc)");
    }
}
