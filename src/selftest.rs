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
    let mut spots: Vec<(String, i32, i32)> = Vec::new();
    for (i, (_, mr)) in mons.iter().enumerate() {
        spots.push((format!("モニター {}", i), mr.left + (mr.right - mr.left) / 3 + 7, mr.top + (mr.bottom - mr.top) / 3 + 5));
    }
    for (i, (_, a)) in mons.iter().enumerate() {
        for (j, (_, b)) in mons.iter().enumerate() {
            let (top, bottom) = (a.top.max(b.top), a.bottom.min(b.bottom));
            if a.right == b.left && bottom - top > PAT_H + 20 {
                spots.push((format!("モニター {}→{} の境目", i, j), a.right - PAT_W / 2, top + (bottom - top) / 2 - PAT_H / 2));
            }
        }
    }

    let mut orig_cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut orig_cursor);
    }
    for (name, x, y) in spots {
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
        let t0 = Instant::now();
        let mut placed = true;
        let got = overlay::select_region(|ov| {
            println!("[{}] 重ね合わせが出るまで {} ms", name, t0.elapsed().as_millis());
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
                let _ = SetCursorPos(l, t);
                std::thread::sleep(Duration::from_millis(50));
                mouse(MOUSEEVENTF_LEFTDOWN);
                for k in 1..=10 {
                    std::thread::sleep(Duration::from_millis(20));
                    let _ = SetCursorPos(l + (r - l) * k / 10, t + (b - t) * k / 10);
                }
                std::thread::sleep(Duration::from_millis(50));
                mouse(MOUSEEVENTF_LEFTUP);
            });
        });
        ok &= placed;
        match got {
            Ok(Some(s)) => {
                let m2 = mismatches(&s);
                println!("[{}] ドラッグで選ぶ: {}x{}、{}", name, s.w, s.h, describe(m2));
                ok &= m2 == Some(0);
            }
            Ok(None) => {
                println!("[{}] ドラッグで選べなかった", name);
                ok = false;
            }
            Err(e) => {
                println!("[{}] 重ね合わせを出せない: {}", name, e);
                ok = false;
            }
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
