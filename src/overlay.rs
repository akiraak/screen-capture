//! 範囲選択の重ね合わせ。画面を止めて暗くし、選んだところを返す。
//! - ドラッグ: その範囲
//! - クリック: カーソルの位置で選ばれているもの（モニターの端ならモニター、ウィンドウの縁ならウィンドウ）
//! 窓は仮想スクリーン全体を覆い、クライアントの座標 = 仮想スクリーンの座標 − 左上。
//!
//! 動画を撮るとき（Mode::Video）も、同じ画面で選ぶ。違うのは、
//! - 枠が赤い
//! - 選べるのは、モニター 1 枚の中だけ（ドラッグは押した点のモニター、ウィンドウはカーソルのいるモニターの中に収める）
//! - 幅と高さを偶数にする。小さすぎる範囲は選べない（枠が灰色になる）

use std::cell::RefCell;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::{self, bitmap_info, Shot};
use crate::recorder;
use crate::theme;
use crate::win;
use crate::windows_list::{self, Monitor, Target};

const CLASS: windows::core::PCWSTR = w!("ScreenCaptureOverlay");
const ESC_HOTKEY_ID: i32 = 0x0E5C;

/// 何を撮るために選ぶか
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Image,
    Video,
}

/// 枠の色（COLORREF は 0x00BBGGRR）
const FRAME_IMAGE: COLORREF = COLORREF(0x00ffcc00); // 水色
pub const FRAME_VIDEO: COLORREF = COLORREF(0x003030ff); // 赤
const FRAME_TOO_SMALL: COLORREF = COLORREF(0x00909090); // 灰色: 小さすぎて録れない

struct State {
    mode: Mode,
    shot: Shot,
    dc_orig: HDC,
    dc_dim: HDC,
    /// 仮想スクリーンの左上（クライアントの座標に足すと、仮想スクリーンの座標）
    origin: (i32, i32),
    monitors: Vec<Monitor>,
    windows: Vec<RECT>,
    /// いまクリックしたら撮るもの（仮想スクリーンの座標）
    hover: Option<Target>,
    /// カーソルのいるモニター（クライアントの座標）
    hover_mon: Option<RECT>,
    /// ボタンを押した点（クライアントの座標）
    press: Option<(i32, i32)>,
    dragging: bool,
    drag_to: (i32, i32),
    /// 選んだ範囲（クライアントの座標）
    result: Option<RECT>,
    done: bool,
}

impl State {
    fn update_hover(&mut self, p: (i32, i32)) {
        let v = (p.0 + self.origin.0, p.1 + self.origin.1);
        self.hover = windows_list::pick(v, &self.monitors, &self.windows);
        self.hover_mon = self.monitor_at(p);
    }
    /// p（クライアントの座標）のあるモニター（クライアントの座標）
    fn monitor_at(&self, p: (i32, i32)) -> Option<RECT> {
        let v = (p.0 + self.origin.0, p.1 + self.origin.1);
        self.monitors.iter().map(|m| m.rect).find(|r| v.0 >= r.left && v.0 < r.right && v.1 >= r.top && v.1 < r.bottom).map(|r| self.to_client(r))
    }

    fn to_client(&self, r: RECT) -> RECT {
        RECT { left: r.left - self.origin.0, top: r.top - self.origin.1, right: r.right - self.origin.0, bottom: r.bottom - self.origin.1 }
    }

    /// いま明るくして枠を描くところ（クライアントの座標）。ボタンを離すと、ここが選ばれる
    fn highlight(&self) -> Option<RECT> {
        let (r, mon) = match self.press {
            Some(a) if self.dragging => (sel_rect(a, self.drag_to), self.monitor_at(a)),
            _ => (self.to_client(self.hover?.rect()), self.hover_mon),
        };
        match self.mode {
            Mode::Image => Some(r),
            // 動画は、モニター 1 枚の中だけ
            Mode::Video => Some(recorder::fit(r, mon?)).filter(|r| r.left < r.right && r.top < r.bottom),
        }
    }
    /// 選んでも撮れない範囲か（動画で、小さすぎる）
    fn refused(&self, r: &RECT) -> bool {
        self.mode == Mode::Video && !recorder::big_enough(r)
    }

