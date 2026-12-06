//! 自動の試験（`screen-capture.exe --selftest`）。
//! モニターごとと、モニターの境目をまたぐ位置に、1 ピクセルのずれでもわかる試験用の画面を出し、
//! (1) 撮った画像から切り出したもの、(2) 重ね合わせの上でドラッグして選んだもの を 1 ピクセルずつ見比べる。
//! 試験用の画面だけを撮る。保存はしない（ほかの窓が写った画像を残さない）。

use std::time::{Duration, Instant};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, bitmap_info, Shot};
use crate::{overlay, settings, win};

const CLASS: PCWSTR = w!("ScreenCapturePattern");
const PAT_W: i32 = 301;
const PAT_H: i32 = 201;

pub fn register_class() {
    win::register_class(CLASS, Some(pattern_proc));
}

/// 試験用の画面の (x, y) の色（BGRA）
fn pattern_px(x: i32, y: i32) -> [u8; 4] {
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
            for y in 0..PAT_H {
                for x in 0..PAT_W {
                    px.extend_from_slice(&pattern_px(x, y));
                }
            }
            let info = bitmap_info(PAT_W, PAT_H);
            SetDIBitsToDevice(hdc, 0, 0, PAT_W as u32, PAT_H as u32, 0, 0, 0, PAT_H as u32, px.as_ptr() as *const _, &info, DIB_RGB_COLORS);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn pump(d: Duration) {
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

fn mouse(flags: MOUSE_EVENT_FLAGS) {
    let inp = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

fn monitors() -> Vec<(HMONITOR, RECT)> {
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

fn show_pattern(x: i32, y: i32) -> windows::core::Result<HWND> {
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

enum Step {
    Move(i32, i32),
    Down,
    Up,
    Esc,
    /// 画面（重ね合わせを含む）を撮り、各点が枠の色か（true）、そうでないか（false）を見る
    Frame(Vec<(i32, i32, bool)>),
}

const FRAME_BGR: [u8; 3] = [0xff, 0xcc, 0x00]; // 水色（メモリーの中は B, G, R の順）

/// 枠の太さ（overlay と同じ計算）
fn frame_thickness(dpi: u32) -> i32 {
    (3 * dpi as i32 / 96).max(1)
}

fn dpi_at(x: i32, y: i32) -> u32 {
    crate::windows_list::monitors()
        .into_iter()
        .find(|m| x >= m.rect.left && x < m.rect.right && y >= m.rect.top && y < m.rect.bottom)
        .map(|m| m.dpi)
        .unwrap_or(96)
}

fn key(vk: VIRTUAL_KEY, up: bool) {
    let flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    let inp = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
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
                                    let got = sh.px[i..i + 3] == FRAME_BGR;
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

pub fn run() -> bool {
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
        let t = frame_thickness(dpi_at(wr.left, mid_y));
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
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        pump(Duration::from_millis(100));
    }
    unsafe {
        let _ = SetCursorPos(orig_cursor.x, orig_cursor.y);
    }
    println!("{}", if ok { "結果: OK" } else { "結果: NG" });
    ok
}
