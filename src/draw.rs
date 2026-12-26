//! なめらかな図形（角の丸い四角、線のアイコン）を GDI+ で描く。文字は GDI で描く。
//! 色は 0xAARRGGBB。座標は物理ピクセル。

use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::GdiPlus::*;

/// アプリの始めに 1 回だけ呼ぶ
pub fn startup() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    let mut token = 0usize;
    unsafe {
        let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    }
}

/// 線のアイコン。24 x 24 の格子で描いたものを、size に広げる
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Fill,
    Mosaic,
    Undo,
    Copy,
    DragOut,
    Save,
    Chevron,
    Plus,
    Zoom,
    Image,
    Folder,
    Min,
    Max,
    Restore,
    Close,
    /// 再生（塗った三角）
    Play,
    /// 一時停止（塗った 2 本の棒）
    Pause,
    /// 動画（枠の中に再生の三角）
    Video,
}

pub struct G {
    g: *mut GpGraphics,
}

impl G {
    pub fn new(hdc: HDC) -> G {
        let mut g = std::ptr::null_mut();
        unsafe {
            GdipCreateFromHDC(hdc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        G { g }
    }

    fn pen(argb: u32, w: f32) -> *mut GpPen {
        let mut p = std::ptr::null_mut();
        unsafe {
            GdipCreatePen1(argb, w, UnitPixel, &mut p);
            GdipSetPenLineCap197819(p, LineCapRound, LineCapRound, DashCapRound);
            GdipSetPenLineJoin(p, LineJoinRound);
        }
        p
    }

    fn brush(argb: u32) -> *mut GpBrush {
        let mut b = std::ptr::null_mut();
        unsafe {
            GdipCreateSolidFill(argb, &mut b);
        }
        b as *mut GpBrush
    }

    fn round_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
        let mut p = std::ptr::null_mut();
        let r = r.min(w / 2.0).min(h / 2.0);
        unsafe {
            GdipCreatePath(FillModeWinding, &mut p);
            if r <= 0.0 {
                GdipAddPathLine(p, x, y, x + w, y);
                GdipAddPathLine(p, x + w, y, x + w, y + h);
                GdipAddPathLine(p, x + w, y + h, x, y + h);
            } else {
                let d = r * 2.0;
                GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
                GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
                GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
                GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            }
            GdipClosePathFigure(p);
        }
        p
    }

    pub fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, argb: u32) {
        unsafe {
            let p = Self::round_path(x, y, w, h, r);
            let b = Self::brush(argb);
            GdipFillPath(self.g, b, p);
            GdipDeleteBrush(b);
            GdipDeletePath(p);
        }
    }

