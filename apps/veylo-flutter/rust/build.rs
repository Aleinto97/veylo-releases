fn main() {
    println!("cargo:rerun-if-env-changed=VEYLO_SENTRY_DSN");
    println!("cargo:rerun-if-env-changed=VEYLO_FIREBASE_API_KEY");
    println!("cargo:rerun-if-env-changed=VEYLO_FIREBASE_PROJECT");
    println!("cargo:rerun-if-env-changed=VEYLO_GOOGLE_WEB_CLIENT");
    // The app's version is pubspec.yaml's (`version: 0.14.0+1` -> 0.14.0): releases are tagged with
    // it, and the in-app updater compares against it (apps/veylo-dx/src/updater/release.rs).
    println!("cargo:rerun-if-changed=../pubspec.yaml");
    let pubspec = std::fs::read_to_string("../pubspec.yaml").unwrap_or_default();
    let version = pubspec.lines()
        .find_map(|l| l.strip_prefix("version:"))
        .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').split('+').next().unwrap_or("").to_owned())
        .filter(|v| !v.is_empty());
    match version {
        Some(v) => {
            if v != env!("CARGO_PKG_VERSION") {
                println!("cargo:warning=pubspec.yaml version {v} differs from rust/Cargo.toml {}: keep them equal", env!("CARGO_PKG_VERSION"));
            }
            println!("cargo:rustc-env=VEYLO_APP_VERSION={v}");
        }
        None => println!("cargo:warning=no version in ../pubspec.yaml; the updater uses Cargo.toml's"),
    }
}
