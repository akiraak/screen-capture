//! 試験用の画面。決まった絵を、決まった場所に出す。フォーカスは取らない。

use std::sync::{mpsc, Arc, Mutex};

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

struct State {
    w: i32,
    h: i32,
    px: Mutex<Vec<u8>>,
}

pub struct TestWin {
    hwnd: isize,
    state: Arc<State>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub rect: RECT,
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let st = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if !st.is_null() {
                let st = &*st;
                let px = st.px.lock().unwrap();
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: st.w,
                        biHeight: -st.h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                StretchDIBits(dc, 0, 0, st.w, st.h, 0, 0, st.w, st.h, Some(px.as_ptr() as *const _), &info, DIB_RGB_COLORS, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl TestWin {
    /// r（物理ピクセル）に出す。px は BGRA、上の行から
    pub fn show(r: RECT, px: Vec<u8>) -> TestWin {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        assert_eq!(px.len(), (w * h * 4) as usize);
        let state = Arc::new(State { w, h, px: Mutex::new(px) });
        let (tx, rx) = mpsc::channel();
        let st = state.clone();
        let thread = std::thread::spawn(move || unsafe {
            let class = w!("video-proto-test");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, r.left, r.top, w, h, None, None, None, None).unwrap();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::as_ptr(&st) as isize);
            // 角を丸めない（1 ピクセルも欠けないように）
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4);
            // 作ったモニターと拡大率が違うと大きさが変わることがあるので、もう一度合わせる
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = UpdateWindow(hwnd);
            let _ = tx.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        });
        let hwnd = rx.recv().unwrap();
        TestWin { hwnd, state, thread: Some(thread), rect: r }
    }

    /// 絵を変えて、すぐ描き直す
    pub fn update(&self, f: impl FnOnce(&mut [u8])) {
        f(&mut self.state.px.lock().unwrap());
        unsafe {
            let _ = RedrawWindow(Some(HWND(self.hwnd as _)), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
        }
    }

    pub fn fill(&self, b: u8, g: u8, r: u8) {
        self.update(|px| {
            for p in px.chunks_exact_mut(4) {
                p.copy_from_slice(&[b, g, r, 255]);
            }
        });
    }

    /// いまの場所（実際に置かれた所）
    pub fn actual_rect(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(HWND(self.hwnd as _), &mut r);
        }
        r
    }
}

impl Drop for TestWin {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// となりのピクセルと必ず色が違う絵（1 ピクセルのずれがわかる）
pub fn pattern(w: i32, h: i32, seed: u32) -> Vec<u8> {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as u32 {
        for x in 0..w as u32 {
            px.extend_from_slice(&[(x + seed) as u8, y as u8, ((x * 31) ^ (y * 17) ^ seed) as u8, 255]);
        }
    }
    px
}

/// 動画にしても形が残る絵（大きな色の四角の並び。圧縮で細かい模様はつぶれるため）
pub fn blocks(w: i32, h: i32, cell: i32) -> Vec<u8> {
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = (x / cell, y / cell);
            let k = (cx * 7 + cy * 13) as u32;
            px.extend_from_slice(&[(k * 53 % 256) as u8, (k * 97 % 256) as u8, (k * 151 % 256) as u8, 255]);
        }
    }
    px
}
