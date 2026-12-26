//! 常駐: 通知領域のアイコン、メニュー、撮るときのキー、録画の始めと終わり。

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::hotkey::HotKey;
use crate::recorder::{self, Recording};
use crate::settings::{self, Settings, KEYS};
use crate::{autostart, capture, context_menu, editor, mp4, overlay, rec_ui, settings_ui, video_editor, win};

const CLASS: PCWSTR = w!("ScreenCaptureResident");
const WM_TRAY: u32 = WM_APP + 1;
/// 渡されたパスを開く（WM_COPYDATA を受けたあと、送り手を待たせないよう、あとで開く）
const WM_OPEN_PENDING: u32 = WM_APP + 2;
/// WM_COPYDATA の dwData: 開く画像のパス（UTF-16）
const COPYDATA_OPEN: usize = 0x5343_4f50;
/// WM_COPYDATA の dwData: 設定画面を開く（2 回目の起動）
const COPYDATA_SETTINGS: usize = 0x5343_5354;
/// 録画が終わった（録画のスレッドから届く）
const WM_REC_DONE: u32 = WM_APP + 3;
/// キーの番号（Settings::keys() の順: 画像、動画、画面全体の録画）
const HOTKEY_IDS: [i32; KEYS] = [1, 2, 3];
const TRAY_ID: u32 = 1;
/// 録画中に、経過時間の表示を書き直す
const TIMER_REC: usize = 1;

const ID_CAPTURE: usize = 1;
const ID_AUTOSTART: usize = 2;
const ID_EXIT: usize = 3;
const ID_SETTINGS: usize = 4;
const ID_OPEN_DIR: usize = 5;
const ID_VIDEO: usize = 6;
const ID_VIDEO_FULL: usize = 7;
const ID_STOP: usize = 8;

/// WM_WTSSESSION_CHANGE の wParam: 画面をロックした
const WTS_SESSION_LOCK: usize = 0x7;
/// WM_POWERBROADCAST の wParam: スリープに入る
const PBT_APMSUSPEND: usize = 0x4;

/// 動いている録画
struct Rec {
    recording: Recording,
    path: PathBuf,
    /// 録っている四角（仮想スクリーンの座標）
    rect: RECT,
    /// 赤い枠の窓
    frame: Option<HWND>,
    /// 利用者が止めたのでないとき、止めた理由
    reason: Option<String>,
    /// 終わったら、アプリも終了する
    quit: bool,
}

struct App {
    hwnd: HWND,
    settings: Settings,
    /// キーを登録できたか（Settings::keys() の順）
    hotkey_ok: [bool; KEYS],
    /// 範囲選択の画面を出している
    capturing: bool,
    rec: Option<Rec>,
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
    d.hIcon = tray_icon();
    win::copy_wide(&mut d.szTip, &tip_text());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
        let _ = DestroyIcon(d.hIcon); // 通知領域は写しを持つ
    }
}

fn is_recording() -> bool {
    with_app(|a| a.rec.is_some()).unwrap_or(false)
}

/// 通知領域のアイコンを、タスク バーのあるモニターの拡大率に合った大きさで読む。録画中は、赤い丸
fn tray_icon() -> HICON {
    unsafe {
        let dpi = FindWindowW(w!("Shell_TrayWnd"), None).map(|h| GetDpiForWindow(h)).unwrap_or(0);
        let dpi = if dpi == 0 { GetDpiForSystem() } else { dpi };
        let size = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
        if is_recording() {
            rec_ui::icon(size)
        } else {
            win::load_icon(size).unwrap_or_default()
        }
    }
}

/// 画面の構成や拡大率が変わったとき、アイコンをその大きさで読み直す
fn update_tray_icon(hwnd: HWND) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_ICON;
    d.hIcon = tray_icon();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        let _ = DestroyIcon(d.hIcon);
    }
}

fn tip_text() -> String {
    with_app(|a| match &a.rec {
        Some(r) => {
            let secs = r.recording.elapsed().map(|d| d.as_secs()).unwrap_or(0);
            format!("録画中 {}（クリックで止める）", recorder::clock(secs))
        }
        None => format!("screen-capture（{} で撮る、{} で動画）", a.settings.hotkey, a.settings.video_hotkey),
    })
    .unwrap_or_default()
}

