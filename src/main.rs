// コンソールの窓を出さない（--selftest の出力は、呼んだ側のコンソールかパイプに出す）
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod autostart;
mod capture;
mod hotkey;
mod overlay;
mod selftest;
mod settings;
mod win;
mod windows_list;

use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn main() {
    unsafe {
        // 座標はすべて物理ピクセルで扱う
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    overlay::register_class();
    match std::env::args().nth(1).as_deref() {
        Some("--selftest") => {
            unsafe {
                // コンソールから起動したときは、そこに出す（パイプのときは何もしない）
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
            selftest::register_class();
            std::process::exit(if selftest::run() { 0 } else { 1 });
        }
        _ => {
            if let Err(e) = app::run() {
                eprintln!("screen-capture: {}", e);
                std::process::exit(1);
            }
        }
    }
}
