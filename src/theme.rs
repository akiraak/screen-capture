//! 画面の見た目（色・文字・図形）。編集画面と設定画面で分け合う。
//! 色はデザインの案 4（黒・保存を目立たせない、2026-12-05 に利用者が選んだ）。

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;

use crate::image::Bgr;

// 色（0xRRGGBB）。デザインの案 4（黒・保存を目立たせない）
pub const C_BAR: u32 = 0x111111;
pub const C_FG: u32 = 0xe4e4e4;
pub const C_MUTED: u32 = 0x8e8e94;
pub const C_DISABLED: u32 = 0x4a4a4e;
pub const C_HOVER: u32 = 0x222222;
pub const C_ON: u32 = 0x2a2a2a;
pub const C_DIV: u32 = 0x292929;
pub const C_SAVE: u32 = 0x2e2e2e;
pub const C_SAVE_HOVER: u32 = 0x3a3a3a;
pub const C_STAGE: u32 = 0x080808;
pub const C_LINE: u32 = 0x1f1f1f;
pub const C_IMG_BORDER: u32 = 0x1c1c1c;
pub const C_CLOSE_HOVER: u32 = 0xc42b1c;
pub const C_POP: u32 = 0x1d1d1d;
pub const C_POP_LINE: u32 = 0x343434;

/// 0xRRGGBB → GDI の色
pub fn cr(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
}

/// 0xRRGGBB → GDI+ の色（不透明）
pub fn argb(rgb: u32) -> u32 {
    0xff00_0000 | rgb
}

pub fn bgr_rgb(c: Bgr) -> u32 {
    ((c[2] as u32) << 16) | ((c[1] as u32) << 8) | c[0] as u32
}

pub fn make_font(px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(-px, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32, w!("Yu Gothic UI"))
    }
}

pub fn text_w(hdc: HDC, font: HFONT, s: &str) -> i32 {
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    unsafe {
        let old = SelectObject(hdc, font.into());
        let _ = GetTextExtentPoint32W(hdc, &t, &mut sz);
        SelectObject(hdc, old);
    }
    sz.cx
}

pub unsafe fn frame(hdc: HDC, r: RECT, t: i32, c: COLORREF) {
    let br = CreateSolidBrush(c);
    for k in 0..t {
        let rr = RECT { left: r.left + k, top: r.top + k, right: r.right - k, bottom: r.bottom - k };
        if rr.left < rr.right && rr.top < rr.bottom {
            FrameRect(hdc, &rr, br);
        }
    }
    let _ = DeleteObject(br.into());
}

pub unsafe fn fill(hdc: HDC, r: RECT, c: COLORREF) {
    let br = CreateSolidBrush(c);
    FillRect(hdc, &r, br);
    let _ = DeleteObject(br.into());
}

pub fn inflate(r: RECT, d: i32) -> RECT {
    RECT { left: r.left - d, top: r.top - d, right: r.right + d, bottom: r.bottom + d }
}

pub unsafe fn text(hdc: HDC, font: HFONT, color: u32, s: &str, mut r: RECT, flags: DRAW_TEXT_FORMAT) {
    let old = SelectObject(hdc, font.into());
    SetTextColor(hdc, cr(color));
    let mut w: Vec<u16> = s.encode_utf16().collect();
    DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    SelectObject(hdc, old);
}

pub fn contains(r: &RECT, p: (i32, i32)) -> bool {
    p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

pub fn lparam_xy(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xffff) as i16 as i32, ((l.0 >> 16) & 0xffff) as i16 as i32)
}

