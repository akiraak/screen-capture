//! ウィンドウとモニターの一覧と、カーソルの位置で「クリックしたら撮るもの」を選ぶ処理。
//! 座標はすべて物理ピクセル（仮想スクリーンの座標）。

use windows::Win32::Foundation::*;

/// モニターの端から、この幅（ピクセル）以内ならモニターを選ぶ
pub const MONITOR_EDGE: i32 = 2;
/// ウィンドウの縁の幅（96 dpi のとき）。モニターの拡大率に合わせて広げる
pub const BORDER_96DPI: i32 = 16; // 8 では狭かった（2026-12-05、利用者）
/// 押して離すまでに、これより多く動いたらドラッグ
pub const CLICK_SLOP: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    pub rect: RECT,
    pub dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Monitor(RECT),
    Window(RECT),
}

impl Target {
    pub fn rect(&self) -> RECT {
        match *self {
            Target::Monitor(r) | Target::Window(r) => r,
        }
    }
}

fn contains(r: &RECT, (x, y): (i32, i32)) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn inflate(r: &RECT, d: i32) -> RECT {
    RECT { left: r.left - d, top: r.top - d, right: r.right + d, bottom: r.bottom + d }
}

pub fn intersect(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

/// カーソルが pt にあるとき、クリックしたら撮るもの。
/// windows は上から順（Z オーダー）のウィンドウの四角。
pub fn pick(pt: (i32, i32), monitors: &[Monitor], windows: &[RECT]) -> Option<Target> {
    let mon = monitors.iter().find(|m| contains(&m.rect, pt))?;
    let r = &mon.rect;
    let (x, y) = pt;
    let edge = x - r.left < MONITOR_EDGE || r.right - 1 - x < MONITOR_EDGE || y - r.top < MONITOR_EDGE || r.bottom - 1 - y < MONITOR_EDGE;
    if edge {
        return Some(Target::Monitor(*r));
    }
    let band = BORDER_96DPI * mon.dpi as i32 / 96;
    for w in windows {
        if !contains(&inflate(w, band), pt) {
            continue;
        }
        // 縁の帯より内側なら、このウィンドウが下を隠しているので、何も選ばない
        let inner = inflate(w, -band);
        if inner.left < inner.right && inner.top < inner.bottom && contains(&inner, pt) {
            return None;
        }
        return Some(Target::Window(*w));
    }
    None
}

pub fn is_click(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() <= CLICK_SLOP && (a.1 - b.1).abs() <= CLICK_SLOP
}

// ---------------- Win32 から一覧を取る ----------------

#[cfg(windows)]
pub fn monitors() -> Vec<Monitor> {
    use windows::core::BOOL;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::HiDpi::*;
    let mut v: Vec<(HMONITOR, RECT)> = Vec::new();
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *r));
        TRUE
    }
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.into_iter()
        .map(|(m, rect)| {
            let (mut dx, mut dy) = (96u32, 96u32);
            unsafe {
                let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            Monitor { rect, dpi: dx }
        })
        .collect()
}

