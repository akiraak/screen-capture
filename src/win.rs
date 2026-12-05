//! Win32 の小さな手伝い。

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn register_class(name: PCWSTR, proc_: WNDPROC) {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

/// Windows 11 の角の丸めをやめる（四角のまま、1 ピクセルも欠けないように）
pub fn no_round(hwnd: HWND) {
    unsafe {
        let pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, std::mem::size_of_val(&pref) as u32);
    }
}

/// 文字列を、固定長の UTF-16 の配列に入れる（入りきらない分は切る）
pub fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let mut i = 0;
    for c in s.encode_utf16() {
        if i + 1 >= N {
            break;
        }
        dst[i] = c;
        i += 1;
    }
    dst[i] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_wide_truncates_and_terminates() {
        let mut a = [1u16; 4];
        copy_wide(&mut a, "abcdef");
        assert_eq!(a, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);
        let mut b = [1u16; 4];
        copy_wide(&mut b, "あ");
        assert_eq!(b[..2], [0x3042, 0]);
    }
}