    /// 枠を描いてよい範囲と、枠の太さ（クライアントの座標）。
    /// 範囲がすっぽり 1 枚のモニターに入るなら、そのモニターの中だけに描く（画面の外や、モニターの無い所に描かない）
    fn frame_clip(&self, r: RECT) -> (RECT, i32) {
        let full = RECT { left: 0, top: 0, right: self.shot.w, bottom: self.shot.h };
        let cx = (r.left + r.right) / 2 + self.origin.0;
        let cy = (r.top + r.bottom) / 2 + self.origin.1;
        let mon = self.monitors.iter().find(|m| {
            let mr = &m.rect;
            cx >= mr.left && cx < mr.right && cy >= mr.top && cy < mr.bottom
        });
        let dpi = mon.map(|m| m.dpi).unwrap_or(96) as i32;
        let thick = (FRAME_96DPI * dpi / 96).max(1);
        let clip = match mon {
            Some(m) => {
                let mc = self.to_client(m.rect);
                if r.left >= mc.left && r.top >= mc.top && r.right <= mc.right && r.bottom <= mc.bottom {
                    mc
                } else {
                    full
                }
            }
            None => full,
        };
        (clip, thick)
    }
}

/// 枠の太さ（96 dpi のとき）。モニターの拡大率に合わせて太くする
pub const FRAME_96DPI: i32 = 3;