    /// 塗った丸
    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, argb: u32) {
        unsafe {
            let b = Self::brush(argb);
            GdipFillEllipse(self.g, b, cx - r, cy - r, r * 2.0, r * 2.0);
            GdipDeleteBrush(b);
        }
    }

    /// 塗った多角形
    fn fill_poly(&self, pts: &[(f32, f32)], argb: u32) {
        let pts: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        unsafe {
            let b = Self::brush(argb);
            GdipFillPolygon(self.g, b, pts.as_ptr(), pts.len() as i32, FillModeWinding);
            GdipDeleteBrush(b);
        }
    }

    /// 角の丸い四角の線。線の真ん中が四角の縁に来る
    pub fn stroke_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, argb: u32, width: f32) {
        unsafe {
            let p = Self::round_path(x, y, w, h, r);
            let pen = Self::pen(argb, width);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
            GdipDeletePath(p);
        }
    }

    /// アイコンを (x, y) から size の四角に描く
    pub fn icon(&self, icon: Icon, x: f32, y: f32, size: f32, argb: u32, stroke: f32) {
        let s = size / 24.0;
        let px = |v: f32| x + v * s;
        let py = |v: f32| y + v * s;
        let pen = Self::pen(argb, stroke);
        let line = |x1: f32, y1: f32, x2: f32, y2: f32| unsafe {
            GdipDrawLine(self.g, pen, px(x1), py(y1), px(x2), py(y2));
        };
        let rrect = |x0: f32, y0: f32, w: f32, h: f32, r: f32| self.stroke_round(px(x0), py(y0), w * s, h * s, r * s, argb, stroke);
        let frect = |x0: f32, y0: f32, w: f32, h: f32, r: f32, a: u32| self.fill_round(px(x0), py(y0), w * s, h * s, r * s, a);
        let faded = (argb & 0x00ff_ffff) | (((argb >> 24) * 45 / 100) << 24);
        match icon {
            Icon::Fill => {
                rrect(3.5, 3.5, 17.0, 17.0, 2.5);
                frect(3.5, 12.0, 17.0, 8.5, 2.5, argb);
                frect(3.5, 12.0, 17.0, 3.0, 0.0, argb);
            }
            Icon::Mosaic => {
                rrect(3.5, 3.5, 17.0, 17.0, 2.5);
                frect(3.5, 3.5, 5.7, 5.7, 1.2, faded);
                frect(9.2, 9.2, 5.7, 5.7, 0.0, argb);
                frect(14.8, 14.8, 5.7, 5.7, 1.2, faded);
                frect(14.8, 3.5, 5.7, 5.7, 1.2, faded);
                frect(3.5, 14.8, 5.7, 5.7, 1.2, faded);
            }
            Icon::Undo => {
                line(9.0, 14.0, 4.0, 9.0);
                line(4.0, 9.0, 9.0, 4.0);
                line(4.0, 9.0, 14.5, 9.0);
                unsafe {
                    // 半円（右回り、上から下へ）
                    GdipDrawArc(self.g, pen, px(9.0), py(9.0), 11.0 * s, 11.0 * s, 270.0, 180.0);
                }
                line(14.5, 20.0, 11.0, 20.0);
            }
            Icon::Copy => {
                // 後ろの四角は、前の四角に隠れない左と上だけ
                line(3.0, 5.0, 3.0, 13.0);
                line(5.0, 3.0, 13.0, 3.0);
                line(5.0, 15.0, 6.5, 15.0);
                line(15.0, 5.0, 15.0, 6.5);
                unsafe {
                    GdipDrawArc(self.g, pen, px(3.0), py(3.0), 4.0 * s, 4.0 * s, 180.0, 90.0);
                    GdipDrawArc(self.g, pen, px(11.0), py(3.0), 4.0 * s, 4.0 * s, 270.0, 90.0);
                    GdipDrawArc(self.g, pen, px(3.0), py(11.0), 4.0 * s, 4.0 * s, 90.0, 90.0);
                }
                rrect(8.5, 8.5, 12.5, 12.5, 2.0);
            }
            Icon::DragOut => {
                // 右上が開いた四角と、そこから外へ出る矢印
                line(11.0, 4.5, 5.5, 4.5);
                line(3.5, 6.5, 3.5, 18.5);
                line(5.5, 20.5, 17.5, 20.5);
                line(19.5, 18.5, 19.5, 13.0);
                unsafe {
                    GdipDrawArc(self.g, pen, px(3.5), py(4.5), 4.0 * s, 4.0 * s, 180.0, 90.0);
                    GdipDrawArc(self.g, pen, px(3.5), py(16.5), 4.0 * s, 4.0 * s, 90.0, 90.0);
                    GdipDrawArc(self.g, pen, px(15.5), py(16.5), 4.0 * s, 4.0 * s, 0.0, 90.0);
                }
                line(10.5, 13.5, 20.5, 3.5);
                line(15.0, 3.5, 20.5, 3.5);
                line(20.5, 3.5, 20.5, 9.0);
            }
            Icon::Save => {
                rrect(3.5, 3.5, 17.0, 17.0, 2.5);
                rrect(7.5, 13.5, 9.0, 7.0, 1.0);
                line(8.0, 3.5, 8.0, 7.5);
                line(8.0, 7.5, 14.5, 7.5);
            }
            Icon::Chevron => {
                line(6.0, 9.0, 12.0, 15.0);
                line(12.0, 15.0, 18.0, 9.0);
            }
            Icon::Plus => {
                line(12.0, 5.0, 12.0, 19.0);
                line(5.0, 12.0, 19.0, 12.0);
            }
            Icon::Zoom => {
                unsafe {
                    GdipDrawEllipse(self.g, pen, px(4.0), py(4.0), 14.0 * s, 14.0 * s);
                }
                line(16.0, 16.0, 21.0, 21.0);
            }
            Icon::Image => {
                rrect(3.5, 3.5, 17.0, 17.0, 2.5);
                unsafe {
                    GdipDrawEllipse(self.g, pen, px(7.0), py(7.0), 4.0 * s, 4.0 * s);
                }
                line(20.5, 15.0, 16.5, 11.0);
                line(16.5, 11.0, 6.5, 20.5);
            }
            Icon::Folder => {
                // 見出しの付いたフォルダー
                line(3.5, 7.0, 3.5, 18.0);
                line(5.5, 20.0, 18.5, 20.0);
                line(20.5, 18.0, 20.5, 10.0);
                line(18.5, 8.0, 12.0, 8.0);
                line(12.0, 8.0, 10.0, 5.0);
                line(10.0, 5.0, 5.5, 5.0);
                unsafe {
                    GdipDrawArc(self.g, pen, px(3.5), py(5.0), 4.0 * s, 4.0 * s, 180.0, 90.0);
                    GdipDrawArc(self.g, pen, px(3.5), py(16.0), 4.0 * s, 4.0 * s, 90.0, 90.0);
                    GdipDrawArc(self.g, pen, px(16.5), py(16.0), 4.0 * s, 4.0 * s, 0.0, 90.0);
                    GdipDrawArc(self.g, pen, px(16.5), py(8.0), 4.0 * s, 4.0 * s, 270.0, 90.0);
                }
            }
            Icon::Min => line(6.0, 12.0, 18.0, 12.0),
            Icon::Max => rrect(6.5, 6.5, 11.0, 11.0, 1.2),
            Icon::Restore => {
                rrect(6.0, 8.5, 9.5, 9.5, 1.2);
                line(8.5, 6.0, 16.5, 6.0);
                line(18.0, 7.5, 18.0, 15.5);
                unsafe {
                    GdipDrawArc(self.g, pen, px(15.0), py(6.0), 3.0 * s, 3.0 * s, 270.0, 90.0);
                }
            }
            Icon::Close => {
                line(6.5, 6.5, 17.5, 17.5);
                line(17.5, 6.5, 6.5, 17.5);
            }
            Icon::Play => self.fill_poly(&[(px(7.5), py(4.5)), (px(19.5), py(12.0)), (px(7.5), py(19.5))], argb),
            Icon::Pause => {
                frect(6.0, 5.0, 4.0, 14.0, 1.0, argb);
                frect(14.0, 5.0, 4.0, 14.0, 1.0, argb);
            }
            Icon::Video => {
                rrect(3.5, 5.5, 17.0, 13.0, 2.5);
                self.fill_poly(&[(px(10.0), py(9.0)), (px(15.5), py(12.0)), (px(10.0), py(15.0))], argb);
            }
        }
        unsafe {
            GdipDeletePen(pen);
        }
    }
}

impl Drop for G {
    fn drop(&mut self) {
        unsafe {
            GdipFlush(self.g, FlushIntentionSync);
            GdipDeleteGraphics(self.g);
        }
    }
}
