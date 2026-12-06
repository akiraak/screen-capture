//! 常駐: 通知領域のアイコン、メニュー、撮るときのキー。

use std::cell::RefCell;
use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::{self, Settings};
use crate::{autostart, capture, editor, overlay, win};

const CLASS: PCWSTR = w!("ScreenCaptureResident");
const WM_TRAY: u32 = WM_APP + 1;
/// 渡されたパスを開く（WM_COPYDATA を受けたあと、送り手を待たせないよう、あとで開く）
const WM_OPEN_PENDING: u32 = WM_APP + 2;
/// WM_COPYDATA の dwData: 開く画像のパス（UTF-16）
const COPYDATA_OPEN: usize = 0x5343_4f50;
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
    pending: Vec<PathBuf>,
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
                // 撮ったところのモニターに編集画面を出す
                let center = POINT { x: shot.x + shot.w / 2, y: shot.y + shot.h / 2 };
                with_app(|a| a.capturing = false);
                editor::open_or_report(&path, Some(center));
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
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData != COPYDATA_OPEN || cds.lpData.is_null() {
                return LRESULT(0);
            }
            let words = std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2);
            let path = PathBuf::from(String::from_utf16_lossy(words));
            with_app(|a| a.pending.push(path));
            let _ = PostMessageW(Some(hwnd), WM_OPEN_PENDING, WPARAM(0), LPARAM(0));
            LRESULT(1)
        }
        WM_OPEN_PENDING => {
            for p in with_app(|a| std::mem::take(&mut a.pending)).unwrap_or_default() {
                editor::open_or_report(&p, None);
            }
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

/// 常駐しているものに、画像のパスを渡して開かせる。渡せたら true
fn send_to_resident(path: &std::path::Path) -> bool {
    let words: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    // 常駐が立ち上がる途中なら、ウィンドウができるまで少し待つ
    for _ in 0..50 {
        unsafe {
            if let Ok(h) = FindWindowW(CLASS, None) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                // 編集画面を前に出せるように、前に出す権利を渡す
                let _ = AllowSetForegroundWindow(pid);
                let cds = COPYDATASTRUCT { dwData: COPYDATA_OPEN, cbData: (words.len() * 2) as u32, lpData: words.as_ptr() as *mut _ };
                let r = SendMessageW(h, WM_COPYDATA, None, Some(LPARAM(&cds as *const _ as isize)));
                return r.0 != 0;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// 常駐する。終了するまで戻らない。open が渡されたら、その画像を編集画面で開く
/// （常駐しているものがあれば、そちらで開かせて、すぐ戻る）
pub fn run(open: Option<PathBuf>) -> windows::core::Result<()> {
    // 1 つだけ動かす。2 つ目は、開く画像があれば 1 つ目に渡して終わる
    let _mutex = unsafe {
        let m = windows::Win32::System::Threading::CreateMutexW(None, true, w!("Local\\screen-capture-resident"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(p) = open {
                if !send_to_resident(&p) {
                    editor::open_or_report(&p, None);
                    run_loop();
                }
            }
            return Ok(());
        }
        m
    };

    let loaded = settings::load();
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    APP.with(|a| {
        *a.borrow_mut() = Some(App { settings: loaded.settings, hotkey_ok: false, capturing: false, taskbar_created, pending: Vec::new() })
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
    if let Some(p) = open {
        editor::open_or_report(&p, None);
    }
    run_loop();
    Ok(())
}

/// メッセージを流す。常駐なら終了まで。常駐に渡せなかったときは、編集画面がすべて閉じるまで
fn run_loop() {
    let resident = with_app(|_| ()).is_some();
    unsafe {
        let mut msg = MSG::default();
        while (resident || editor::open_count() > 0) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
