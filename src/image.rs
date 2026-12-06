//! 編集する画像: PNG の読み書き、塗りつぶし、モザイク、元に戻す。Win32 には頼らない。
//! 座標は画像のピクセル（左上が 0, 0）。

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::RECT;

/// モザイクのマスの大きさ（画像のピクセル）
pub const MOSAIC_CELL: i32 = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    /// BGRA、上の行から。A は使わない（いつも 255）
    pub px: Vec<u8>,
}

/// 色（B, G, R）
pub type Bgr = [u8; 3];

impl Image {
    pub fn new(w: i32, h: i32, px: Vec<u8>) -> Image {
        assert_eq!(px.len(), (w * h * 4) as usize);
        Image { w, h, px }
    }

    fn idx(&self, x: i32, y: i32) -> usize {
        ((y * self.w + x) * 4) as usize
    }

    pub fn pixel(&self, x: i32, y: i32) -> Bgr {
        let i = self.idx(x, y);
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }

    /// r を画像の中に切り詰める。何も残らなければ None
    pub fn clip(&self, r: RECT) -> Option<RECT> {
        let c = RECT { left: r.left.max(0), top: r.top.max(0), right: r.right.min(self.w), bottom: r.bottom.min(self.h) };
        (c.left < c.right && c.top < c.bottom).then_some(c)
    }

    fn fill_clipped(&mut self, r: RECT, c: Bgr) {
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                let i = self.idx(x, y);
                self.px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    }

    /// 四角を塗る（画像の外は切る）
    pub fn fill(&mut self, r: RECT, c: Bgr) {
        if let Some(r) = self.clip(r) {
            self.fill_clipped(r, c);
        }
    }

    /// 四角にモザイクをかける。格子は画像の左上にそろえ、マスごとに四角の中の部分の平均の色で塗る
    pub fn mosaic(&mut self, r: RECT, cell: i32) {
        let Some(r) = self.clip(r) else { return };
        let mut cy = r.top - r.top.rem_euclid(cell);
        while cy < r.bottom {
            let mut cx = r.left - r.left.rem_euclid(cell);
            while cx < r.right {
                let part = RECT { left: cx.max(r.left), top: cy.max(r.top), right: (cx + cell).min(r.right), bottom: (cy + cell).min(r.bottom) };
                let mut sum = [0u64; 3];
                for y in part.top..part.bottom {
                    for x in part.left..part.right {
                        let p = self.pixel(x, y);
                        for k in 0..3 {
                            sum[k] += p[k] as u64;
                        }
                    }
                }
                let n = ((part.right - part.left) * (part.bottom - part.top)) as u64;
                let avg = [((sum[0] + n / 2) / n) as u8, ((sum[1] + n / 2) / n) as u8, ((sum[2] + n / 2) / n) as u8];
                self.fill_clipped(part, avg);
                cx += cell;
            }
            cy += cell;
        }
    }

    /// 四角のピクセルを取っておく（元に戻すため）
    fn patch(&self, r: RECT) -> Patch {
        let mut px = Vec::with_capacity(((r.right - r.left) * (r.bottom - r.top) * 4) as usize);
        for y in r.top..r.bottom {
            px.extend_from_slice(&self.px[self.idx(r.left, y)..self.idx(r.right, y)]);
        }
        Patch { r, px }
    }

