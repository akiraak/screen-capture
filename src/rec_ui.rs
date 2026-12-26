//! 録画中の見せ方: 録っている範囲を囲む赤い枠と、通知領域の録画中のアイコン。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::bitmap_info;
use crate::overlay::{self, FRAME_VIDEO};
use crate::{theme, win, windows_list};

const CLASS: PCWSTR = w!("ScreenCaptureRecFrame");

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => LRESULT(0), // 大きさを変えさせない（物理ピクセルのまま）
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            theme::fill(hdc, r, FRAME_VIDEO);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn register_class() {
    win::register_class(CLASS, Some(proc_));
}

/// 録っている範囲 rect（モニター mon の中）のまわりに、赤い枠を出す。
/// 枠は rect の外側に出す。外側がモニターの外になる辺だけ、内側に出す（範囲選択の枠と同じ決め方）。
/// クリックは通り抜け、動画には写らない
pub fn show_frame(rect: RECT, mon: RECT) -> Option<HWND> {
    let c = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
    let dpi = windows_list::monitors().into_iter().find(|m| theme::contains(&m.rect, c)).map(|m| m.dpi).unwrap_or(96) as i32;
    let t = (overlay::FRAME_96DPI * dpi / 96).max(1);
    let (outer, inner) = overlay::frame_rects(rect, mon, t);
    unsafe {
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        let (w, h) = (outer.right - outer.left, outer.bottom - outer.top);
        let hwnd = CreateWindowExW(ex, CLASS, w!("screen-capture の録画中の枠"), WS_POPUP, outer.left, outer.top, w, h, None, None, GetModuleHandleW(None).ok().map(|m| m.into()), None).ok()?;
        win::no_round(hwnd);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        // 動画に写さない。できない Windows では、録る範囲の中には枠を出さない
        let hidden = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
        let hole = if hidden { inner } else { rect };
        let region = CreateRectRgn(0, 0, w, h);
        let cut = CreateRectRgn(hole.left - outer.left, hole.top - outer.top, hole.right - outer.left, hole.bottom - outer.top);
        let kind = CombineRgn(Some(region), Some(region), Some(cut), RGN_DIFF);
        let _ = DeleteObject(cut.into());
        if kind == NULLREGION || kind == RGN_ERROR {
            let _ = DeleteObject(region.into());
            let _ = DestroyWindow(hwnd);
            return None;
        }
        // 窓が region を持つ（消さない）
        SetWindowRgn(hwnd, Some(region), false);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        Some(hwnd)
    }
}

pub fn close_frame(hwnd: Option<HWND>) {
    if let Some(h) = hwnd {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// 録画中のアイコン（赤い丸）の点が、どれだけ塗られるか（0〜255）。丸の縁をなめらかにする
fn dot_alpha(size: i32, x: i32, y: i32) -> u8 {
    const SUB: i32 = 4;
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.42;
    let mut hit = 0;
    for sy in 0..SUB {
        for sx in 0..SUB {
            let (px, py) = (x as f32 + (sx as f32 + 0.5) / SUB as f32, y as f32 + (sy as f32 + 0.5) / SUB as f32);
            if (px - c) * (px - c) + (py - c) * (py - c) <= r * r {
                hit += 1;
            }
        }
    }
    (hit * 255 / (SUB * SUB)) as u8
}

/// 録画中のアイコン（赤い丸）を、size ピクセルで作る。使い終わったら DestroyIcon
pub fn icon(size: i32) -> HICON {
    let size = size.clamp(8, 256);
    let mut px = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            // B, G, R, A（枠と同じ赤）
            px.extend_from_slice(&[0x30, 0x30, 0xff, dot_alpha(size, x, y)]);
        }
    }
    unsafe {
        let screen = GetDC(None);
        let info = bitmap_info(size, size);
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        ReleaseDC(None, screen);
        let Ok(color) = color else { return HICON::default() };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
        // 透けぐあいは色のほうに入っているので、マスクは使わない（中身は何でもよい）
        let mask = CreateBitmap(size, size, 1, 1, None);
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_is_round_and_centered() {
        for size in [16, 20, 24, 32] {
            let m = size / 2;
            assert_eq!(dot_alpha(size, m, m), 255, "{}", size);
            assert_eq!(dot_alpha(size, m - 1, m - 1), 255, "{}", size);
            // 四隅は透ける
            for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                assert_eq!(dot_alpha(size, x, y), 0, "{} ({}, {})", size, x, y);
            }
            // 左右と上下で同じ形
            for y in 0..size {
                for x in 0..size {
                    assert_eq!(dot_alpha(size, x, y), dot_alpha(size, size - 1 - x, y));
                    assert_eq!(dot_alpha(size, x, y), dot_alpha(size, x, size - 1 - y));
                }
            }
        }
    }
}
