//! 自動の試験（`screen-capture.exe --selftest`）。
//! モニターごとと、モニターの境目をまたぐ位置に、1 ピクセルのずれでもわかる試験用の画面を出し、
//! (1) 撮った画像から切り出したもの、(2) 重ね合わせの上でドラッグして選んだもの を 1 ピクセルずつ見比べる。
//! 試験用の画面だけを撮る。保存はしない（ほかの窓が写った画像を残さない）。
//! 編集画面の試験は、一時フォルダーに試験用の画像を作って編集し、終わったら消す。
//!
//! 動画の試験（selftest_video.rs）も、ここから呼ぶ。試験用の画面だけを録り、動画は一時フォルダーに作って、終わったら消す。

use std::time::{Duration, Instant};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, bitmap_info, Shot};
use crate::editor::{self, Tool, View};
use crate::image::{self, Doc, Edit, Image};
use crate::{overlay, settings, win};

pub use crate::selftest_video::Options;

const CLASS: PCWSTR = w!("ScreenCapturePattern");
pub const PAT_W: i32 = 301;
pub const PAT_H: i32 = 201;

thread_local! {
    /// 試験用の画面に落とされたファイル
    static DROPPED: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
    /// 試験用の画面を、真っ白にする（動画の試験で、音と同時に絵を変えるため）
    static FLASH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 試験用の画面を真っ白にする・戻す。描き終わってから戻る
pub fn set_flash(hwnd: HWND, on: bool) {
    FLASH.with(|f| f.set(on));
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
    }
}

pub fn register_class() {
    win::register_class(CLASS, Some(pattern_proc));
}

/// 試験用の画面の (x, y) の色（BGRA）
pub fn pattern_px(x: i32, y: i32) -> [u8; 4] {
    if x == 0 || y == 0 || x == PAT_W - 1 || y == PAT_H - 1 {
        return [0xff, 0x00, 0xff, 0xff]; // ふち: マゼンタ
    }
    if (x + y) % 2 == 0 && x < 20 && y < 20 {
        return [0x00, 0x00, 0x00, 0xff]; // 左上の市松
    }
    match (x < PAT_W / 2, y < PAT_H / 2) {
        (true, true) => [0x00, 0x00, 0xff, 0xff],   // 赤
        (false, true) => [0x00, 0xff, 0x00, 0xff],  // 緑
        (true, false) => [0xff, 0x00, 0x00, 0xff],  // 青
        (false, false) => [0x00, 0xff, 0xff, 0xff], // 黄
    }
}

unsafe extern "system" fn pattern_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => LRESULT(0),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut px = Vec::with_capacity((PAT_W * PAT_H * 4) as usize);
            let flash = FLASH.with(|f| f.get());
            for y in 0..PAT_H {
                for x in 0..PAT_W {
                    px.extend_from_slice(&if flash { [0xff; 4] } else { pattern_px(x, y) });
                }
            }
            let info = bitmap_info(PAT_W, PAT_H);
            SetDIBitsToDevice(hdc, 0, 0, PAT_W as u32, PAT_H as u32, 0, 0, 0, PAT_H as u32, px.as_ptr() as *const _, &info, DIB_RGB_COLORS);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DROPFILES => {
            let h = HDROP(wp.0 as *mut _);
            let mut buf = [0u16; 1024];
            let n = DragQueryFileW(h, 0, Some(&mut buf)) as usize;
            DragFinish(h);
            DROPPED.with(|d| *d.borrow_mut() = Some(String::from_utf16_lossy(&buf[..n]).into()));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn pump(d: Duration) {
    let end = Instant::now() + d;
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = DwmFlush();
    }
}

fn mismatches(s: &Shot) -> Option<usize> {
    if s.w != PAT_W || s.h != PAT_H {
        return None;
    }
    let mut n = 0;
    for y in 0..PAT_H {
        for x in 0..PAT_W {
            let i = ((y * PAT_W + x) * 4) as usize;
            if s.px[i..i + 3] != pattern_px(x, y)[..3] {
                n += 1;
            }
        }
    }
    Some(n)
}

