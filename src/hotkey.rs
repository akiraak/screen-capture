//! 撮るときのキー。設定ファイルには `Alt+C` のような文字列で書く。

use std::fmt;

pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotKey {
    /// MOD_ALT などの組み合わせ（RegisterHotKey にそのまま渡す）
    pub mods: u32,
    /// 仮想キー コード
    pub vk: u32,
}

pub const DEFAULT: HotKey = HotKey { mods: MOD_ALT, vk: 0x43 }; // Alt+C
/// 動画を撮る（範囲を選ぶ）
pub const DEFAULT_VIDEO: HotKey = HotKey { mods: MOD_ALT, vk: 0x56 }; // Alt+V
/// 画面全体を録画する
pub const DEFAULT_VIDEO_FULL: HotKey = HotKey { mods: MOD_ALT | MOD_SHIFT, vk: 0x56 }; // Alt+Shift+V

/// 名前の付いたキー（英字・数字・F キーのほか）
const NAMED: &[(&str, u32)] = &[
    ("PrtSc", 0x2C),
    ("Space", 0x20),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("Pause", 0x13),
];

/// 別の書き方（読むときだけ使う）
const ALIASES: &[(&str, u32)] = &[
    ("PrintScreen", 0x2C),
    ("PrtScn", 0x2C),
    ("Ins", 0x2D),
    ("Del", 0x2E),
    ("PgUp", 0x21),
    ("PgDn", 0x22),
];

fn key_from_name(s: &str) -> Option<u32> {
    let up = s.to_ascii_uppercase();
    let b = up.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u32); // 'A'〜'Z' と '0'〜'9' は、仮想キー コードと同じ
    }
    if let Some(n) = up.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + n - 1);
        }
    }
    NAMED.iter().chain(ALIASES).find(|(name, _)| name.eq_ignore_ascii_case(s)).map(|&(_, vk)| vk)
}

fn key_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        _ => NAMED
            .iter()
            .find(|&&(_, v)| v == vk)
            .map(|&(name, _)| name.to_string())
            .unwrap_or_else(|| format!("0x{:02X}", vk)),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    UnknownKey(String),
    NoKey,
    TwoKeys,
    /// 英字・数字・Space を、Ctrl・Alt・Win なしで使おうとした（ふだんの入力が撮影になってしまう）
    NeedsModifier,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "キーが空"),
            ParseError::UnknownKey(k) => write!(f, "このキーは使えない: {}", k),
            ParseError::NoKey => write!(f, "修飾キーだけで、キーが無い"),
            ParseError::TwoKeys => write!(f, "修飾キーでないキーが 2 つある"),
            ParseError::NeedsModifier => write!(f, "英字・数字・Space には Ctrl・Alt・Win のどれかが要る"),
        }
    }
}

impl std::str::FromStr for HotKey {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<HotKey, ParseError> {
        if s.trim().is_empty() {
            return Err(ParseError::Empty);
        }
        let mut mods = 0;
        let mut vk = None;
        for part in s.split('+').map(str::trim) {
            let m = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => MOD_CONTROL,
                "alt" => MOD_ALT,
                "shift" => MOD_SHIFT,
                "win" | "windows" => MOD_WIN,
                _ => 0,
            };
            if m != 0 {
                mods |= m;
                continue;
            }
            let k = key_from_name(part).ok_or_else(|| ParseError::UnknownKey(part.to_string()))?;
            if vk.replace(k).is_some() {
                return Err(ParseError::TwoKeys);
            }
        }
        let vk = vk.ok_or(ParseError::NoKey)?;
        HotKey::new(mods, vk)
    }
}

impl HotKey {
    /// 修飾キーとキーから作る（設定画面でキーを押して決めるとき）。設定ファイルに書けないキーは断る
    pub fn new(mods: u32, vk: u32) -> Result<HotKey, ParseError> {
        if !is_named(vk) {
            return Err(ParseError::UnknownKey(format!("0x{:02X}", vk)));
        }
        let plain = matches!(vk, 0x20 | 0x30..=0x39 | 0x41..=0x5A);
        if plain && mods & (MOD_CONTROL | MOD_ALT | MOD_WIN) == 0 {
            return Err(ParseError::NeedsModifier);
        }
        Ok(HotKey { mods, vk })
    }

    /// 画面に出す形（`Ctrl + Shift + F12`）
    pub fn pretty(&self) -> String {
        self.to_string().replace('+', " + ")
    }
}

