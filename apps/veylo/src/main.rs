// A release build on Windows is a GUI program: no console window opens beside Veylo. Its
// command-line flags (--version, --self-test) attach to the terminal that started them (lib.rs).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
fn main() {
    veylo::run();
}