pub fn mouse(flags: MOUSE_EVENT_FLAGS) {
    let inp = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn monitors() -> Vec<(HMONITOR, RECT)> {
    let mut v: Vec<(HMONITOR, RECT)> = Vec::new();
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *r));
        TRUE
    }
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn show_pattern(x: i32, y: i32) -> windows::core::Result<HWND> {
    unsafe {
        let h = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("screen-capture selftest"),
            WS_POPUP,
            x,
            y,
            PAT_W,
            PAT_H,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        win::no_round(h);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(h);
        Ok(h)
    }
}

pub enum Step {
    Move(i32, i32),
    Down,
    Up,
    Esc,
    /// 画面（重ね合わせを含む）を撮り、各点が枠の色か（true）、そうでないか（false）を見る
    Frame(Vec<(i32, i32, bool)>),
}

const FRAME_BGR: [u8; 3] = [0xff, 0xcc, 0x00]; // 水色（メモリーの中は B, G, R の順）
/// 動画の範囲選択の枠（赤）
pub const VIDEO_FRAME_BGR: [u8; 3] = [0x30, 0x30, 0xff];

/// 枠の太さ（overlay と同じ計算）
pub fn frame_thickness(dpi: u32) -> i32 {
    (3 * dpi as i32 / 96).max(1)
}

pub fn dpi_at(x: i32, y: i32) -> u32 {
    crate::windows_list::monitors()
        .into_iter()
        .find(|m| x >= m.rect.left && x < m.rect.right && y >= m.rect.top && y < m.rect.bottom)
        .map(|m| m.dpi)
        .unwrap_or(96)
}