fn update_tip(hwnd: HWND) {
    let mut d = tray_data(hwnd);
    d.uFlags = NIF_TIP;
    win::copy_wide(&mut d.szTip, &tip_text());
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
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

/// キーを 3 つとも登録する。返すのは、それぞれ登録できたか
fn register_keys(hwnd: HWND, keys: [HotKey; KEYS]) -> [bool; KEYS] {
    let mut ok = [false; KEYS];
    for i in 0..KEYS {
        ok[i] = unsafe { RegisterHotKey(Some(hwnd), HOTKEY_IDS[i], HOT_KEY_MODIFIERS(keys[i].mods) | MOD_NOREPEAT, keys[i].vk).is_ok() };
    }
    ok
}

fn unregister_keys(hwnd: HWND) {
    for id in HOTKEY_IDS {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
}

/// 登録できなかったキーを並べる（`Alt+V、Alt+Shift+V`）
fn failed_keys(keys: [HotKey; KEYS], ok: [bool; KEYS]) -> String {
    let names: Vec<String> = (0..KEYS).filter(|&i| !ok[i]).map(|i| keys[i].to_string()).collect();
    names.join("、")
}

fn register_hotkey(hwnd: HWND) {
    let Some(keys) = with_app(|a| a.settings.keys()) else { return };
    let ok = register_keys(hwnd, keys);
    with_app(|a| a.hotkey_ok = ok);
    if ok != [true; KEYS] {
        notify(
            hwnd,
            "キーを登録できない",
            &format!("{} を登録できない（ほかのアプリが使っているか、同じキーを 2 つに入れている）。設定でキーを変える。アイコンのメニューからは使える。", failed_keys(keys, ok)),
            true,
        );
    }
}

/// いまの設定（設定画面が使う）
pub fn current_settings() -> Settings {
    with_app(|a| a.settings.clone()).unwrap_or_else(|| settings::load().settings)
}

/// キーを外す（設定画面でキーを押して決めている間）
pub fn suspend_hotkey() {
    if let Some(hwnd) = with_app(|a| a.hwnd) {
        unregister_keys(hwnd);
    }
}

/// キーを登録し直す（何も知らせない）
pub fn resume_hotkey() {
    if let Some((hwnd, keys)) = with_app(|a| (a.hwnd, a.settings.keys())) {
        unregister_keys(hwnd);
        let ok = register_keys(hwnd, keys);
        with_app(|a| a.hotkey_ok = ok);
    }
}

/// 設定画面で保存した設定を使う: キーを登録し直し、設定ファイルに書く。
/// 新しいキーを登録できなければ、前のキーに戻して Err
pub fn apply_settings(new: Settings) -> Result<(), String> {
    let (hwnd, old) = with_app(|a| (a.hwnd, a.settings.clone())).ok_or("常駐していない")?;
    let restore = || {
        unregister_keys(hwnd);
        let ok = register_keys(hwnd, old.keys());
        with_app(|a| a.hotkey_ok = ok);
    };
    unregister_keys(hwnd);
    let ok = register_keys(hwnd, new.keys());
    if ok != [true; KEYS] {
        restore();
        return Err(format!("{} はほかのアプリが使っていて登録できない。別のキーにする", failed_keys(new.keys(), ok)));
    }
    if let Err(e) = settings::save(&new) {
        restore();
        return Err(format!("設定ファイルに書けない: {}", e));
    }
    with_app(|a| {
        a.settings = new;
        a.hotkey_ok = [true; KEYS];
    });
    update_tip(hwnd);
    Ok(())
}

/// 動画のファイルか（拡張子で見る）
pub fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

/// ファイルを、種類に合った編集画面で開く（PNG は画像の、MP4 は動画の編集画面）。
/// near があれば、その点のモニターに出す。開けなければ、理由を画面に出す
pub fn open_file(path: &Path, near: Option<POINT>) {
    if is_video(path) {
        video_editor::open_or_report(path, near);
    } else {
        editor::open_or_report(path, near);
    }
}

fn do_capture(hwnd: HWND) {
    // 録画中は撮らない（範囲選択の画面が、動画に写るため）
    if is_recording() {
        return;
    }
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

/// 動画を撮る。full なら、選ぶ画面を出さずに、カーソルのいるモニターをすぐ録る。
/// 録画中なら、止める（新しく始めない）
fn do_video(hwnd: HWND, full: bool) {
    if is_recording() {
        stop_recording(None, false);
        return;
    }
    if !mp4::available() {
        notify(hwnd, "動画を撮れない", "この Windows には、動画を作る部品（Media Foundation）が入っていない。画像は撮れる。", true);
        return;
    }
    // 範囲を選んでいる途中に、もう一度キーが来ても無視する
    if with_app(|a| std::mem::replace(&mut a.capturing, true)) != Some(false) {
        return;
    }
    let rect = if full {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut info);
            Some(info.rcMonitor)
        }
    } else {
        match overlay::select_video(|_| {}) {
            Ok(r) => r,
            Err(e) => {
                notify(hwnd, "録画できない", &e.to_string(), true);
                None
            }
        }
    };
    with_app(|a| a.capturing = false);
    if let Some(rect) = rect {
        start_recording(hwnd, rect);
    }
}

fn start_recording(hwnd: HWND, rect: RECT) {
    let dir = with_app(|a| a.settings.save_dir.clone()).unwrap_or_default();
    let path = match capture::reserve_video(&dir) {
        Ok(p) => p,
        Err(e) => return notify(hwnd, "保存できない", &format!("{}: {}", dir.display(), e), true),
    };
    let Some(req) = recorder::Request::new(rect, &path) else {
        let _ = std::fs::remove_file(&path);
        return notify(hwnd, "録画できない", &format!("範囲が小さすぎる（{0}x{0} 以上にする）", recorder::MIN_SIZE), true);
    };
    unsafe {
        // 範囲選択の画面やメニューが消えきってから録る（動画の頭に写らないように）
        let _ = DwmFlush();
        let _ = DwmFlush();
    }
    let frame = rec_ui::show_frame(req.rect, req.mon_rect);
    let target = hwnd.0 as isize;
    let rect = req.rect;
    let recording = recorder::start(req, move || unsafe {
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_REC_DONE, WPARAM(0), LPARAM(0));
    });
    with_app(|a| a.rec = Some(Rec { recording, path, rect, frame, reason: None, quit: false }));
    update_tray_icon(hwnd);
    update_tip(hwnd);
    unsafe {
        SetTimer(Some(hwnd), TIMER_REC, 500, None);
    }
}