/// 撮る範囲 r のまわりに描く枠の、外側と内側の四角。
/// 枠はふつう r の外側に描く（撮れる画像に枠がかからないことが見てわかるように）。
/// clip の外にはみ出す辺だけ、r の内側に描く（モニター全体を選んだときなど）
pub fn frame_rects(r: RECT, clip: RECT, t: i32) -> (RECT, RECT) {
    let outer = RECT {
        left: (r.left - t).max(clip.left),
        top: (r.top - t).max(clip.top),
        right: (r.right + t).min(clip.right),
        bottom: (r.bottom + t).min(clip.bottom),
    };
    let inner = RECT {
        left: r.left.max(outer.left + t),
        top: r.top.max(outer.top + t),
        right: r.right.min(outer.right - t),
        bottom: r.bottom.min(outer.bottom - t),
    };
    (outer, inner)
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
                s.press = Some(p);
                s.dragging = false;
                s.drag_to = p;
                s.update_hover(p);
            });
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_xy(lp);
            let changed = with_state(|s| {
                let before = s.highlight();
                match s.press {
                    Some(a) => {
                        if !s.dragging && !windows_list::is_click(a, p) {
                            s.dragging = true;
                        }
                        s.drag_to = p;
                    }
                    None => s.update_hover(p),
                }
                s.highlight() != before
            });
            if changed == Some(true) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = lparam_xy(lp);
            let _ = ReleaseCapture();
            let finished = with_state(|s| {
                let Some(a) = s.press else { return false };
                s.dragging |= !windows_list::is_click(a, p);
                s.drag_to = p;
                // 何も選ばれていないところのクリックと、撮れない範囲は、何もしない
                s.result = s.highlight().filter(|r| !s.refused(r));
                s.press = None;
                s.dragging = false;
                s.update_hover(p);
                s.result.is_some()
            });
            if finished == Some(true) {
                let _ = DestroyWindow(hwnd);
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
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
        // 前に来られなかったときのための Esc（出ている間だけ登録する）
        WM_HOTKEY if wp.0 as i32 == ESC_HOTKEY_ID => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = UnregisterHotKey(Some(hwnd), ESC_HOTKEY_ID);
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
    if let Some(r) = s.highlight() {
        let _ = BitBlt(back, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(s.dc_orig), r.left, r.top, SRCCOPY);
        let (clip, t) = s.frame_clip(r);
        let (o, i) = frame_rects(r, clip, t);
        let color = match s.mode {
            _ if s.refused(&r) => FRAME_TOO_SMALL,
            Mode::Image => FRAME_IMAGE,
            Mode::Video => FRAME_VIDEO,
        };
        let br = CreateSolidBrush(color);
        for bar in [
            RECT { left: o.left, top: o.top, right: o.right, bottom: i.top },
            RECT { left: o.left, top: i.bottom, right: o.right, bottom: o.bottom },
            RECT { left: o.left, top: i.top, right: i.left, bottom: i.bottom },
            RECT { left: i.right, top: i.top, right: o.right, bottom: i.bottom },
        ] {
            if bar.left < bar.right && bar.top < bar.bottom {
                FillRect(back, &bar, br);
            }
        }
        let _ = DeleteObject(br.into());
        if s.refused(&r) {
            // 小さすぎることを、枠の下に書く
            let font = theme::make_font(14 * t / FRAME_96DPI.max(1), 600);
            let label = format!("{0}×{0} 以上にしてください", recorder::MIN_SIZE);
            let tw = theme::text_w(back, font, &label);
            let at = RECT { left: o.left, top: o.bottom + t, right: o.left + tw + 12 * t, bottom: o.bottom + t + 10 * t };
            theme::fill(back, at, COLORREF(0x00202020));
            SetBkMode(back, TRANSPARENT);
            theme::text(back, font, 0xffffff, &label, at, DT_CENTER);
            let _ = DeleteObject(font.into());
        }
    }
    let _ = BitBlt(hdc, 0, 0, w, h, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

/// 画面を止めて重ね合わせを出し、選んだ範囲の画像を返す（やめたら None）。
/// on_shown は表示した直後に、重ね合わせの窓を渡して呼ぶ（試験で使う）。
pub fn select_region(on_shown: impl FnOnce(HWND)) -> windows::core::Result<Option<Shot>> {
    Ok(select(Mode::Image, on_shown)?.map(|(shot, r)| shot.crop(r)))
}

/// 動画に録る範囲を選ぶ。返すのは、仮想スクリーンの座標の四角（モニター 1 枚の中にあり、幅と高さが偶数）
pub fn select_video(on_shown: impl FnOnce(HWND)) -> windows::core::Result<Option<RECT>> {
    Ok(select(Mode::Video, on_shown)?.map(|(_, r)| r))
}

/// 返すのは、止めた画面の全体と、選んだ四角（仮想スクリーンの座標）
fn select(mode: Mode, on_shown: impl FnOnce(HWND)) -> windows::core::Result<Option<(Shot, RECT)>> {
    let vr = capture::virtual_rect();
    let shot = capture::capture(vr)?;
    // 画面を止めたときのウィンドウの並び
    let windows = windows_list::windows(vr);
    let monitors = windows_list::monitors();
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
    let mut state = State {
        mode,
        shot,
        dc_orig,
        dc_dim,
        origin: (vr.left, vr.top),
        monitors,
        windows,
        hover: None,
        hover_mon: None,
        press: None,
        dragging: false,
        drag_to: (0, 0),
        result: None,
        done: false,
    };
    let mut cur = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cur);
    }
    state.update_hover((cur.x - vr.left, cur.y - vr.top));
    STATE.with(|s| *s.borrow_mut() = Some(state));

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
            win::bring_to_front(hwnd);
            let _ = RegisterHotKey(Some(hwnd), ESC_HOTKEY_ID, HOT_KEY_MODIFIERS(0), VK_ESCAPE.0 as u32);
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
    // クライアントの座標 → 仮想スクリーンの座標
    let result = s.result.map(|r| RECT { left: r.left + vr.left, top: r.top + vr.top, right: r.right + vr.left, bottom: r.bottom + vr.top });
    Ok(result.map(|r| (s.shot, r)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn frame_goes_outside_when_there_is_room() {
        let (o, i) = frame_rects(rc(100, 100, 200, 150), rc(0, 0, 1000, 1000), 6);
        assert_eq!(o, rc(94, 94, 206, 156));
        assert_eq!(i, rc(100, 100, 200, 150));
    }

    #[test]
    fn frame_goes_inside_on_sides_that_would_leave_the_clip() {
        // モニター全体: すべての辺で内側
        let m = rc(0, 0, 1920, 1080);
        assert_eq!(frame_rects(m, m, 4), (m, rc(4, 4, 1916, 1076)));
        // 左上の角に寄せた範囲: 左と上だけ内側
        let (o, i) = frame_rects(rc(0, 0, 300, 200), m, 4);
        assert_eq!(o, rc(0, 0, 304, 204));
        assert_eq!(i, rc(4, 4, 300, 200));
    }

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