pub fn key(vk: VIRTUAL_KEY, up: bool) {
    let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    let inp = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

/// 別のスレッドで、steps のとおりにマウスとキーを動かす（重ね合わせが出ている間、こちらのスレッドは戻らないため）。
/// 枠の色（frame_bgr）の見まちがいは、errors に入れる
pub fn run_steps(steps: Vec<Step>, errors: std::sync::Arc<std::sync::Mutex<Vec<String>>>, frame_bgr: [u8; 3]) {
    let fe = errors;
    std::thread::spawn(move || unsafe {
        std::thread::sleep(Duration::from_millis(200));
        for st in steps {
            match st {
                Step::Move(x, y) => {
                    let _ = SetCursorPos(x, y);
                }
                Step::Down => mouse(MOUSEEVENTF_LEFTDOWN),
                Step::Up => mouse(MOUSEEVENTF_LEFTUP),
                Step::Esc => {
                    std::thread::sleep(Duration::from_millis(200));
                    key(VK_ESCAPE, false);
                    key(VK_ESCAPE, true);
                }
                Step::Frame(points) => {
                    std::thread::sleep(Duration::from_millis(200));
                    match capture::capture(capture::virtual_rect()) {
                        Ok(sh) => {
                            for (x, y, want) in points {
                                let i = (((y - sh.y) * sh.w + (x - sh.x)) * 4) as usize;
                                let got = sh.px[i..i + 3] == frame_bgr;
                                if got != want {
                                    fe.lock().unwrap().push(format!("({},{}) が枠の色{}", x, y, if want { "でない" } else { "になっている" }));
                                }
                            }
                        }
                        Err(e) => fe.lock().unwrap().push(format!("画面を撮れない: {}", e)),
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    });
}

/// 重ね合わせを出し、steps のとおりにマウスとキーを動かして、選ばれたものを返す。
/// 重ね合わせを出せなかったときは None
fn overlay_with(name: &str, what: &str, steps: Vec<Step>, ok: &mut bool) -> Option<windows::core::Result<Option<Shot>>> {
    let frame_errors = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let fe = frame_errors.clone();
    let t0 = Instant::now();
    let mut placed = true;
    let mut shown_ms = 0;
    let got = overlay::select_region(|ov| {
        shown_ms = t0.elapsed().as_millis();
        let vr = capture::virtual_rect();
        let mut owr = RECT::default();
        let mut p = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetWindowRect(ov, &mut owr);
            let _ = ClientToScreen(ov, &mut p);
        }
        if owr != vr || p.x != vr.left || p.y != vr.top {
            println!("[{}] !! 重ね合わせの位置がずれた: window={:?} client0=({},{}) virtual={:?}", name, owr, p.x, p.y, vr);
            placed = false;
        }
        run_steps(steps, fe, FRAME_BGR);
    });
    *ok &= placed;
    let errs = frame_errors.lock().unwrap();
    if !errs.is_empty() {
        println!("[{}] {}: !! 枠: {}", name, what, errs.join("、"));
        *ok = false;
    }
    drop(errs);
    if what == "ドラッグで選ぶ" {
        println!("[{}] 重ね合わせが出るまで {} ms", name, shown_ms);
    }
    if let Err(e) = &got {
        println!("[{}] {}: 重ね合わせを出せない: {}", name, what, e);
        *ok = false;
        return None;
    }
    Some(got)
}

/// 撮れた画像が試験用の画面と一致するか。in_monitor が Some((モニター, 試験用の画面)) なら、
/// 画像はモニター全体で、その中の試験用の画面の位置を見る
fn expect_pattern(name: &str, what: &str, got: Option<windows::core::Result<Option<Shot>>>, in_monitor: Option<(RECT, RECT)>) -> bool {
    let s = match got {
        Some(Ok(Some(s))) => s,
        Some(Ok(None)) => {
            println!("[{}] {}: !! 何も撮れなかった", name, what);
            return false;
        }
        _ => return false,
    };
    let (part, size_ok) = match in_monitor {
        Some((mr, wr)) => {
            let size_ok = s.w == mr.right - mr.left && s.h == mr.bottom - mr.top;
            let part = if size_ok { s.crop(RECT { left: wr.left - mr.left + s.x, top: wr.top - mr.top + s.y, right: wr.right - mr.left + s.x, bottom: wr.bottom - mr.top + s.y }) } else { s.clone() };
            (part, size_ok)
        }
        None => (s.clone(), true),
    };
    let m = if size_ok { mismatches(&part) } else { None };
    println!("[{}] {}: {}x{}、{}", name, what, s.w, s.h, describe(m));
    m == Some(0)
}

fn describe(m: Option<usize>) -> String {
    match m {
        Some(n) => format!("違うピクセル {}", n),
        None => "大きさが違う".into(),
    }
}

pub fn run(options: Options) -> bool {
    let mut ok = true;
    let mons = monitors();
    println!("アーキテクチャ: {}", std::env::consts::ARCH);
    println!("仮想スクリーン: {:?}", capture::virtual_rect());
    for (m, r) in &mons {
        let (mut dx, mut dy) = (0u32, 0u32);
        unsafe {
            let _ = GetDpiForMonitor(*m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        }
        println!("モニター: {:?}  拡大率 {}%", r, dx * 100 / 96);
    }

    // 設定のキーを登録できるか（常駐している screen-capture があれば、それが使っている）
    let loaded = settings::load();
    for w in &loaded.warnings {
        println!("設定: {}", w);
    }
    let k = loaded.settings.hotkey;
    unsafe {
        let r = RegisterHotKey(None, 99, HOT_KEY_MODIFIERS(k.mods) | MOD_NOREPEAT, k.vk);
        println!("{} の登録: {}", k, if r.is_ok() { "できた" } else { "できない（ほかのアプリか、常駐中の screen-capture が使っている）" });
        if r.is_ok() {
            let _ = UnregisterHotKey(None, 99);
        }
    }

    // 試験用の画面を出す位置: モニターごとに 1 つ（中途半端な位置）と、横に並んだモニターの境目をまたぐ位置
    let mut spots: Vec<(String, i32, i32, Option<RECT>)> = Vec::new();
    for (i, (_, mr)) in mons.iter().enumerate() {
        spots.push((format!("モニター {}", i), mr.left + (mr.right - mr.left) / 3 + 7, mr.top + (mr.bottom - mr.top) / 3 + 5, Some(*mr)));
    }
    for (i, (_, a)) in mons.iter().enumerate() {
        for (j, (_, b)) in mons.iter().enumerate() {
            let (top, bottom) = (a.top.max(b.top), a.bottom.min(b.bottom));
            if a.right == b.left && bottom - top > PAT_H + 20 {
                spots.push((format!("モニター {}→{} の境目", i, j), a.right - PAT_W / 2, top + (bottom - top) / 2 - PAT_H / 2, None));
            }
        }
    }

    let mut orig_cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut orig_cursor);
    }
    for (name, x, y, monitor) in spots {
        let hwnd = match show_pattern(x, y) {
            Ok(h) => h,
            Err(e) => {
                println!("[{}] 試験用の画面を出せない: {}", name, e);
                ok = false;
                continue;
            }
        };
        pump(Duration::from_millis(400));
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut wr);
        }
        if wr != (RECT { left: x, top: y, right: x + PAT_W, bottom: y + PAT_H }) {
            println!("[{}] !! 試験用の画面の位置がずれた: {:?}", name, wr);
            ok = false;
        }

        // 1. 撮った画像から切り出す
        let m1 = capture::capture(capture::virtual_rect()).map(|s| mismatches(&s.crop(wr)));
        match m1 {
            Ok(m) => {
                println!("[{}] 撮影して切り出し: {}", name, describe(m));
                ok &= m == Some(0);
            }
            Err(e) => {
                println!("[{}] 撮影できない: {}", name, e);
                ok = false;
            }
        }

        if options.input {
            // 2. 重ね合わせの上で、試験用の画面の左上から右下までドラッグする
            let (l, t, r, b) = (wr.left, wr.top, wr.right - 1, wr.bottom - 1);
            let mut drag = vec![Step::Move(l, t), Step::Down];
            drag.extend((1..=10).map(|k| Step::Move(l + (r - l) * k / 10, t + (b - t) * k / 10)));
            drag.push(Step::Up);
            let got = overlay_with(&name, "ドラッグで選ぶ", drag, &mut ok);
            ok &= expect_pattern(&name, "ドラッグで選ぶ", got, None);

            // 3. 試験用の画面の縁（左の辺の内側 1 ピクセル）をクリック → そのウィンドウ
            let mid_y = (wr.top + wr.bottom) / 2;
            // 枠は外側に描く: 外側の t ピクセルが枠の色、その外とウィンドウの中は枠の色でない
            // 太さは、ウィンドウの真ん中があるモニターの拡大率で決まる（境目をまたぐとき、左端のモニターとは違うことがある）
            let t = frame_thickness(dpi_at((wr.left + wr.right) / 2, mid_y));
            let check = Step::Frame(vec![(wr.left - 1, mid_y, true), (wr.left - t, mid_y, true), (wr.left - t - 1, mid_y, false), (wr.left, mid_y, false), (wr.right, mid_y, true), (wr.right - 1, mid_y, false)]);
            let got = overlay_with(&name, "ウィンドウの縁をクリック", vec![Step::Move(wr.left + 1, mid_y), check, Step::Down, Step::Up], &mut ok);
            ok &= expect_pattern(&name, "ウィンドウの縁をクリック", got, None);

            // 4. 試験用の画面の中ほどをクリック → 何も撮らず、Esc で閉じる
            //    （真ん中だと、境目をまたぐ位置ではモニターの端に当たるので、左から 4 分の 1 の所）
            let (cx, cy) = (wr.left + PAT_W / 4, mid_y);
            let got = overlay_with(&name, "中ほどをクリック", vec![Step::Move(cx, cy), Step::Down, Step::Up, Step::Esc], &mut ok);
            match got {
                Some(Ok(None)) => println!("[{}] 中ほどをクリック: 何も撮らない（OK）", name),
                Some(Ok(Some(s))) => {
                    println!("[{}] 中ほどをクリック: !! {}x{} を撮ってしまった", name, s.w, s.h);
                    ok = false;
                }
                _ => ok = false,
            }

            // 5. モニターの上の辺の真ん中（端のピクセル）をクリック → そのモニター
            if let Some(mr) = monitor {
                // モニター全体は、枠を内側に描く
                let mx = (mr.left + mr.right) / 2;
                let t = frame_thickness(dpi_at(mx, mr.top));
                let check = Step::Frame(vec![(mx, mr.top, true), (mx, mr.top + t - 1, true), (mr.left, mr.top + (mr.bottom - mr.top) / 2, true), (mr.right - 1, mr.bottom - 1, true)]);
                let got = overlay_with(&name, "モニターの端をクリック", vec![Step::Move(mx, mr.top), check, Step::Down, Step::Up], &mut ok);
                ok &= expect_pattern(&name, "モニターの端をクリック", got, Some((mr, wr)));
            }
        }
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        pump(Duration::from_millis(100));
    }
    // 編集画面: 等倍で表示される画像と、縮めて表示される画像
    let center = mons.first().map(|(_, r)| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }).unwrap_or_default();
    if options.input {
        ok &= editor_test("編集画面（等倍）", 400, 300, center);
        ok &= editor_test("編集画面（縮めて表示）", 4000, 3000, center);
    } else {
        println!("マウスとキーを動かす試験（範囲選択、編集画面）は、していない（--no-input）");
    }
    // 動画
    if options.video {
        ok &= crate::selftest_video::run(&options);
    } else {
        println!("動画の試験は、していない（--no-video）");
    }

    if options.input {
        unsafe {
            let _ = SetCursorPos(orig_cursor.x, orig_cursor.y);
        }
    }
    println!("{}", if ok { "結果: OK" } else { "結果: NG" });
    ok
}

