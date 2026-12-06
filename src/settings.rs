//! 設定ファイル（`%APPDATA%\screen-capture\settings.ini`）。1 行に `名前 = 値`。
//! `#` か `;` で始まる行はコメント。設定画面ができるまでは、手で書く。

use std::path::{Path, PathBuf};

use crate::hotkey::{self, HotKey};

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub hotkey: HotKey,
    pub save_dir: PathBuf,
}

/// 読んだ結果と、読めなかった行の説明
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub warnings: Vec<String>,
}

pub fn parse(text: &str, default_save_dir: &Path) -> Loaded {
    let mut s = Settings { hotkey: hotkey::DEFAULT, save_dir: default_save_dir.to_path_buf() };
    let mut warnings = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            warnings.push(format!("{} 行目: `名前 = 値` の形でない", i + 1));
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        match name.to_ascii_lowercase().as_str() {
            "hotkey" => match value.parse() {
                Ok(k) => s.hotkey = k,
                Err(e) => warnings.push(format!("{} 行目: hotkey を読めない（{}）。{} を使う", i + 1, e, hotkey::DEFAULT)),
            },
            "save_dir" => {
                if value.is_empty() {
                    warnings.push(format!("{} 行目: save_dir が空。既定の保存先を使う", i + 1));
                } else {
                    s.save_dir = PathBuf::from(value);
                }
            }
            _ => warnings.push(format!("{} 行目: 知らない名前 `{}`", i + 1, name)),
        }
    }
    Loaded { settings: s, warnings }
}

/// 設定ファイルの中身を作る
pub fn render(s: &Settings) -> String {
    format!(
        "# screen-capture の設定（設定画面で保存すると書き直す）\r\nhotkey = {}\r\nsave_dir = {}\r\n",
        s.hotkey,
        s.save_dir.display()
    )
}

/// 設定ファイルに書く（フォルダーが無ければ作る）
#[cfg(windows)]
pub fn save(s: &Settings) -> std::io::Result<()> {
    let p = file_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(p, render(s))
}

#[cfg(windows)]
pub fn file_path() -> PathBuf {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    appdata.join("screen-capture").join("settings.ini")
}

/// 既定の保存先: 「ピクチャ」（OneDrive に移っていればそこ）の下の screen-capture
#[cfg(windows)]
pub fn default_save_dir() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let pictures = unsafe {
        match SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s.map(PathBuf::from)
            }
            Err(_) => None,
        }
    };
    let pictures = pictures.unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Pictures")
    });
    pictures.join("screen-capture")
}

#[cfg(windows)]
pub fn load() -> Loaded {
    let default_dir = default_save_dir();
    match std::fs::read_to_string(file_path()) {
        Ok(text) => parse(&text, &default_dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => parse("", &default_dir),
        Err(e) => {
            let mut l = parse("", &default_dir);
            l.warnings.push(format!("設定ファイルを読めない（{}）。既定の値を使う", e));
            l
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::{MOD_CONTROL, MOD_SHIFT};

    fn dir() -> PathBuf {
        PathBuf::from(r"D:\default")
    }

    #[test]
    fn empty_file_gives_defaults() {
        let l = parse("", &dir());
        assert_eq!(l.settings, Settings { hotkey: hotkey::DEFAULT, save_dir: dir() });
        assert!(l.warnings.is_empty());
    }

    #[test]
    fn reads_values_and_skips_comments() {
        let text = "\u{feff}# コメント\r\n; これも\r\n\r\n  HotKey = Ctrl+Shift+F12 \r\nsave_dir= E:\\shots\\a b \r\n";
        let l = parse(text, &dir());
        assert_eq!(l.settings.hotkey, HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x7B });
        assert_eq!(l.settings.save_dir, PathBuf::from(r"E:\shots\a b"));
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn render_then_parse_gives_the_same() {
        let s = Settings { hotkey: HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x2C }, save_dir: PathBuf::from(r"D:\写真\スクリーン ショット") };
        let l = parse(&render(&s), &dir());
        assert_eq!(l.settings, s);
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn bad_lines_warn_and_keep_defaults() {
        let l = parse("hotkey = C\nsave_dir =\ncolor = red\njust text\n", &dir());
        assert_eq!(l.settings, Settings { hotkey: hotkey::DEFAULT, save_dir: dir() });
        assert_eq!(l.warnings.len(), 4, "{:?}", l.warnings);
        assert!(l.warnings[0].starts_with("1 行目: hotkey"));
        assert!(l.warnings[2].contains("`color`"));
    }
}
