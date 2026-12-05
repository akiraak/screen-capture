//! 常駐: 通知領域のアイコン、メニュー、撮るときのキー。

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::{self, Settings};
use crate::{autostart, capture, overlay, win};

const CLASS: PCWSTR = w!("ScreenCaptureResident");
const WM_TRAY: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;

const ID_CAPTURE: usize = 1;
const ID_AUTOSTART: usize = 2;
const ID_EXIT: usize = 3;

struct App {
    settings: Settings,
    hotkey_ok: bool,
    capturing: bool,
    taskbar_created: u32,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: TRAY_ID, ..Default::default() }
}

fn add_tray(hwnd: HWND) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
    let tip = with_app(|a| format!("screen-capture（{} で撮る）", a.settings.hotkey)).unwrap_or_default();
    win::copy_wide(&mut d.szTip, &tip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
    }
}

fn remove_tray(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
    }
}

/// 通知（バルーン）を出す
pub fn notify(hwnd: HWND, title: &str, text: &str, warning: bool) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_INFO;
    win::copy_wide(&mut d.szInfoTitle, title);
    win::copy_wide(&mut d.szInfo, text);
    d.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO | NIIF_NOSOUND };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

fn register_hotkey(hwnd: HWND) {
    let Some(k) = with_app(|a| a.settings.hotkey) else { return };
    let ok = unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, HOT_KEY_MODIFIERS(k.mods) | MOD_NOREPEAT, k.vk).is_ok() };
    with_app(|a| a.hotkey_ok = ok);
    if !ok {
        notify(
            hwnd,
            "キーを登録できない",
            &format!("{} はほかのアプリが使っていて、登録できない。設定でキーを変える。アイコンのメニューの「撮る」は使える。", k),
            true,
        );
    }
}

fn do_capture(hwnd: HWND) {
    // 撮っている途中に、もう一度キーが来ても無視する
    if with_app(|a| std::mem::replace(&mut a.capturing, true)) != Some(false) {
        return;
    }
    let dir = with_app(|a| a.settings.save_dir.clone()).unwrap_or_default();
    match overlay::select_region(|_| {}) {
        Ok(Some(shot)) => match capture::save_png(&shot, &dir) {
            Ok(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                notify(hwnd, "保存した", &format!("{}（{}x{}）", name, shot.w, shot.h), false);
            }
            Err(e) => notify(hwnd, "保存できない", &format!("{}: {}", dir.display(), e), true),
        },
        Ok(None) => {}
        Err(e) => notify(hwnd, "撮れない", &e.to_string(), true),
    }
    with_app(|a| a.capturing = false);
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let (hotkey, hotkey_ok) = with_app(|a| (a.settings.hotkey, a.hotkey_ok)).unwrap();
        let cap = if hotkey_ok { format!("撮る\t{}", hotkey) } else { "撮る".to_string() };
        let cap: Vec<u16> = cap.encode_utf16().chain(Some(0)).collect();
        let _ = AppendMenuW(menu, MF_STRING, ID_CAPTURE, PCWSTR(cap.as_ptr()));
        let auto = if autostart::is_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | auto, ID_AUTOSTART, w!("ログオン時に起動する"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("終了"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // 前に出しておかないと、メニューの外をクリックしても閉じない
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_CAPTURE => {
                // メニューが閉じきってから撮る（メニューが写らないように）
                let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_CAPTURE), LPARAM(0));
            }
            ID_AUTOSTART => {
                let r = if autostart::is_enabled() { autostart::disable() } else { autostart::enable() };
                if let Err(e) = r {
                    notify(hwnd, "自動起動を変えられない", &e.to_string(), true);
                }
            }
            ID_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
            do_capture(hwnd);
            LRESULT(0)
        }
        WM_COMMAND if wp.0 == ID_CAPTURE => {
            do_capture(hwnd);
            LRESULT(0)
        }
        WM_TRAY => {
            match lp.0 as u32 {
                WM_LBUTTONUP => {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_CAPTURE), LPARAM(0));
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            remove_tray(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => {
            // エクスプローラーが立ち上がり直したら、アイコンを出し直す
            if with_app(|a| a.taskbar_created) == Some(msg) && msg != 0 {
                add_tray(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

/// 常駐する。終了するまで戻らない
pub fn run() -> windows::core::Result<()> {
    // 1 つだけ動かす。2 つ目は何もせずに終わる
    let _mutex = unsafe {
        let m = windows::Win32::System::Threading::CreateMutexW(None, true, w!("Local\\screen-capture-resident"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        m
    };

    let loaded = settings::load();
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    APP.with(|a| {
        *a.borrow_mut() = Some(App { settings: loaded.settings, hotkey_ok: false, capturing: false, taskbar_created })
    });

    win::register_class(CLASS, Some(proc_));
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("screen-capture"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?
    };
    add_tray(hwnd);
    if !loaded.warnings.is_empty() {
        notify(hwnd, "設定ファイルに読めない行がある", &loaded.warnings.join("\n"), true);
    }
    register_hotkey(hwnd);

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
