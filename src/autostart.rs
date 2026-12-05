//! ログオン時の自動起動。HKCU の Run キーに exe のパスを書く。

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "screen-capture";

fn check(e: WIN32_ERROR) -> windows::core::Result<()> {
    if e == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(e.to_hresult().into())
    }
}

pub fn get(subkey: &str, name: &str) -> windows::core::Result<Option<String>> {
    let (sk, nm) = (HSTRING::from(subkey), HSTRING::from(name));
    unsafe {
        let mut len = 0u32;
        let e = RegGetValueW(HKEY_CURRENT_USER, PCWSTR(sk.as_ptr()), PCWSTR(nm.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut len));
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(e)?;
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let e = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        );
        check(e)?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16_lossy(&buf[..end])))
    }
}

pub fn set(subkey: &str, name: &str, value: &str) -> windows::core::Result<()> {
    let (sk, nm) = (HSTRING::from(subkey), HSTRING::from(name));
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        check(RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sk.as_ptr()),
            PCWSTR(nm.as_ptr()),
            REG_SZ.0,
            Some(data.as_ptr() as *const _),
            (data.len() * 2) as u32,
        ))
    }
}

pub fn delete(subkey: &str, name: &str) -> windows::core::Result<()> {
    let (sk, nm) = (HSTRING::from(subkey), HSTRING::from(name));
    let e = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(sk.as_ptr()), PCWSTR(nm.as_ptr())) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(e)
}

/// Run キーに書く値（この exe のパスを引用符で囲む）
pub fn command() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    format!("\"{}\"", exe)
}

/// この exe が自動起動に登録されているか
pub fn is_enabled() -> bool {
    matches!(get(RUN_KEY, VALUE_NAME), Ok(Some(v)) if v.eq_ignore_ascii_case(&command()))
}

pub fn enable() -> windows::core::Result<()> {
    set(RUN_KEY, VALUE_NAME, &command())
}

pub fn disable() -> windows::core::Result<()> {
    delete(RUN_KEY, VALUE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Run キーは使わず、試験用のキーで読み書きを確かめる
    const TEST_KEY: &str = r"Software\screen-capture-test";

    #[test]
    fn set_get_delete() {
        let name = format!("v{}", std::process::id());
        assert_eq!(get(TEST_KEY, &name).unwrap(), None);
        set(TEST_KEY, &name, r#""C:\あ い\screen-capture.exe""#).unwrap();
        assert_eq!(get(TEST_KEY, &name).unwrap().as_deref(), Some(r#""C:\あ い\screen-capture.exe""#));
        delete(TEST_KEY, &name).unwrap();
        assert_eq!(get(TEST_KEY, &name).unwrap(), None);
        delete(TEST_KEY, &name).unwrap(); // 無くてもエラーにしない
        unsafe {
            let k = HSTRING::from(TEST_KEY);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
        }
    }
}
