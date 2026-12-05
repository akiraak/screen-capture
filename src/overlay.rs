//! 範囲選択の重ね合わせ。画面を止めて暗くし、ドラッグした範囲を返す。
//! 窓は仮想スクリーン全体を覆い、クライアントの座標 = 仮想スクリーンの座標 − 左上。

use std::cell::RefCell;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, bitmap_info, Shot};
use crate::win;

const CLASS: windows::core::PCWSTR = w!("ScreenCaptureOverlay");

struct State {
    shot: Shot,
    dc_orig: HDC,
    dc_dim: HDC,
    drag_from: Option<(i32, i32)>,
    drag_to: (i32, i32),
    result: Option<RECT>,
    done: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub fn register_class() {
    win::register_class(CLASS, Some(proc_));
}

fn mem_dc_from(px: &[u8], w: i32, h: i32) -> windows::core::Result<HDC> {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = bitmap_info(w, h);
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        ReleaseDC(None, screen);
        let dib = match dib {
            Ok(d) => d,
            Err(e) => {
                let _ = DeleteDC(dc);
                return Err(e);
            }
        };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        SelectObject(dc, dib.into());
        Ok(dc)
    }
}

fn free_mem_dc(dc: HDC) {
    unsafe {
        let bmp = GetCurrentObject(dc, OBJ_BITMAP);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp);
    }
}

/// 押した点と離した点を、どちらも含む四角
pub fn sel_rect(a: (i32, i32), b: (i32, i32)) -> RECT {
    RECT { left: a.0.min(b.0), top: a.1.min(b.1), right: a.0.max(b.0) + 1, bottom: a.1.max(b.1) + 1 }
}

fn lparam_xy(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xffff) as i16 as i32, ((l.0 >> 16) & 0xffff) as i16 as i32)
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => LRESULT(0), // 大きさを変えさせない（物理ピクセルのまま）
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(None, IDC_CROSS).ok());
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            STATE.with(|s| {
                if let Some(s) = s.borrow().as_ref() {
                    paint(hdc, s);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lparam_xy(lp);
            with_state(|s| {
                s.drag_from = Some(p);
                s.drag_to = p;
            });
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_xy(lp);
            let dragging = with_state(|s| {
                if s.drag_from.is_some() {
                    s.drag_to = p;
                    true
                } else {
                    false
                }
            });
            if dragging == Some(true) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = lparam_xy(lp);
            let _ = ReleaseCapture();
            with_state(|s| s.result = s.drag_from.map(|a| sel_rect(a, p)));
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            with_state(|s| s.done = true);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn paint(hdc: HDC, s: &State) {
    let (w, h) = (s.shot.w, s.shot.h);
    // ちらつかないよう、裏で描いてから写す
    let back = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old = SelectObject(back, bmp.into());
    let _ = BitBlt(back, 0, 0, w, h, Some(s.dc_dim), 0, 0, SRCCOPY);
    if let Some(a) = s.drag_from {
        let r = sel_rect(a, s.drag_to);
        let _ = BitBlt(back, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(s.dc_orig), r.left, r.top, SRCCOPY);
        let br = CreateSolidBrush(COLORREF(0x00ffcc00));
        let fr = RECT { left: r.left - 1, top: r.top - 1, right: r.right + 1, bottom: r.bottom + 1 };
        FrameRect(back, &fr, br);
        let _ = DeleteObject(br.into());
    }
    let _ = BitBlt(hdc, 0, 0, w, h, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

/// 画面を止めて重ね合わせを出し、選んだ範囲を返す（やめたら None）。
/// on_shown は表示した直後に、重ね合わせの窓を渡して呼ぶ（試験で使う）。
pub fn select_region(on_shown: impl FnOnce(HWND)) -> windows::core::Result<Option<Shot>> {
    let vr = capture::virtual_rect();
    let shot = capture::capture(vr)?;
    let (w, h) = (shot.w, shot.h);
    let dim: Vec<u8> = shot.px.iter().enumerate().map(|(i, &v)| if i % 4 == 3 { v } else { v / 2 }).collect();
    let dc_orig = mem_dc_from(&shot.px, w, h)?;
    let dc_dim = match mem_dc_from(&dim, w, h) {
        Ok(d) => d,
        Err(e) => {
            free_mem_dc(dc_orig);
            return Err(e);
        }
    };
    drop(dim);
    STATE.with(|s| *s.borrow_mut() = Some(State { shot, dc_orig, dc_dim, drag_from: None, drag_to: (0, 0), result: None, done: false }));

    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("screen-capture"),
            WS_POPUP,
            vr.left,
            vr.top,
            w,
            h,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )
    };
    match created {
        Ok(hwnd) => unsafe {
            win::no_round(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = UpdateWindow(hwnd);
            on_shown(hwnd);
            let mut msg = MSG::default();
            while !with_state(|s| s.done).unwrap_or(true) {
                if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    // WM_QUIT は、外のループに渡し直す
                    PostQuitMessage(msg.wParam.0 as i32);
                    let _ = DestroyWindow(hwnd);
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        },
        Err(e) => {
            let s = STATE.with(|s| s.borrow_mut().take()).unwrap();
            free_mem_dc(s.dc_orig);
            free_mem_dc(s.dc_dim);
            return Err(e);
        }
    }

    let s = STATE.with(|s| s.borrow_mut().take()).unwrap();
    free_mem_dc(s.dc_orig);
    free_mem_dc(s.dc_dim);
    Ok(s.result.map(|r| {
        // クライアントの座標 → 仮想スクリーンの座標
        s.shot.crop(RECT { left: r.left + vr.left, top: r.top + vr.top, right: r.right + vr.left, bottom: r.bottom + vr.top })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_includes_both_points_in_any_direction() {
        let r = RECT { left: 3, top: 4, right: 11, bottom: 9 };
        assert_eq!(sel_rect((3, 4), (10, 8)), r);
        assert_eq!(sel_rect((10, 8), (3, 4)), r);
        assert_eq!(sel_rect((10, 4), (3, 8)), r);
        // クリックしただけなら 1 ピクセル
        assert_eq!(sel_rect((5, 5), (5, 5)), RECT { left: 5, top: 5, right: 6, bottom: 6 });
    }
}
