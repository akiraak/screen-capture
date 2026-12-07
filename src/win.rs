//! Win32 の小さな手伝い。

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// exe に入れたアイコンの番号（build.rs と同じ）
const ICON_ID: PCWSTR = PCWSTR(1 as *const u16);

/// アプリのアイコンを、size ピクセルで読む。使い終わったら DestroyIcon
pub fn load_icon(size: i32) -> windows::core::Result<HICON> {
    unsafe {
        let h = LoadImageW(Some(GetModuleHandleW(None)?.into()), ICON_ID, IMAGE_ICON, size, size, LR_DEFAULTCOLOR)?;
        Ok(HICON(h.0))
    }
}

pub fn register_class(name: PCWSTR, proc_: WNDPROC) {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(GetModuleHandleW(None).ok().map(|m| m.into()), ICON_ID).unwrap_or_default(),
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

/// 窓の枠をダーク モードにする（縁や、Alt+Space のメニューが暗くなる）
pub fn dark_frame(hwnd: HWND) {
    unsafe {
        let on: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4);
    }
}

/// 小さい浮かぶ窓（色の見本など）: ダーク モード、角を小さく丸め、縁の色を付ける
pub fn dark_popup(hwnd: HWND, border: windows::Win32::Foundation::COLORREF) {
    dark_frame(hwnd);
    unsafe {
        let pref = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, std::mem::size_of_val(&pref) as u32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
    }
}

/// 窓を前に出す。Windows は、ほかのアプリが前にいると SetForegroundWindow を断ることがあるので、
/// いま前にいるスレッドの入力にいったんつないでから出す
pub fn bring_to_front(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    unsafe {
        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(me, fg_tid, false);
        }
    }
}

/// フォルダーをエクスプローラーで開く。無ければ作る。できなければ、理由を返す
pub fn open_folder(hwnd: HWND, dir: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::w;
    use windows::Win32::UI::Shell::ShellExecuteW;
    std::fs::create_dir_all(dir).map_err(|e| format!("保存先を作れない: {}", e))?;
    let p: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    // 32 以下はエラー
    let r = unsafe { ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(p.as_ptr()), None, None, SW_SHOWNORMAL) };
    if r.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!("保存先を開けない（エラー {}）", r.0 as usize))
    }
}

/// 文字列を UTF-16（終わりに 0）にする
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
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