/// 撮れるウィンドウの四角を、上から順に返す
#[cfg(windows)]
pub fn windows(virtual_rect: RECT) -> Vec<RECT> {
    use windows::core::BOOL;
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<HWND>)).push(h);
        TRUE
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hwnds as *mut _ as isize));
    }

    let mut out = Vec::new();
    for h in hwnds {
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if cloaked != 0 {
                continue;
            }
            let mut class = [0u16; 64];
            let n = GetClassNameW(h, &mut class) as usize;
            let class = String::from_utf16_lossy(&class[..n]);
            if class == "Progman" || class == "WorkerW" || class == "ScreenCaptureOverlay" {
                continue;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TRANSPARENT.0 != 0 {
                continue;
            }
            if ex & WS_EX_LAYERED.0 != 0 {
                let (mut key, mut alpha, mut flags) = (COLORREF(0), 0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
                if GetLayeredWindowAttributes(h, Some(&mut key), Some(&mut alpha), Some(&mut flags)).is_ok() && flags.0 & LWA_ALPHA.0 != 0 && alpha == 0 {
                    continue;
                }
            }
            let mut r = RECT::default();
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
                let _ = GetWindowRect(h, &mut r);
            }
            if IsZoomed(h).as_bool() {
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                    r = intersect(&r, &mi.rcMonitor).unwrap_or_default();
                }
            }
            if let Some(r) = intersect(&r, &virtual_rect) {
                out.push(r);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    // 左: 2000x1000（200%）、右: 1000x500（100%）。右は上をそろえて並ぶ
    fn mons() -> Vec<Monitor> {
        vec![Monitor { rect: rc(0, 0, 2000, 1000), dpi: 192 }, Monitor { rect: rc(2000, 0, 3000, 500), dpi: 96 }]
    }

    #[test]
    fn monitor_edges() {
        let m = mons();
        let left = Some(Target::Monitor(m[0].rect));
        let right = Some(Target::Monitor(m[1].rect));
        assert_eq!(pick((0, 500), &m, &[]), left);
        assert_eq!(pick((1, 500), &m, &[]), left);
        assert_eq!(pick((2, 500), &m, &[]), None);
        assert_eq!(pick((1000, 999), &m, &[]), left);
        // 接している辺: カーソルがいる側のモニター
        assert_eq!(pick((1999, 300), &m, &[]), left);
        assert_eq!(pick((2000, 300), &m, &[]), right);
        assert_eq!(pick((2500, 499), &m, &[]), right);
        // どのモニターにも入らない点（右のモニターの下の空き）
        assert_eq!(pick((2500, 700), &m, &[]), None);
    }

    #[test]
    fn monitor_edge_wins_over_window_border() {
        let m = mons();
        let maxed = rc(0, 0, 2000, 1000);
        assert_eq!(pick((0, 500), &m, &[maxed]), Some(Target::Monitor(m[0].rect)));
        assert_eq!(pick((5, 500), &m, &[maxed]), Some(Target::Window(maxed)));
    }

    #[test]
    fn window_border_band_scales_with_dpi() {
        let m = mons();
        // 左のモニター（200%）: 帯は 32 ピクセル
        let w = rc(500, 300, 900, 600);
        assert_eq!(pick((500, 400), &m, &[w]), Some(Target::Window(w))); // 縁の上
        assert_eq!(pick((531, 400), &m, &[w]), Some(Target::Window(w))); // 内側 31
        assert_eq!(pick((532, 400), &m, &[w]), None); // 内側 32 は中ほど
        assert_eq!(pick((468, 400), &m, &[w]), Some(Target::Window(w))); // 外側 32
        assert_eq!(pick((467, 400), &m, &[w]), None); // 外側 33
        // 右のモニター（100%）: 帯は 16 ピクセル
        let w2 = rc(2200, 100, 2600, 400);
        assert_eq!(pick((2215, 200), &m, &[w2]), Some(Target::Window(w2)));
        assert_eq!(pick((2216, 200), &m, &[w2]), None);
    }

    #[test]
    fn upper_window_hides_lower_one() {
        let m = mons();
        let top = rc(600, 300, 1000, 700);
        let below = rc(400, 200, 1200, 800);
        // 上のウィンドウの中ほど: 下のウィンドウの縁でも選ばない
        assert_eq!(pick((800, 500), &m, &[top, below]), None);
        // 上のウィンドウの縁
        assert_eq!(pick((600, 500), &m, &[top, below]), Some(Target::Window(top)));
        // 上のウィンドウから離れた、下のウィンドウの縁
        assert_eq!(pick((400, 250), &m, &[top, below]), Some(Target::Window(below)));
        // 下のウィンドウの中ほどで、上からも離れている
        assert_eq!(pick((450, 750), &m, &[top, below]), None);
    }

    #[test]
    fn small_window_is_all_border() {
        let m = mons();
        let tiny = rc(1000, 500, 1020, 510);
        assert_eq!(pick((1010, 505), &m, &[tiny]), Some(Target::Window(tiny)));
    }

    #[test]
    fn click_or_drag() {
        assert!(is_click((10, 10), (13, 7)));
        assert!(!is_click((10, 10), (14, 10)));
        assert!(!is_click((10, 10), (10, 6)));
    }

    #[test]
    fn intersection() {
        assert_eq!(intersect(&rc(0, 0, 10, 10), &rc(5, 5, 20, 20)), Some(rc(5, 5, 10, 10)));
        assert_eq!(intersect(&rc(0, 0, 10, 10), &rc(10, 0, 20, 10)), None);
    }
}