/// 試験用の画像: どのピクセルも、となりと色が違う
fn editor_image(w: i32, h: i32) -> Image {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&[(x * 7 ^ y) as u8, (y * 3 + x) as u8, (x + y * 5) as u8, 255]);
        }
    }
    Image::new(w, h, px)
}

fn drag(a: (i32, i32), b: (i32, i32)) {
    unsafe {
        let _ = SetCursorPos(a.0, a.1);
        pump(Duration::from_millis(50));
        mouse(MOUSEEVENTF_LEFTDOWN);
        for k in 1..=10 {
            let _ = SetCursorPos(a.0 + (b.0 - a.0) * k / 10, a.1 + (b.1 - a.1) * k / 10);
            pump(Duration::from_millis(20));
        }
        mouse(MOUSEEVENTF_LEFTUP);
        pump(Duration::from_millis(200));
    }
}

/// 編集画面の「ドラッグ」から、試験用の画面へドラッグして、渡ったファイルを読む
fn drag_out_to_pattern(hwnd: HWND) -> Result<Image, String> {
    let from = editor::drag_button_on_screen(hwnd).ok_or("「ドラッグ」の位置がわからない")?;
    let path = drag_to_pattern(hwnd, from, 3000)?;
    let img = image::load_png(&path).map_err(|e| format!("渡ったファイルを読めない: {}", e));
    remove_copy(&path);
    img
}

