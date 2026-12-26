// コンソールの窓を出さない（--selftest の出力は、呼んだ側のコンソールかパイプに出す）
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod audio;
mod autostart;
mod capture;
mod context_menu;
mod drag_out;
mod draw;
mod editor;
mod gpu;
mod hotkey;
mod image;
mod mp4;
mod overlay;
mod rec_ui;
mod recorder;
mod selftest;
mod selftest_cut;
mod selftest_video;
mod settings;
mod settings_ui;
mod theme;
mod video_editor;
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
    video_editor::register_class();
    rec_ui::register_class();
    settings_ui::register_class();
    match std::env::args().nth(1).as_deref() {
        Some("--selftest") => {
            unsafe {
                // コンソールから起動したときは、そこに出す（パイプのときは何もしない）
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
            selftest::register_class();
            // 選び方: --no-video（動画を試さない）、--audio-device <番号>（試験の音を、その再生デバイスに消音で鳴らす）、
            // --no-input（マウスとキーを動かす試験を飛ばす）、--no-record（録画の試験を飛ばす。試験の音が鳴らない）
            let args: Vec<String> = std::env::args().skip(2).collect();
            let has = |name: &str| args.iter().any(|a| a == name);
            let device = args.iter().position(|a| a == "--audio-device").and_then(|i| args.get(i + 1)).and_then(|n| n.parse().ok());
            let options = selftest::Options { video: !has("--no-video"), audio_device: device, input: !has("--no-input"), record: !has("--no-record") };
            std::process::exit(if selftest::run(options) { 0 } else { 1 });
        }
        arg => {
            drag_out::clean_old();
            // 引数が画像か動画のパスなら、編集画面で開く（右クリックのメニューから呼ばれる）
            let open = arg.filter(|a| !a.starts_with("--")).map(|a| std::path::absolute(a).unwrap_or_else(|_| a.into()));
            if let Err(e) = app::run(open) {
                eprintln!("screen-capture: {}", e);
                std::process::exit(1);
            }
        }
    }
}