    fn restore(&mut self, p: &Patch) {
        let row = ((p.r.right - p.r.left) * 4) as usize;
        for (k, y) in (p.r.top..p.r.bottom).enumerate() {
            let i = self.idx(p.r.left, y);
            self.px[i..i + row].copy_from_slice(&p.px[k * row..(k + 1) * row]);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Fill(RECT, Bgr),
    Mosaic(RECT),
}

#[derive(Debug)]
struct Patch {
    r: RECT,
    px: Vec<u8>,
}

/// 編集中の画像と、元に戻すための記録
#[derive(Debug)]
pub struct Doc {
    pub img: Image,
    undo: Vec<Patch>,
    /// 保存したときの undo の長さ。None は、保存した状態に戻れない（保存のあとに戻した分を、また変えた）
    saved_at: Option<usize>,
}

impl Doc {
    pub fn new(img: Image) -> Doc {
        Doc { img, undo: Vec::new(), saved_at: Some(0) }
    }

    /// かける。何も変わらない（四角が画像の外）ときは false
    pub fn apply(&mut self, e: Edit) -> bool {
        let r = match e {
            Edit::Fill(r, _) | Edit::Mosaic(r) => r,
        };
        let Some(r) = self.img.clip(r) else { return false };
        if self.saved_at.is_some_and(|s| s > self.undo.len()) {
            self.saved_at = None;
        }
        self.undo.push(self.img.patch(r));
        match e {
            Edit::Fill(_, c) => self.img.fill(r, c),
            Edit::Mosaic(_) => self.img.mosaic(r, MOSAIC_CELL),
        }
        true
    }

    /// 1 つ戻す。戻すものがなければ false
    pub fn undo(&mut self) -> bool {
        let Some(p) = self.undo.pop() else { return false };
        self.img.restore(&p);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn mark_saved(&mut self) {
        self.saved_at = Some(self.undo.len());
    }

    pub fn dirty(&self) -> bool {
        self.saved_at != Some(self.undo.len())
    }
}

/// PNG を読む。色の形は何でもよい（透明の部分は、透明でなかったものとして読む）
pub fn load_png(path: &Path) -> io::Result<Image> {
    let mut dec = png::Decoder::new(io::BufReader::new(std::fs::File::open(path)?));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(io::Error::other)?;
    let mut buf = vec![0; r.output_buffer_size().ok_or_else(|| io::Error::other("画像が大きすぎる"))?];
    let info = r.next_frame(&mut buf).map_err(io::Error::other)?;
    let (w, h) = (info.width as i32, info.height as i32);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(io::Error::other("パレットの PNG を読めない")),
    };
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let row = &buf[y * info.line_size..][..w as usize * ch];
        for p in row.chunks_exact(ch) {
            let (r, g, b) = if ch <= 2 { (p[0], p[0], p[0]) } else { (p[0], p[1], p[2]) };
            px.extend_from_slice(&[b, g, r, 255]);
        }
    }
    Ok(Image::new(w, h, px))
}

/// RGB の PNG で書く
pub fn write_png(img: &Image, f: impl io::Write) -> io::Result<()> {
    write_bgra(img.w, img.h, &img.px, f)
}

/// BGRA のピクセルを、RGB の PNG で書く
pub fn write_bgra(w: i32, h: i32, px: &[u8], f: impl io::Write) -> io::Result<()> {
    let mut enc = png::Encoder::new(io::BufWriter::new(f), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(io::Error::other)?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for p in px.chunks_exact(4) {
        rgb.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    wr.write_image_data(&rgb).map_err(io::Error::other)?;
    wr.finish().map_err(io::Error::other)
}

/// path に上書きで保存する。同じフォルダーの一時ファイルに書いてから入れ替える
pub fn save_over(img: &Image, path: &Path) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let r = std::fs::File::create(&tmp).and_then(|f| write_png(img, f)).and_then(|_| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    /// (x, y) の B に x、G に y、R に x + y を入れた画像
    fn sample(w: i32, h: i32) -> Image {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[x as u8, y as u8, (x + y) as u8, 255]);
            }
        }
        Image::new(w, h, px)
    }

    #[test]
    fn fill_is_clipped() {
        let mut img = sample(10, 10);
        img.fill(rc(8, -5, 20, 2), [1, 2, 3]);
        assert_eq!(img.pixel(8, 0), [1, 2, 3]);
        assert_eq!(img.pixel(9, 1), [1, 2, 3]);
        assert_eq!(img.pixel(7, 0), [7, 0, 7]);
        assert_eq!(img.pixel(8, 2), [8, 2, 10]);
        assert_eq!(img.clip(rc(10, 0, 20, 5)), None);
    }