/// 名前で書けるキーか（修飾キーは含まない）
fn is_named(vk: u32) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x70..=0x87) || NAMED.iter().any(|&(_, v)| v == vk)
}

/// 修飾キーそのもの（Shift・Ctrl・Alt・Win）の仮想キー コードか
pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// 修飾キーだけを、押している途中の表示にする（`Ctrl + Shift + …`）
pub fn pretty_mods(mods: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for (m, name) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if mods & m != 0 {
            parts.push(name);
        }
    }
    parts.push("…");
    parts.join(" + ")
}

impl fmt::Display for HotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (m, name) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
            if self.mods & m != 0 {
                write!(f, "{}+", name)?;
            }
        }
        write!(f, "{}", key_name(self.vk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<HotKey, ParseError> {
        s.parse()
    }

    #[test]
    fn reads_common_keys() {
        assert_eq!(p("Alt+C"), Ok(DEFAULT));
        assert_eq!(p("ctrl+shift+f12"), Ok(HotKey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x7B }));
        assert_eq!(p(" Win + Ctrl + PrtSc "), Ok(HotKey { mods: MOD_WIN | MOD_CONTROL, vk: 0x2C }));
        assert_eq!(p("PrintScreen"), Ok(HotKey { mods: 0, vk: 0x2C }));
        assert_eq!(p("F1"), Ok(HotKey { mods: 0, vk: 0x70 }));
        assert_eq!(p("Alt+F24"), Ok(HotKey { mods: MOD_ALT, vk: 0x87 }));
        assert_eq!(p("Ctrl+Alt+5"), Ok(HotKey { mods: MOD_CONTROL | MOD_ALT, vk: 0x35 }));
        assert_eq!(p("Shift+PgDn"), Ok(HotKey { mods: MOD_SHIFT, vk: 0x22 }));
    }

    #[test]
    fn rejects_bad_keys() {
        assert_eq!(p(""), Err(ParseError::Empty));
        assert_eq!(p("   "), Err(ParseError::Empty));
        assert_eq!(p("Ctrl+Alt"), Err(ParseError::NoKey));
        assert_eq!(p("Ctrl+A+B"), Err(ParseError::TwoKeys));
        assert_eq!(p("Alt+Foo"), Err(ParseError::UnknownKey("Foo".into())));
        assert_eq!(p("F25"), Err(ParseError::UnknownKey("F25".into())));
        assert_eq!(p("Alt+"), Err(ParseError::UnknownKey("".into())));
    }

    #[test]
    fn plain_letters_need_a_modifier() {
        assert_eq!(p("C"), Err(ParseError::NeedsModifier));
        assert_eq!(p("Shift+C"), Err(ParseError::NeedsModifier));
        assert_eq!(p("Shift+Space"), Err(ParseError::NeedsModifier));
        assert!(p("Win+C").is_ok());
        assert!(p("Shift+F5").is_ok());
    }

    #[test]
    fn keys_from_a_key_press() {
        assert_eq!(HotKey::new(MOD_ALT, 0x43), Ok(DEFAULT));
        assert_eq!(HotKey::new(MOD_CONTROL | MOD_SHIFT, 0x7B).unwrap().pretty(), "Ctrl + Shift + F12");
        assert_eq!(HotKey::new(0, 0x2C), Ok(HotKey { mods: 0, vk: 0x2C })); // PrtSc だけでもよい
        assert_eq!(HotKey::new(MOD_SHIFT, 0x41), Err(ParseError::NeedsModifier));
        assert_eq!(HotKey::new(MOD_ALT, 0xBA), Err(ParseError::UnknownKey("0xBA".into()))); // 「:」など名前の無いキー
        assert!(is_modifier_vk(0x11) && is_modifier_vk(0xA4) && is_modifier_vk(0x5B) && !is_modifier_vk(0x43));
        assert_eq!(pretty_mods(MOD_CONTROL | MOD_SHIFT), "Ctrl + Shift + …");
    }

    #[test]
    fn writes_back_the_same_key() {
        for s in ["Alt+C", "Ctrl+Shift+F12", "Ctrl+Win+PrtSc", "Ctrl+Alt+Shift+Win+PageUp", "Alt+0", "Pause"] {
            assert_eq!(p(s).unwrap().to_string(), s);
        }
        // 書き方が違っても、決まった形で書き戻す
        assert_eq!(p("shift+ctrl+printscreen").unwrap().to_string(), "Ctrl+Shift+PrtSc");
    }
}