/// 録画を止める合図を出す。動画を閉じ終わると、WM_REC_DONE が届く。
/// reason: 利用者が止めたのでないとき、その理由。quit: 終わったら、アプリも終了する
fn stop_recording(reason: Option<&str>, quit: bool) {
    with_app(|a| {
        if let Some(r) = &mut a.rec {
            if r.reason.is_none() {
                r.reason = reason.map(String::from);
            }
            r.quit |= quit;
            r.recording.stop();
        }
    });
}

/// 録画が終わったあとの始末: 枠とアイコンを戻し、結果を知らせて、動画の編集画面を出す。
/// 録画がまだ動いていたら、止めて、動画を閉じ終わるまで待つ。open が false なら、編集画面は出さない
fn finish_recording(hwnd: HWND, open: bool) {
    let Some(rec) = with_app(|a| a.rec.take()).flatten() else { return };
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_REC);
    }
    rec_ui::close_frame(rec.frame);
    update_tray_icon(hwnd);
    update_tip(hwnd);
    rec.recording.stop();
    let name = rec.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (w, h) = (rec.rect.right - rec.rect.left, rec.rect.bottom - rec.rect.top);
    match rec.recording.join() {
        Ok(o) => {
            let mut text = format!("{}（{}x{}、{}）", name, w, h, recorder::clock((o.duration / 10_000_000) as u64));
            // 知らせておくこと: 自分で止めたのでない、音が入っていない
            let stopped = rec.reason.or(o.stopped.map(|s| format!("録画が止まった（{}）", s)));
            let audio = o.audio_error.map(|e| format!("音は入っていない（{}）", e));
            let notes: Vec<String> = stopped.into_iter().chain(audio).collect();
            if !notes.is_empty() {
                text = format!("{}\n{}", notes.join("\n"), text);
            }
            notify(hwnd, "保存した", &text, !notes.is_empty());
            if open && !rec.quit {
                // 録ったところのモニターに、動画の編集画面を出す
                let center = POINT { x: (rec.rect.left + rec.rect.right) / 2, y: (rec.rect.top + rec.rect.bottom) / 2 };
                video_editor::open_or_report(&rec.path, Some(center));
            }
        }
        Err(e) => notify(hwnd, "録画できない", &e, true),
    }
    if rec.quit {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let (keys, ok) = with_app(|a| (a.settings.keys(), a.hotkey_ok)).unwrap();
        let recording = is_recording();
        // 名前の右に、登録できているキーを出す
        let item = |id: usize, name: &str, key: usize, enabled: bool| {
            let t = if ok[key] { format!("{}\t{}", name, keys[key]) } else { name.to_string() };
            let t: Vec<u16> = t.encode_utf16().chain(Some(0)).collect();
            let _ = AppendMenuW(menu, if enabled { MF_STRING } else { MF_STRING | MF_GRAYED }, id, PCWSTR(t.as_ptr()));
        };
        if recording {
            item(ID_STOP, "録画を止める", 1, true);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("設定…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(ID_CAPTURE, "撮る", 0, !recording);
        if !recording {
            item(ID_VIDEO, "動画を撮る", 1, true);
            item(ID_VIDEO_FULL, "画面全体を録画する", 2, true);
        }
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_DIR, w!("保存先を開く"));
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
            id @ (ID_CAPTURE | ID_VIDEO | ID_VIDEO_FULL) => {
                // メニューが閉じきってから撮る（メニューが写らないように）
                let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(id), LPARAM(0));
            }
            ID_STOP => stop_recording(None, false),
            ID_SETTINGS => settings_ui::open(),
            ID_OPEN_DIR => {
                if let Err(e) = win::open_folder(hwnd, &current_settings().save_dir) {
                    notify(hwnd, "保存先を開けない", &e, true);
                }
            }
            ID_AUTOSTART => {
                let r = if autostart::is_enabled() { autostart::disable() } else { autostart::enable() };
                if let Err(e) = r {
                    notify(hwnd, "自動起動を変えられない", &e.to_string(), true);
                }
            }
            ID_EXIT => {
                if is_recording() {
                    // 動画を閉じてから終わる
                    stop_recording(None, true);
                } else {
                    let _ = DestroyWindow(hwnd);
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY if HOTKEY_IDS.contains(&(wp.0 as i32)) => {
            match wp.0 as i32 {
                1 => do_capture(hwnd),
                id => do_video(hwnd, id == HOTKEY_IDS[2]),
            }
            LRESULT(0)
        }
        WM_COMMAND if wp.0 == ID_CAPTURE => {
            do_capture(hwnd);
            LRESULT(0)
        }
        WM_COMMAND if wp.0 == ID_VIDEO || wp.0 == ID_VIDEO_FULL => {
            do_video(hwnd, wp.0 == ID_VIDEO_FULL);
            LRESULT(0)
        }
        WM_REC_DONE => {
            finish_recording(hwnd, true);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_REC => {
            update_tip(hwnd);
            LRESULT(0)
        }
        // 録画を続けられなくなったとき: そこで止めて、そこまでの動画を残す
        WM_WTSSESSION_CHANGE if wp.0 == WTS_SESSION_LOCK => {
            stop_recording(Some("画面をロックしたので、録画を止めた"), false);
            LRESULT(0)
        }
        WM_POWERBROADCAST if wp.0 == PBT_APMSUSPEND => {
            // スリープに入る前に、動画を閉じ終える
            if is_recording() {
                stop_recording(Some("スリープに入るので、録画を止めた"), false);
                finish_recording(hwnd, false);
            }
            LRESULT(1)
        }
        // ログオフやシャットダウン: 動画を閉じてから終わる
        WM_ENDSESSION if wp.0 != 0 => {
            video_editor::stop_jobs();
            finish_recording(hwnd, false);
            LRESULT(0)
        }
        WM_COMMAND if wp.0 == ID_SETTINGS => {
            settings_ui::open();
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData == COPYDATA_SETTINGS {
                let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_SETTINGS), LPARAM(0));
                return LRESULT(1);
            }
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
                open_file(&p, None);
            }
            LRESULT(0)
        }
        WM_TRAY => {
            match lp.0 as u32 {
                // 録画中は、クリックで止める
                WM_LBUTTONUP if is_recording() => stop_recording(None, false),
                WM_LBUTTONUP => {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(ID_CAPTURE), LPARAM(0));
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if msg == WM_DISPLAYCHANGE {
                // モニターを外した、解像度を変えた、など
                stop_recording(Some("画面の構成が変わったので、録画を止めた"), false);
            }
            update_tray_icon(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // 録画中なら、動画を閉じる
            with_app(|a| a.rec.iter_mut().for_each(|r| r.quit = false));
            finish_recording(hwnd, false);
            // 動画を書き出している途中の編集画面があれば、やめさせる（書きかけのファイルを残さない）
            video_editor::stop_jobs();
            let _ = WTSUnRegisterSessionNotification(hwnd);
            unregister_keys(hwnd);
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

/// 常駐しているものに頼む: 画像のパスがあれば編集画面で開かせ、なければ設定画面を開かせる。渡せたら true
fn send_to_resident(path: Option<&std::path::Path>) -> bool {
    let words: Vec<u16> = path.map(|p| p.as_os_str().to_string_lossy().encode_utf16().collect()).unwrap_or_default();
    let kind = if path.is_some() { COPYDATA_OPEN } else { COPYDATA_SETTINGS };
    // 常駐が立ち上がる途中なら、ウィンドウができるまで少し待つ
    for _ in 0..50 {
        unsafe {
            if let Ok(h) = FindWindowW(CLASS, None) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                // 編集画面を前に出せるように、前に出す権利を渡す
                let _ = AllowSetForegroundWindow(pid);
                let cds = COPYDATASTRUCT { dwData: kind, cbData: (words.len() * 2) as u32, lpData: words.as_ptr() as *mut _ };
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
    // 1 つだけ動かす。2 つ目は、1 つ目に頼んで（画像を開く、なければ設定画面を開く）終わる
    let _mutex = unsafe {
        let m = windows::Win32::System::Threading::CreateMutexW(None, true, w!("Local\\screen-capture-resident"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            match open {
                Some(p) => {
                    if !send_to_resident(Some(&p)) {
                        open_file(&p, None);
                        run_loop();
                    }
                }
                // 引数なしの 2 回目の起動: 設定画面を開かせる
                None => {
                    send_to_resident(None);
                }
            }
            return Ok(());
        }
        m
    };

    let loaded = settings::load();
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    APP.with(|a| {
        *a.borrow_mut() = Some(App { hwnd: HWND::default(), settings: loaded.settings, hotkey_ok: [false; KEYS], capturing: false, rec: None, taskbar_created, pending: Vec::new() })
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
    with_app(|a| a.hwnd = hwnd);
    unsafe {
        // 画面のロックを知らせてもらう（録画を止めるため）
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
    }
    // 前の版で右クリックのメニューに登録してあれば、MP4 にも登録する
    context_menu::upgrade();
    add_tray(hwnd);
    if !loaded.warnings.is_empty() {
        notify(hwnd, "設定ファイルに読めない行がある", &loaded.warnings.join("\n"), true);
    }
    register_hotkey(hwnd);
    if let Some(p) = open {
        open_file(&p, None);
    }
    run_loop();
    Ok(())
}

/// メッセージを流す。常駐なら終了まで。常駐に渡せなかったときは、編集画面がすべて閉じるまで
fn run_loop() {
    let resident = with_app(|_| ()).is_some();
    unsafe {
        let mut msg = MSG::default();
        while (resident || editor::open_count() + video_editor::open_count() > 0) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_sorted_by_extension() {
        assert!(is_video(Path::new(r"C:\a\2026-12-25 101500.mp4")));
        assert!(is_video(Path::new("clip.MP4")));
        assert!(!is_video(Path::new(r"C:\a\2026-12-25 101500.png")));
        assert!(!is_video(Path::new("mp4")));
        assert!(!is_video(Path::new("a.mp4.png")));
    }

    #[test]
    fn failed_keys_are_listed() {
        let keys = Settings::with_defaults(Path::new(".")).keys();
        assert_eq!(failed_keys(keys, [true, false, false]), "Alt+V、Alt+Shift+V");
        assert_eq!(failed_keys(keys, [false, true, true]), "Alt+C");
        assert_eq!(failed_keys(keys, [true, true, true]), "");
    }
}
