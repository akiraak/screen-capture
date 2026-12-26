//! 編集画面から、ほかのアプリ（ブラウザなど）へ、画像をファイルとしてドラッグで渡す。
//! 渡すのは元のファイルではなく、いまの編集の結果を一時フォルダーに書いた写し。
//! - 保存していない編集があっても、隠す前の画像を渡さない。元のファイルも変えない
//! - ブラウザは、ドロップのあと、投稿するときにファイルを読むことがある。写しなら、あとで保存や編集をしてもこわれない
//!
//! そのため写しはすぐには消さず、1 日たったものを、起動したときと次に渡すときに消す。

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{IDropSource, DROPEFFECT_COPY, DROPEFFECT_NONE};
use windows::Win32::UI::Shell::*;

use crate::image::{self, Image};

const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

fn root() -> PathBuf {
    std::env::temp_dir().join("screen-capture-drag")
}

/// root の下に、渡すたびに新しいフォルダーを作り、その中の name のパスを返す（ファイルは、まだ無い）
fn new_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = root.join(format!("{}-{}", std::process::id(), t));
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(name))
}

/// root の下に、渡すたびに新しいフォルダーを作り、name のファイル名で書く
fn write_copy(root: &Path, img: &Image, name: &str) -> io::Result<PathBuf> {
    let path = new_path(root, name)?;
    image::write_png(img, std::fs::File::create(&path)?)?;
    Ok(path)
}

fn clean(root: &Path, keep: Duration) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d >= keep));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// 古い写しを消す
pub fn clean_old() {
    clean(&root(), KEEP);
}

fn is_under(root: &Path, path: &Path) -> bool {
    // 一時フォルダーは短い名前（8.3）のことがあるので、正式なパスにそろえて比べる
    matches!((root.canonicalize(), path.canonicalize()), (Ok(r), Ok(p)) if p.starts_with(&r))
}

/// 渡すために作った写しか（編集画面に落とされても、開かないため）
pub fn is_copy(path: &Path) -> bool {
    is_under(&root(), path)
}

/// 渡すための写しを作る
pub fn make_copy(img: &Image, name: &str) -> io::Result<PathBuf> {
    clean_old();
    write_copy(&root(), img, name)
}

/// 渡すための写しを置くパスを決める（動画用。中身は、呼んだ側が書く）
pub fn copy_path(name: &str) -> io::Result<PathBuf> {
    clean_old();
    new_path(&root(), name)
}

fn data_object(path: &Path) -> windows::core::Result<IDataObject> {
    use std::os::windows::ffi::OsStrExt;
    let p: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None)?;
        item.BindToHandler(None, &BHID_DataObject)
    }
}

/// ドラッグを始める。マウスのボタンを押している間に呼ぶ。落とすかやめるまで戻らない（その間もメッセージは流れる）。
/// 相手が受け取ったら true、やめたら（Esc や、受け取らない所で離したら）false
pub fn run(hwnd: HWND, path: &Path) -> windows::core::Result<bool> {
    let data = data_object(path)?;
    unsafe { SHDoDragDrop(Some(hwnd), &data, None::<&IDropSource>, DROPEFFECT_COPY).map(|e| e != DROPEFFECT_NONE) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{OleInitialize, ReleaseStgMedium, CF_HDROP};

    fn test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("screen-capture-test-{}-{}", name, std::process::id()))
    }

    fn img() -> Image {
        Image::new(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])
    }

    #[test]
    fn copies_are_separate_and_cleaned_when_old() {
        let root = test_root("copy");
        let a = write_copy(&root, &img(), "画像 1.png").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let b = write_copy(&root, &img(), "画像 1.png").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.file_name().unwrap(), "画像 1.png");
        assert_eq!(image::load_png(&a).unwrap(), img());
        assert!(is_under(&root, &a));
        assert!(!is_under(&a, &root));
        clean(&root, KEEP);
        assert!(a.exists() && b.exists());
        std::thread::sleep(Duration::from_millis(50));
        clean(&root, Duration::ZERO);
        assert!(!a.exists() && !b.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// ブラウザが受け取る形（CF_HDROP）で、写しのパスが 1 つ入っている
    #[test]
    fn data_object_holds_the_file() {
        let root = test_root("data");
        let path = write_copy(&root, &img(), "画像 2.png").unwrap();
        unsafe {
            OleInitialize(None).unwrap();
            let data = data_object(&path).unwrap();
            let f = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
            let mut m = data.GetData(&f).unwrap();
            let h = HDROP(m.u.hGlobal.0);
            assert_eq!(DragQueryFileW(h, u32::MAX, None), 1);
            let mut buf = [0u16; 1024];
            let n = DragQueryFileW(h, 0, Some(&mut buf)) as usize;
            let got = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
            assert_eq!(got.canonicalize().unwrap(), path.canonicalize().unwrap());
            ReleaseStgMedium(&mut m);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