    #[test]
    fn mosaic_averages_cells_aligned_to_origin() {
        let mut img = sample(40, 40);
        // 四角は (10,10)-(20,20)。格子の線 16 で 4 つの部分に分かれる
        img.mosaic(rc(10, 10, 20, 20), 16);
        // (10..16, 10..16) の平均: B = 12.5 → 13、G = 13、R = 25
        assert_eq!(img.pixel(10, 10), [13, 13, 25]);
        assert_eq!(img.pixel(15, 15), [13, 13, 25]);
        // (16..20, 10..16): B = 17.5 → 18、G = 12.5 → 13、R = 30
        assert_eq!(img.pixel(16, 10), [18, 13, 30]);
        // 四角の外は変わらない
        assert_eq!(img.pixel(9, 10), [9, 10, 19]);
        assert_eq!(img.pixel(20, 20), [20, 20, 40]);
    }

    #[test]
    fn mosaic_twice_is_the_same() {
        let mut a = sample(50, 30);
        a.mosaic(rc(3, 5, 45, 28), 16);
        let once = a.clone();
        a.mosaic(rc(3, 5, 45, 28), 16);
        assert_eq!(a, once);
        // 内側の小さい四角にかけ直しても変わらない
        a.mosaic(rc(16, 16, 32, 28), 16);
        assert_eq!(a, once);
    }

    #[test]
    fn undo_restores_every_byte() {
        let orig = sample(30, 20);
        let mut d = Doc::new(orig.clone());
        assert!(!d.dirty());
        assert!(d.apply(Edit::Fill(rc(2, 2, 10, 10), [9, 9, 9])));
        assert!(d.apply(Edit::Mosaic(rc(5, 0, 30, 20))));
        assert!(!d.apply(Edit::Fill(rc(40, 0, 50, 5), [0, 0, 0]))); // 画像の外
        assert!(d.dirty());
        assert!(d.undo());
        assert!(d.undo());
        assert!(!d.undo());
        assert_eq!(d.img, orig);
        assert!(!d.dirty());
    }

    #[test]
    fn dirty_after_save_and_undo() {
        let mut d = Doc::new(sample(10, 10));
        d.apply(Edit::Fill(rc(0, 0, 2, 2), [1, 1, 1]));
        d.mark_saved();
        assert!(!d.dirty());
        d.undo();
        assert!(d.dirty());
        // 戻したあとに別のことをすると、保存した状態には戻れない
        d.apply(Edit::Fill(rc(5, 5, 6, 6), [1, 1, 1]));
        assert!(d.dirty());
        d.undo();
        assert!(d.dirty());
    }

    #[test]
    fn png_round_trip_and_overwrite() {
        let dir = std::env::temp_dir().join(format!("screen-capture-image-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        let a = sample(7, 5);
        save_over(&a, &path).unwrap();
        assert_eq!(load_png(&path).unwrap(), a);
        let mut b = a.clone();
        b.fill(rc(0, 0, 3, 3), [200, 100, 50]);
        save_over(&b, &path).unwrap();
        assert_eq!(load_png(&path).unwrap(), b);
        // 一時ファイルは残らない
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("a.png")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_rgba_and_gray() {
        let dir = std::env::temp_dir().join(format!("screen-capture-image-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (ct, data, want) in [
            (png::ColorType::Rgba, vec![10u8, 20, 30, 0, 40, 50, 60, 255], [[30u8, 20, 10], [60, 50, 40]]),
            (png::ColorType::Grayscale, vec![7u8, 9], [[7, 7, 7], [9, 9, 9]]),
        ] {
            let path = dir.join("g.png");
            let mut enc = png::Encoder::new(std::fs::File::create(&path).unwrap(), 2, 1);
            enc.set_color(ct);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&data).unwrap();
            let img = load_png(&path).unwrap();
            assert_eq!((img.pixel(0, 0), img.pixel(1, 0)), (want[0], want[1]));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
