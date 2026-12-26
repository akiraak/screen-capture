//! 画面を撮る・切り出す・PNG で保存する。座標はすべて物理ピクセル（仮想スクリーンの座標）。

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug)]
pub struct Shot {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// BGRA、上の行から
    pub px: Vec<u8>,
}

impl Shot {
    /// r を切り出す。r は self の中にあること
    pub fn crop(&self, r: RECT) -> Shot {
        assert!(r.left >= self.x && r.top >= self.y && r.right <= self.x + self.w && r.bottom <= self.y + self.h);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for yy in r.top..r.bottom {
            let start = (((yy - self.y) * self.w + (r.left - self.x)) * 4) as usize;
            px.extend_from_slice(&self.px[start..start + (w * 4) as usize]);
        }
        Shot { x: r.left, y: r.top, w, h, px }
    }
}

pub fn virtual_rect() -> RECT {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

pub fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // 上から下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// 画面の r を撮る
pub fn capture(r: RECT) -> windows::core::Result<Shot> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = bitmap_info(w, h);
        let mut bits = std::ptr::null_mut();
        let result = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).and_then(|dib| {
            let old = SelectObject(mem, dib.into());
            let r2 = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
            let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            r2.map(|_| Shot { x: r.left, y: r.top, w, h, px })
        });
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

/// ファイル名: `YYYY-MM-DD HHMMSS.png`、同じ名前があれば `YYYY-MM-DD HHMMSS (2).png` …
/// ext は拡張子（画像は `png`、動画は `mp4`）
pub fn file_name(t: (u16, u16, u16, u16, u16, u16), n: u32, ext: &str) -> String {
    let base = format!("{:04}-{:02}-{:02} {:02}{:02}{:02}", t.0, t.1, t.2, t.3, t.4, t.5);
    if n <= 1 {
        format!("{}.{}", base, ext)
    } else {
        format!("{} ({}).{}", base, n, ext)
    }
}

fn now() -> (u16, u16, u16, u16, u16, u16) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// まだ無い名前でファイルを作る（同じ秒に 2 枚撮っても上書きしない）
fn create_unique(dir: &Path, t: (u16, u16, u16, u16, u16, u16), ext: &str) -> io::Result<(PathBuf, std::fs::File)> {
    std::fs::create_dir_all(dir)?;
    for n in 1..1000 {
        let path = dir.join(file_name(t, n, ext));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "同じ名前のファイルが多すぎる"))
}

pub fn write_png(s: &Shot, f: impl io::Write) -> io::Result<()> {
    crate::image::write_bgra(s.w, s.h, &s.px, f)
}

/// dir に、日時の名前で PNG を保存する
pub fn save_png(s: &Shot, dir: &Path) -> io::Result<PathBuf> {
    save_png_at(s, dir, now())
}

/// dir に、いまの日時の名前で、空の動画のファイルを作る（名前を取っておく。録画がここに書く）
pub fn reserve_video(dir: &Path) -> io::Result<PathBuf> {
    Ok(create_unique(dir, now(), "mp4")?.0)
}

/// 編集した動画の名前: 元の名前の後ろに ` edit` を付ける。同じ名前があれば ` edit (2)` …
/// 編集したものを、もう一度編集しても、` edit` は重ねない
pub fn edited_name(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    // 終わりの ` edit` と ` edit (数字)` を取る
    let mut base = stem;
    if let Some(i) = stem.rfind(" edit") {
        let rest = &stem[i + 5..];
        let numbered = rest.strip_prefix(" (").and_then(|r| r.strip_suffix(')')).is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
        if i > 0 && (rest.is_empty() || numbered) {
            base = &stem[..i];
        }
    }
    if n <= 1 {
        format!("{} edit{}", base, ext)
    } else {
        format!("{} edit ({}){}", base, n, ext)
    }
}

/// 編集した動画を置く名前を、元の動画と同じフォルダーに取っておく（空のファイルを作る。まだ無い名前で）
pub fn reserve_edited(orig: &Path) -> io::Result<PathBuf> {
    let name = orig.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for n in 1..1000 {
        let path = orig.with_file_name(edited_name(&name, n));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "同じ名前のファイルが多すぎる"))
}