/// ドラッグで渡すために作った写しを、フォルダーごと消す
pub fn remove_copy(path: &std::path::Path) {
    if let Some(dir) = path.parent().filter(|_| crate::drag_out::is_copy(path)) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 編集画面の from（「ドラッグ」のボタン）から、試験用の画面へドラッグして、渡ったファイルのパスを返す。
/// wait_ms は、動き始めたあと、写しができるのを待つ時間
pub fn drag_to_pattern(hwnd: HWND, from: (i32, i32), wait_ms: u64) -> Result<std::path::PathBuf, String> {
    let (x, y) = (from.0 - PAT_W / 2, from.1 + 150);
    let target = show_pattern(x, y).map_err(|e| e.to_string())?;
    unsafe {
        DragAcceptFiles(target, true);
    }
    pump(Duration::from_millis(200));
    DROPPED.with(|d| *d.borrow_mut() = None);
    let to = (x + PAT_W / 2, y + PAT_H / 2);
    // ドラッグの間は編集画面の処理が戻らないので、別のスレッドからマウスを動かす
    // ドラッグしている間、編集画面が隠れているか
    let editor = hwnd.0 as isize;
    let t = std::thread::spawn(move || unsafe {
        let _ = SetCursorPos(from.0, from.1);
        std::thread::sleep(Duration::from_millis(100));
        mouse(MOUSEEVENTF_LEFTDOWN);
        std::thread::sleep(Duration::from_millis(100));
        for k in 1..=20 {
            let _ = SetCursorPos(from.0 + (to.0 - from.0) * k / 20, from.1 + (to.1 - from.1) * k / 20);
            // 動き始めたあと、大きな画像では写しを書くのに時間がかかる
            std::thread::sleep(Duration::from_millis(if k == 10 { wait_ms } else { 30 }));
        }
        std::thread::sleep(Duration::from_millis(300));
        let hidden = !IsWindowVisible(HWND(editor as *mut _)).as_bool();
        mouse(MOUSEEVENTF_LEFTUP);
        hidden
    });
    while !t.is_finished() {
        pump(Duration::from_millis(50));
    }
    let hidden = t.join().unwrap_or(false);
    pump(Duration::from_millis(500));
    unsafe {
        let _ = DestroyWindow(target);
    }
    let path = DROPPED.with(|d| d.borrow_mut().take()).ok_or("「ドラッグ」で、ファイルが渡らない")?;
    if !hidden {
        return Err("「ドラッグ」の間、編集画面が隠れない".into());
    }
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return Err("「ドラッグ」のあと、編集画面が出ない".into());
    }
    Ok(path)
}

