//! 設定ファイル（`%APPDATA%\screen-capture\settings.ini`）。1 行に `名前 = 値`。
//! `#` か `;` で始まる行はコメント。設定画面ができるまでは、手で書く。

use std::path::{Path, PathBuf};

use crate::hotkey::{self, HotKey};

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// 画像を撮るキー
    pub hotkey: HotKey,
    /// 動画を撮るキー（範囲を選ぶ）。録画中は、止めるキー
    pub video_hotkey: HotKey,
    /// 画面全体を録画するキー。録画中は、止めるキー
    pub video_full_hotkey: HotKey,
    pub save_dir: PathBuf,
}

/// キーの数と、その呼び名（keys() の順）
pub const KEYS: usize = 3;
pub const KEY_LABELS: [&str; KEYS] = ["撮るときのキー", "動画を撮るキー", "画面全体を録画するキー"];
/// 設定ファイルでの名前（keys() の順）
const KEY_NAMES: [&str; KEYS] = ["hotkey", "video_hotkey", "video_full_hotkey"];

impl Settings {
    pub fn with_defaults(save_dir: &Path) -> Settings {
        Settings { hotkey: hotkey::DEFAULT, video_hotkey: hotkey::DEFAULT_VIDEO, video_full_hotkey: hotkey::DEFAULT_VIDEO_FULL, save_dir: save_dir.to_path_buf() }
    }

    pub fn keys(&self) -> [HotKey; KEYS] {
        [self.hotkey, self.video_hotkey, self.video_full_hotkey]
    }

    pub fn set_key(&mut self, i: usize, k: HotKey) {
        *[&mut self.hotkey, &mut self.video_hotkey, &mut self.video_full_hotkey][i] = k;
    }

    /// 同じキーが 2 つに入っていれば、その 2 つの番号（keys() の順。小さいほうが先）
    pub fn duplicate(&self) -> Option<(usize, usize)> {
        let k = self.keys();
        (0..KEYS).flat_map(|a| (a + 1..KEYS).map(move |b| (a, b))).find(|&(a, b)| k[a] == k[b])
    }
}

/// 読んだ結果と、読めなかった行の説明
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub warnings: Vec<String>,
}

pub fn parse(text: &str, default_save_dir: &Path) -> Loaded {
    let mut s = Settings::with_defaults(default_save_dir);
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
            key if KEY_NAMES.contains(&key) => {
                let n = KEY_NAMES.iter().position(|k| *k == key).unwrap();
                match value.parse() {
                    Ok(k) => s.set_key(n, k),
                    Err(e) => warnings.push(format!("{} 行目: {} を読めない（{}）。{} を使う", i + 1, key, e, s.keys()[n])),
                }
            }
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
    if let Some((a, b)) = s.duplicate() {
        // 後のほうは登録できない（常駐が通知を出す）。設定画面で直す
        warnings.push(format!("{} と {} が同じキー（{}）", KEY_NAMES[a], KEY_NAMES[b], s.keys()[a]));
    }
    Loaded { settings: s, warnings }
}

/// 設定ファイルの中身を作る
pub fn render(s: &Settings) -> String {
    format!(
        "# screen-capture の設定（設定画面で保存すると書き直す）\r\nhotkey = {}\r\nvideo_hotkey = {}\r\nvideo_full_hotkey = {}\r\nsave_dir = {}\r\n",
        s.hotkey,
        s.video_hotkey,
        s.video_full_hotkey,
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
        assert_eq!(l.settings, Settings::with_defaults(&dir()));
        assert_eq!(l.settings.keys().map(|k| k.to_string()), ["Alt+C", "Alt+V", "Alt+Shift+V"]);
        assert!(l.warnings.is_empty());
    }

    /// 動画のキーの行が無い、前の版の設定ファイル
    #[test]
    fn old_file_without_video_keys_gets_their_defaults() {
        let l = parse("hotkey = Ctrl+Shift+F12\r\nsave_dir = E:\\shots\r\n", &dir());
        assert_eq!(l.settings.hotkey, HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x7B });
        assert_eq!(l.settings.video_hotkey, hotkey::DEFAULT_VIDEO);
        assert_eq!(l.settings.video_full_hotkey, hotkey::DEFAULT_VIDEO_FULL);
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn reads_video_keys() {
        let l = parse("video_hotkey = Ctrl+F9\nVideo_Full_Hotkey = Ctrl+Shift+F9\n", &dir());
        assert_eq!(l.settings.hotkey, hotkey::DEFAULT);
        assert_eq!(l.settings.video_hotkey, HotKey { mods: MOD_CONTROL, vk: 0x78 });
        assert_eq!(l.settings.video_full_hotkey, HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x78 });
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn same_key_twice_is_found() {
        let mut s = Settings::with_defaults(&dir());
        assert_eq!(s.duplicate(), None);
        s.video_full_hotkey = s.hotkey;
        assert_eq!(s.duplicate(), Some((0, 2)));
        s.set_key(2, hotkey::DEFAULT_VIDEO);
        assert_eq!(s.duplicate(), Some((1, 2)));
        // 設定ファイルに書いてあったら、知らせる（前の版で Alt+V を画像に使っていた、など）
        let l = parse("hotkey = Alt+V\n", &dir());
        assert_eq!(l.warnings.len(), 1, "{:?}", l.warnings);
        assert!(l.warnings[0].contains("hotkey と video_hotkey が同じキー（Alt+V）"), "{:?}", l.warnings);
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
        let s = Settings {
            hotkey: HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x2C },
            video_hotkey: HotKey { mods: MOD_CONTROL, vk: 0x78 },
            video_full_hotkey: HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x78 },
            save_dir: PathBuf::from(r"D:\写真\スクリーン ショット"),
        };
        let l = parse(&render(&s), &dir());
        assert_eq!(l.settings, s);
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn bad_lines_warn_and_keep_defaults() {
        let l = parse("hotkey = C\nsave_dir =\ncolor = red\njust text\nvideo_hotkey = V\n", &dir());
        assert_eq!(l.settings, Settings::with_defaults(&dir()));
        assert_eq!(l.warnings.len(), 5, "{:?}", l.warnings);
        assert!(l.warnings[4].starts_with("5 行目: video_hotkey を読めない") && l.warnings[4].ends_with("Alt+V を使う"), "{:?}", l.warnings);
        assert!(l.warnings[0].starts_with("1 行目: hotkey"));
        assert!(l.warnings[2].contains("`color`"));
    }
}
