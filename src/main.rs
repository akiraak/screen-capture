// コンソールの窓を出さない（--selftest の出力は、呼んだ側のコンソールかパイプに出す）
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod autostart;
mod capture;
mod context_menu;
mod drag_out;
mod draw;
mod editor;
mod hotkey;
mod image;
mod overlay;
mod selftest;
mod settings;
mod settings_ui;
mod theme;
mod win;
mod windows_list;

use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn main() {
    unsafe {
        // 座標はすべて物理ピクセルで扱う
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    draw::startup();
    unsafe {
        // フォルダーを選ぶ画面（COM）と、編集画面からのドラッグ（OLE）のため
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    overlay::register_class();
    editor::register_class();
    settings_ui::register_class();
    match std::env::args().nth(1).as_deref() {
        Some("--selftest") => {
            unsafe {
                // コンソールから起動したときは、そこに出す（パイプのときは何もしない）
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
            selftest::register_class();
            std::process::exit(if selftest::run() { 0 } else { 1 });
        }
        arg => {
            drag_out::clean_old();
            // 引数が画像のパスなら、編集画面で開く（右クリックのメニューから呼ばれる）
            let open = arg.filter(|a| !a.starts_with("--")).map(|a| std::path::absolute(a).unwrap_or_else(|_| a.into()));
            if let Err(e) = app::run(open) {
                eprintln!("screen-capture: {}", e);
                std::process::exit(1);
            }
        }
    }
}