/// 試験用の画像を一時フォルダーに作って編集画面で開き、マウスでモザイクと塗りつぶしをかけ、Ctrl+S で保存する。
/// 保存したファイルが、同じ四角に image.rs でかけた結果と 1 ピクセルずつ一致するかを見る
fn editor_test(name: &str, w: i32, h: i32, near: POINT) -> bool {
    let dir = std::env::temp_dir().join(format!("screen-capture-selftest-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("editor.png");
    let orig = editor_image(w, h);
    let result = (|| -> Result<String, String> {
        image::save_over(&orig, &path).map_err(|e| format!("試験用の画像を作れない: {}", e))?;
        let hwnd = editor::open(&path, Some(near))?;
        pump(Duration::from_millis(500));
        let (vr, iw, ih) = editor::view_on_screen(hwnd).ok_or("表示の位置がわからない")?;
        let v = View { x: vr.left, y: vr.top, w: vr.right - vr.left, h: vr.bottom - vr.top };
        let at = |fx: i32, fy: i32| (v.x + v.w * fx / 100, v.y + v.h * fy / 100);
        let mut want = Doc::new(orig.clone());
        let red = [0, 0, 255];
        for (tool, a, b) in [(Tool::Mosaic, at(20, 25), at(60, 70)), (Tool::Fill, at(50, 10), at(90, 50))] {
            editor::set_tool(hwnd, tool, red);
            drag(a, b);
            let r = overlay::sel_rect(editor::to_image(v, iw, ih, a), editor::to_image(v, iw, ih, b));
            want.apply(match tool {
                Tool::Mosaic => Edit::Mosaic(r),
                Tool::Fill => Edit::Fill(r, red),
            });
        }
        // 保存する前に「ドラッグ」で渡す: 編集した結果が渡り、元のファイルは変わらない
        let sent = drag_out_to_pattern(hwnd)?;
        if sent.px != want.img.px {
            return Err("「ドラッグ」で渡した画像が、編集した結果と違う".into());
        }
        if image::load_png(&path).map_err(|e| e.to_string())? != orig {
            return Err("「ドラッグ」で渡したら、元のファイルが変わった".into());
        }
        win::bring_to_front(hwnd);
        pump(Duration::from_millis(100));
        key(VK_CONTROL, false);
        key(VIRTUAL_KEY(b'S' as u16), false);
        key(VIRTUAL_KEY(b'S' as u16), true);
        key(VK_CONTROL, true);
        pump(Duration::from_millis(500));
        let got = image::load_png(&path).map_err(|e| format!("保存した画像を読めない: {}", e))?;
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        pump(Duration::from_millis(300));
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            // 保存していない（Ctrl+S が届かなかった）と、保存するかを聞かれて残る
            return Err("編集画面が閉じない（保存されていない）".into());
        }
        if got == orig {
            return Err("保存した画像が元のまま（編集か保存が届かなかった）".into());
        }
        let n = got.px.chunks_exact(4).zip(want.img.px.chunks_exact(4)).filter(|(a, b)| a[..3] != b[..3]).count();
        let scale = if v.w == iw { "等倍".to_string() } else { format!("{}x{} を {}x{} で表示", iw, ih, v.w, v.h) };
        if n == 0 {
            Ok(format!("{}、モザイクと塗りつぶしを保存: 違うピクセル 0、ドラッグで渡すのも OK", scale))
        } else {
            Err(format!("{}、!! 違うピクセル {}", scale, n))
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    match result {
        Ok(m) => {
            println!("[{}] {}", name, m);
            true
        }
        Err(m) => {
            println!("[{}] !! {}", name, m);
            false
        }
    }
}
