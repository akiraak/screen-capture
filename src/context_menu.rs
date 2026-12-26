//! エクスプローラーの右クリックのメニュー（PNG と MP4）。HKCU に登録する。
//! Windows 11 では「その他のオプションを確認」の中に出る。

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::autostart::{command as quoted_exe, get, set};

/// PNG と MP4 の、メニューの項目が並ぶキー。この下の VERB だけを使う
const SHELL_KEYS: [&str; 2] = [r"Software\Classes\SystemFileAssociations\.png\shell", r"Software\Classes\SystemFileAssociations\.mp4\shell"];
const VERB: &str = "screen-capture";
const LABEL: &str = "screen-capture で編集";

fn open_command() -> String {
    format!("{} \"%1\"", quoted_exe())
}

fn is_enabled_at(shell: &str) -> bool {
    matches!(get(&format!(r"{shell}\{VERB}\command"), ""), Ok(Some(v)) if v.eq_ignore_ascii_case(&open_command()))
}

fn enable_at(shell: &str) -> windows::core::Result<()> {
    let key = format!(r"{shell}\{VERB}");
    set(&key, "", LABEL)?;
    set(&key, "Icon", &quoted_exe())?;
    set(&format!(r"{key}\command"), "", &open_command())
}

fn disable_at(shell: &str) -> windows::core::Result<()> {
    let key = HSTRING::from(format!(r"{shell}\{VERB}"));
    let e = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
    if e == ERROR_SUCCESS || e == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(e.to_hresult().into())
    }
}

/// エクスプローラーに、メニューが変わったことを知らせる
fn notify_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) }
}

/// この exe が、PNG と MP4 の両方のメニューに登録されているか
pub fn is_enabled() -> bool {
    SHELL_KEYS.iter().all(|k| is_enabled_at(k))
}

pub fn enable() -> windows::core::Result<()> {
    let r = SHELL_KEYS.iter().try_for_each(|k| enable_at(k));
    notify_shell();
    r
}

pub fn disable() -> windows::core::Result<()> {
    let r = SHELL_KEYS.iter().try_for_each(|k| disable_at(k));
    notify_shell();
    r
}

/// 前の版（PNG だけ）で登録してあった PC では、MP4 にも登録する。起動したときに呼ぶ
pub fn upgrade() {
    if is_enabled_at(SHELL_KEYS[0]) && !is_enabled_at(SHELL_KEYS[1]) && enable_at(SHELL_KEYS[1]).is_ok() {
        notify_shell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_then_disable_keeps_other_verbs() {
        // 本物のキーは使わず、試験用のキーで確かめる
        let root = format!(r"Software\screen-capture-test-menu-{}", std::process::id());
        let other = format!(r"{root}\other-app");
        set(&other, "", "ほかのアプリ").unwrap();
        assert!(!is_enabled_at(&root));
        enable_at(&root).unwrap();
        assert!(is_enabled_at(&root));
        assert_eq!(get(&format!(r"{root}\{VERB}"), "").unwrap().as_deref(), Some(LABEL));
        assert!(get(&format!(r"{root}\{VERB}\command"), "").unwrap().unwrap().ends_with(".exe\" \"%1\""));
        disable_at(&root).unwrap();
        assert!(!is_enabled_at(&root));
        assert_eq!(get(&format!(r"{root}\{VERB}"), "").unwrap(), None);
        assert_eq!(get(&other, "").unwrap().as_deref(), Some("ほかのアプリ"));
        disable_at(&root).unwrap(); // 無くてもエラーにしない
        let k = HSTRING::from(root);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
        }
    }
}