fn save_png_at(s: &Shot, dir: &Path, t: (u16, u16, u16, u16, u16, u16)) -> io::Result<PathBuf> {
    let (path, f) = create_unique(dir, t, "png")?;
    if let Err(e) = write_png(s, f) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Shot {
        // 4x3、ピクセル (x, y) の B に x、G に y を入れる
        let mut px = Vec::new();
        for y in 0..3u8 {
            for x in 0..4u8 {
                px.extend_from_slice(&[x, y, 0, 255]);
            }
        }
        Shot { x: 10, y: 20, w: 4, h: 3, px }
    }

    #[test]
    fn crop_takes_the_right_pixels() {
        let c = sample().crop(RECT { left: 11, top: 21, right: 13, bottom: 23 });
        assert_eq!((c.x, c.y, c.w, c.h), (11, 21, 2, 2));
        assert_eq!(c.px, vec![1, 1, 0, 255, 2, 1, 0, 255, 1, 2, 0, 255, 2, 2, 0, 255]);
    }

    #[test]
    fn file_names() {
        let t = (2026, 12, 5, 9, 3, 7);
        assert_eq!(file_name(t, 1, "png"), "2026-12-05 090307.png");
        assert_eq!(file_name(t, 2, "png"), "2026-12-05 090307 (2).png");
        assert_eq!(file_name(t, 1, "mp4"), "2026-12-05 090307.mp4");
        assert_eq!(file_name(t, 3, "mp4"), "2026-12-05 090307 (3).mp4");
    }

    #[test]
    fn edited_names() {
        assert_eq!(edited_name("2026-12-25 101500.mp4", 1), "2026-12-25 101500 edit.mp4");
        assert_eq!(edited_name("2026-12-25 101500.mp4", 2), "2026-12-25 101500 edit (2).mp4");
        // 編集したものを、もう一度編集しても、重ねない
        assert_eq!(edited_name("2026-12-25 101500 edit.mp4", 1), "2026-12-25 101500 edit.mp4");
        assert_eq!(edited_name("2026-12-25 101500 edit.mp4", 2), "2026-12-25 101500 edit (2).mp4");
        assert_eq!(edited_name("2026-12-25 101500 edit (2).mp4", 3), "2026-12-25 101500 edit (3).mp4");
        // 同じ秒の 2 つ目の動画
        assert_eq!(edited_name("2026-12-25 101500 (2).mp4", 1), "2026-12-25 101500 (2) edit.mp4");
        // 日付の形でない名前、拡張子の無い名前、ほかの語が続く名前
        assert_eq!(edited_name("デモ.mp4", 1), "デモ edit.mp4");
        assert_eq!(edited_name("clip", 2), "clip edit (2)");
        assert_eq!(edited_name("my edits.mp4", 1), "my edits edit.mp4");
        assert_eq!(edited_name("a edit (x).mp4", 1), "a edit (x) edit.mp4");
        assert_eq!(edited_name(" edit.mp4", 1), " edit edit.mp4");
    }

    #[test]
    fn edited_file_is_next_to_the_original_and_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("screen-capture-test-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let orig = dir.join("2026-12-25 101500.mp4");
        std::fs::write(&orig, b"x").unwrap();
        let a = reserve_edited(&orig).unwrap();
        let b = reserve_edited(&orig).unwrap();
        // 編集したものから作っても、続きの番号になる
        let c = reserve_edited(&a).unwrap();
        assert_eq!(a, dir.join("2026-12-25 101500 edit.mp4"));
        assert_eq!(b, dir.join("2026-12-25 101500 edit (2).mp4"));
        assert_eq!(c, dir.join("2026-12-25 101500 edit (3).mp4"));
        assert_eq!(std::fs::read(&orig).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn same_second_does_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("screen-capture-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = (2026, 12, 5, 9, 3, 7);
        let a = save_png_at(&sample(), &dir, t).unwrap();
        let b = save_png_at(&sample(), &dir, t).unwrap();
        assert_eq!(a.file_name().unwrap(), "2026-12-05 090307.png");
        assert_eq!(b.file_name().unwrap(), "2026-12-05 090307 (2).png");
        // PNG として読めて、色が合っていること
        // 動画は、画像と別に数える（同じ秒の画像があっても `(2)` にならない）
        let (v1, _) = create_unique(&dir, t, "mp4").unwrap();
        let (v2, _) = create_unique(&dir, t, "mp4").unwrap();
        assert_eq!(v1.file_name().unwrap(), "2026-12-05 090307.mp4");
        assert_eq!(v2.file_name().unwrap(), "2026-12-05 090307 (2).mp4");
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&b).unwrap()));
        let mut r = dec.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (4, 3));
        assert_eq!(&buf[..6], &[0, 0, 0, 0, 0, 1]); // (0,0) は RGB(0,0,0)、(1,0) は RGB(0,0,1)
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
