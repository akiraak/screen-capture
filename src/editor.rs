//! 編集画面: 画像 1 つにつき 1 つのウィンドウ。いちばん上にタイトルと道具の段（自分で描く）、その下に画像、下に情報の段。
//! 見た目はデザインの案 4（黒・保存を目立たせない、2026-12-05 に利用者が選んだ）。
//! 塗りつぶし・モザイクは、画像の上をドラッグしてかける。保存は元のファイルに上書きする。
//! 常駐と同じスレッドで動く。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::capture::bitmap_info;
use crate::drag_out;
use crate::draw::{Icon, G};
use crate::theme::*;
use crate::image::{self, Bgr, Doc, Edit, Image};
use crate::overlay::sel_rect;
use crate::win::{self, wide};
use crate::windows_list::is_click;

const CLASS: PCWSTR = w!("ScreenCaptureEditor");
const POP_CLASS: PCWSTR = w!("ScreenCaptureColors");
/// 色の見本から「ほかの色」を選んだとき、編集画面に色の選択の画面を開かせる
const WM_MORE_COLOR: u32 = WM_APP + 10;

// 大きさ（96 dpi のとき。拡大率に合わせて広げる）
const BAR: i32 = 52;
const STATUS: i32 = 30;
const CAP_W: i32 = 46;
const MARGIN: i32 = 16;

/// 色の見本（B, G, R）: 黒・白・灰・赤・黄・緑・青
pub const PALETTE: [Bgr; 7] = [[0x11, 0x11, 0x11], [255, 255, 255], [0x8a, 0x8a, 0x8a], [0x4d, 0x48, 0xe5], [0x3d, 0xc5, 0xff], [0x6c, 0xa4, 0x30], [0xdd, 0x63, 0x3e]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Fill,
    Mosaic,
}

/// 道具の段のボタン
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Btn {
    Tool(Tool),
    Color,
    Undo,
    Copy,
    /// ここからほかのアプリへドラッグして、画像をファイルで渡す
    DragOut,
    Save,
}

/// 文字のないボタンの説明（カーソルを乗せると出る）
const TIPS: [(Btn, PCWSTR); 5] = [
    (Btn::Color, w!("塗りつぶしの色を選ぶ")),
    (Btn::Undo, w!("元に戻す（Ctrl+Z）")),
    (Btn::Copy, w!("画像をコピー（Ctrl+C）")),
    (Btn::DragOut, w!("ここからブラウザなどへドラッグして、画像をファイルで渡す")),
    (Btn::Save, w!("上書き保存して閉じる（Ctrl+S は保存だけ）")),
];

/// 最小化・最大化・閉じる（自分で描く）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cap {
    Min,
    Max,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hover {
    Btn(Btn),
    Cap(Cap),
}

thread_local! {
    /// いまの色。アプリを終えるまで覚えておく（ウィンドウをまたいで同じ）
    static COLOR: Cell<Bgr> = const { Cell::new(PALETTE[0]) };
    static CUSTOM: RefCell<[COLORREF; 16]> = const { RefCell::new([COLORREF(0x00ffffff); 16]) };
    static OPEN: Cell<usize> = const { Cell::new(0) };
    /// 色の見本を閉じた時刻。「色」を押して閉じたとき、すぐ開き直さないため
    static POP_CLOSED: Cell<u64> = const { Cell::new(0) };
}

/// 画像を表示する四角（クライアントの座標）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 画像（iw x ih）を area に置く。入りきるなら等倍、入らなければ縦横の比を保って縮める。真ん中に置く
pub fn fit(iw: i32, ih: i32, area: RECT) -> View {
    let (aw, ah) = ((area.right - area.left).max(1), (area.bottom - area.top).max(1));
    let (w, h) = if iw <= aw && ih <= ah {
        (iw, ih)
    } else if aw as i64 * ih as i64 <= ah as i64 * iw as i64 {
        (aw, ((ih as i64 * aw as i64 / iw as i64) as i32).max(1))
    } else {
        (((iw as i64 * ah as i64 / ih as i64) as i32).max(1), ah)
    };
    View { x: area.left + (aw - w) / 2, y: area.top + (ah - h) / 2, w, h }
}

/// クライアントの点 → 画像のピクセル（画像の外なら、いちばん近い端のピクセル）
pub fn to_image(v: View, iw: i32, ih: i32, p: (i32, i32)) -> (i32, i32) {
    let x = ((p.0 - v.x) as i64 * iw as i64).div_euclid(v.w as i64) as i32;
    let y = ((p.1 - v.y) as i64 * ih as i64).div_euclid(v.h as i64) as i32;
    (x.clamp(0, iw - 1), y.clamp(0, ih - 1))
}

/// 画像の四角 → それを覆うクライアントの四角
pub fn to_client(v: View, iw: i32, ih: i32, r: RECT) -> RECT {
    let fx = |x: i32, up: bool| v.x + ((x as i64 * v.w as i64 + if up { iw as i64 - 1 } else { 0 }) / iw as i64) as i32;
    let fy = |y: i32, up: bool| v.y + ((y as i64 * v.h as i64 + if up { ih as i64 - 1 } else { 0 }) / ih as i64) as i32;
    RECT { left: fx(r.left, false), top: fy(r.top, false), right: fx(r.right, true), bottom: fy(r.bottom, true) }
}

/// 道具の段の並び
#[derive(Default)]
struct Layout {
    buttons: Vec<(Btn, RECT)>,
    divs: Vec<i32>,
    name: RECT,
    caps: Vec<(Cap, RECT)>,
    /// 左のボタンの右端（いちばん狭くしたときの目安）
    left_end: i32,
}

struct Editor {
    path: PathBuf,
    doc: Doc,
    tool: Tool,
    dpi: u32,
    font: HFONT,
    font_small: HFONT,
    /// ボタンの説明を出す窓（編集画面と一緒に消える）
    tip: HWND,
    lay: Layout,
    hover: Option<Hover>,
    cap_down: Option<Cap>,
    /// ボタンを押した点（クライアントの座標）。画像の上で押したときだけ
    press: Option<(i32, i32)>,
    drag_to: (i32, i32),
}

impl Editor {
    fn scale(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn bar_h(&self) -> i32 {
        self.scale(BAR)
    }

    fn status_h(&self) -> i32 {
        self.scale(STATUS)
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        unsafe {
            for f in [self.font, self.font_small] {
                let _ = DeleteObject(f.into());
            }
        }
        self.font = make_font(self.scale(13), FW_NORMAL.0 as i32);
        self.font_small = make_font(self.scale(12), FW_NORMAL.0 as i32);
    }

    /// 画像を置く場所（クライアントの座標）
    fn stage(&self, hwnd: HWND) -> RECT {
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut c);
        }
        RECT { left: c.left, top: self.bar_h() + 1, right: c.right, bottom: (c.bottom - self.status_h() - 1).max(self.bar_h() + 2) }
    }

    fn view(&self, hwnd: HWND) -> View {
        let s = self.stage(hwnd);
        let m = self.scale(MARGIN);
        fit(self.doc.img.w, self.doc.img.h, RECT { left: s.left + m, top: s.top + m, right: s.right - m, bottom: s.bottom - m })
    }

    /// いまドラッグしている四角（画像の座標）。ドラッグでなければ None
    fn drag_rect(&self, hwnd: HWND) -> Option<RECT> {
        let a = self.press?;
        if is_click(a, self.drag_to) {
            return None;
        }
        let v = self.view(hwnd);
        let (iw, ih) = (self.doc.img.w, self.doc.img.h);
        Some(sel_rect(to_image(v, iw, ih, a), to_image(v, iw, ih, self.drag_to)))
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn title(&self) -> String {
        format!("{}{} - screen-capture", if self.doc.dirty() { "*" } else { "" }, self.file_name())
    }

    /// 道具の段を並べ直す（大きさか拡大率が変わったとき）
    fn relayout(&mut self, hwnd: HWND) {
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut c);
        }
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let u = |v: i32| self.scale(v);
        let bar = self.bar_h();
        let (bh, top) = (u(36), (bar - u(36)) / 2);
        let mut lay = Layout::default();
        let mut x = u(10) + u(36) + u(4); // 左端のアイコンのあと
        let mut push = |b: Btn, w: i32, x: &mut i32| {
            lay.buttons.push((b, RECT { left: *x, top, right: *x + w, bottom: top + bh }));
            *x += w + u(2);
        };
        let iconed = |s: &str| u(10) + u(18) + u(8) + text_w(hdc, self.font, s) + u(10);
        push(Btn::Tool(Tool::Fill), iconed("塗りつぶし"), &mut x);
        push(Btn::Tool(Tool::Mosaic), iconed("モザイク"), &mut x);
        lay.divs.push(x + u(5));
        x += u(12);
        push(Btn::Color, u(10) + u(16) + u(6) + u(14) + u(8), &mut x);
        lay.divs.push(x + u(5));
        x += u(12);
        push(Btn::Undo, u(38), &mut x);
        push(Btn::Copy, u(38), &mut x);
        push(Btn::DragOut, u(38), &mut x);
        lay.left_end = x;
        // 右から: 閉じる・最大化・最小化、保存
        let mut rx = c.right;
        for cap in [Cap::Close, Cap::Max, Cap::Min] {
            lay.caps.push((cap, RECT { left: rx - u(CAP_W), top: 0, right: rx, bottom: bar }));
            rx -= u(CAP_W);
        }
        let sw = u(14) + u(16) + u(14);
        let st = (bar - u(32)) / 2;
        lay.buttons.push((Btn::Save, RECT { left: rx - u(8) - sw, top: st, right: rx - u(8), bottom: st + u(32) }));
        lay.name = RECT { left: x + u(12), top: 0, right: rx - u(8) - sw - u(12), bottom: bar };
        unsafe {
            ReleaseDC(Some(hwnd), hdc);
        }
        self.lay = lay;
        self.place_tips(hwnd);
    }

    /// 説明を出す場所と文字の大きさを、いまの並びに合わせる
    fn place_tips(&self, hwnd: HWND) {
        if self.tip.is_invalid() {
            return;
        }
        unsafe {
            SendMessageW(self.tip, WM_SETFONT, Some(WPARAM(self.font_small.0 as usize)), Some(LPARAM(0)));
            for (i, (b, _)) in TIPS.iter().enumerate() {
                let ti = TTTOOLINFOW { rect: self.button_rect(*b).unwrap_or_default(), ..tool_info(hwnd, i) };
                SendMessageW(self.tip, TTM_NEWTOOLRECTW, None, Some(LPARAM(&ti as *const _ as isize)));
            }
        }
    }

    fn button_at(&self, p: (i32, i32)) -> Option<Btn> {
        self.lay.buttons.iter().find(|(_, r)| contains(r, p)).map(|(b, _)| *b)
    }

    fn cap_at(&self, p: (i32, i32)) -> Option<Cap> {
        self.lay.caps.iter().find(|(_, r)| contains(r, p)).map(|(c, _)| *c)
    }

    fn button_rect(&self, b: Btn) -> Option<RECT> {
        self.lay.buttons.iter().find(|(x, _)| *x == b).map(|(_, r)| *r)
    }

    /// 窓の幅の下限（クライアント）
    fn min_client_w(&self) -> i32 {
        let save = self.button_rect(Btn::Save).map(|r| r.right - r.left).unwrap_or(0);
        self.lay.left_end + self.scale(60) + save + self.scale(8) + self.scale(CAP_W) * 3
    }
}

fn tool_info(hwnd: HWND, id: usize) -> TTTOOLINFOW {
    TTTOOLINFOW {
        // 終わりの lpReserved は、新しい版（comctl32 の 6）だけのもの。入れると、いま使う版では登録できない
        cbSize: std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32,
        uFlags: TTF_SUBCLASS,
        hwnd,
        uId: id,
        ..Default::default()
    }
}

/// ボタンの説明を出す窓を作る（場所は place_tips で合わせる）
fn create_tips(hwnd: HWND) -> windows::core::Result<HWND> {
    unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        let style = WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX);
        let tip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, None, style, 0, 0, 0, 0, Some(hwnd), None, None, None)?;
        SendMessageW(tip, TTM_SETTIPBKCOLOR, Some(WPARAM(cr(C_POP).0 as usize)), None);
        SendMessageW(tip, TTM_SETTIPTEXTCOLOR, Some(WPARAM(cr(C_FG).0 as usize)), None);
        let m = 6 * GetDpiForWindow(hwnd) as i32 / 96;
        let margin = RECT { left: m, top: m / 2, right: m, bottom: m / 2 };
        SendMessageW(tip, TTM_SETMARGIN, None, Some(LPARAM(&margin as *const _ as isize)));
        for (i, (_, t)) in TIPS.iter().enumerate() {
            let ti = TTTOOLINFOW { lpszText: windows::core::PWSTR(t.0 as *mut _), ..tool_info(hwnd, i) };
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&ti as *const _ as isize)));
        }
        Ok(tip)
    }
}

fn colorref(c: Bgr) -> COLORREF {
    COLORREF(c[0] as u32 * 0x10000 + c[1] as u32 * 0x100 + c[2] as u32)
}

fn from_colorref(c: COLORREF) -> Bgr {
    [(c.0 >> 16) as u8, (c.0 >> 8) as u8, c.0 as u8]
}

fn cell(hwnd: HWND) -> Option<&'static RefCell<Editor>> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Editor>;
    // ウィンドウが生きている間（WM_NCDESTROY まで）は有効
    unsafe { p.as_ref() }
}

/// 編集画面の状態を少しの間だけ借りる。メッセージ ボックスなどを出している間は借りないこと
fn with<R>(hwnd: HWND, f: impl FnOnce(&mut Editor) -> R) -> Option<R> {
    cell(hwnd)?.try_borrow_mut().ok().map(|mut e| f(&mut e))
}

fn refresh(hwnd: HWND) {
    if let Some(t) = with(hwnd, |e| e.title()) {
        let t = wide(&t);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(t.as_ptr()));
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn message(hwnd: HWND, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), w!("screen-capture"), flags) }
}

/// 保存する。できたら true
fn save(hwnd: HWND) -> bool {
    let Some(r) = with(hwnd, |e| {
        let r = image::save_over(&e.doc.img, &e.path);
        if r.is_ok() {
            e.doc.mark_saved();
        }
        r.map_err(|err| format!("保存できない。\n{}\n{}", e.path.display(), err))
    }) else {
        return false;
    };
    refresh(hwnd);
    match r {
        Ok(()) => true,
        Err(m) => {
            message(hwnd, &m, MB_OK | MB_ICONWARNING);
            false
        }
    }
}

/// 「保存」のボタン: 保存して閉じる（2026-12-05、利用者）。Ctrl+S は保存だけ（2026-12-08、利用者）。保存できなければ閉じない
fn save_and_close(hwnd: HWND) {
    if save(hwnd) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 保存していない編集があれば、保存するかを聞く。先へ進んでよければ true
fn confirm_discard(hwnd: HWND) -> bool {
    let Some((dirty, name)) = with(hwnd, |e| (e.doc.dirty(), e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())) else {
        return true;
    };
    if !dirty {
        return true;
    }
    match message(hwnd, &format!("{} の編集を保存していない。保存する？", name), MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => save(hwnd),
        IDNO => true,
        _ => false,
    }
}

fn copy(hwnd: HWND) {
    let Some(dib) = with(hwnd, |e| dib24(&e.doc.img)) else { return };
    if let Err(err) = put_clipboard(hwnd, &dib) {
        message(hwnd, &format!("クリップボードにコピーできない。\n{}", err), MB_OK | MB_ICONWARNING);
    }
}

/// 「ドラッグ」を押したとき: そのまま動かしたら、いまの画像をファイルとしてドラッグする。
/// ドラッグしている間は、編集画面を隠す
fn drag_file_out(hwnd: HWND) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // 動かさずに放したら何もしない
        if !DragDetect(hwnd, p).as_bool() {
            return;
        }
    }
    let Some(copy) = with(hwnd, |e| drag_out::make_copy(&e.doc.img, &e.file_name())) else { return };
    let r = copy.map_err(|e| e.to_string()).and_then(|path| unsafe {
        // ドラッグしている間は、この窓には落とせないようにする
        DragAcceptFiles(hwnd, false);
        // 落とす先にかぶってじゃまになるので、ドラッグしている間は隠す
        let _ = ShowWindow(hwnd, SW_HIDE);
        let r = drag_out::run(hwnd, &path);
        DragAcceptFiles(hwnd, true);
        show_after_drag(hwnd, matches!(r, Ok(true)));
        r.map(|_| ()).map_err(|e| e.to_string())
    });
    set_hover(hwnd, None);
    if let Err(err) = r {
        message(hwnd, &format!("ドラッグで渡せない。\n{}", err), MB_OK | MB_ICONWARNING);
    }
}

/// ドラッグのあいだ隠していた編集画面を、また出す。
/// 渡せたときは、落とした先のウィンドウの後ろに、前面に出さずに出す（落とした先で、そのまま続きができるように）。
/// やめたときは、元どおり前面に出す
pub fn show_after_drag(hwnd: HWND, dropped: bool) {
    unsafe {
        if !dropped {
            let _ = ShowWindow(hwnd, SW_SHOW);
            win::bring_to_front(hwnd);
            return;
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let target = GetAncestor(WindowFromPoint(p), GA_ROOT);
        // 「常に手前」のウィンドウの後ろに入れると、こちらも「常に手前」になることがあるので、そのときは順番を変えない
        let behind = !target.is_invalid() && target != hwnd && GetWindowLongW(target, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0;
        if behind {
            let _ = SetWindowPos(hwnd, Some(target), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
    }
}

/// クリップボードに入れるビットマップ（CF_DIB）: 24 ビット、下の行から
pub fn dib24(img: &Image) -> Vec<u8> {
    let stride = ((img.w * 3 + 3) & !3) as usize;
    let hdr = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: img.w,
        biHeight: img.h,
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        biSizeImage: (stride * img.h as usize) as u32,
        ..Default::default()
    };
    let hdr_bytes = unsafe { std::slice::from_raw_parts(&hdr as *const _ as *const u8, std::mem::size_of::<BITMAPINFOHEADER>()) };
    let mut out = Vec::with_capacity(hdr_bytes.len() + stride * img.h as usize);
    out.extend_from_slice(hdr_bytes);
    for y in (0..img.h).rev() {
        let start = out.len();
        let row = &img.px[(y * img.w * 4) as usize..((y + 1) * img.w * 4) as usize];
        for p in row.chunks_exact(4) {
            out.extend_from_slice(&p[..3]);
        }
        out.resize(start + stride, 0);
    }
    out
}

fn put_clipboard(hwnd: HWND, data: &[u8]) -> windows::core::Result<()> {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    const CF_DIB: u32 = 8;
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = OpenClipboard(Some(hwnd)) {
            let _ = GlobalFree(Some(mem));
            return Err(e);
        }
        let _ = EmptyClipboard();
        let r = SetClipboardData(CF_DIB, Some(HANDLE(mem.0)));
        let _ = CloseClipboard();
        if r.is_err() {
            // 渡せなかったときだけ、自分で放す（渡せたらクリップボードのもの）
            let _ = GlobalFree(Some(mem));
        }
        r.map(|_| ())
    }
}

fn choose_color(hwnd: HWND) {
    let cur = COLOR.with(|c| c.get());
    let picked = CUSTOM.with(|custom| {
        let mut custom = custom.borrow_mut();
        let mut cc = CHOOSECOLORW {
            lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: hwnd,
            rgbResult: colorref(cur),
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_RGBINIT | CC_FULLOPEN,
            ..Default::default()
        };
        unsafe { ChooseColorW(&mut cc).as_bool() }.then(|| from_colorref(cc.rgbResult))
    });
    if let Some(c) = picked {
        COLOR.with(|x| x.set(c));
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn undo(hwnd: HWND) {
    if with(hwnd, |e| e.doc.undo()) == Some(true) {
        refresh(hwnd);
    }
}

fn press_button(hwnd: HWND, b: Btn) {
    match b {
        Btn::Tool(t) => {
            with(hwnd, |e| e.tool = t);
        }
        Btn::Color => {
            // 色の見本を閉じた直後（「色」を押して閉じたとき）は開き直さない
            let closed = POP_CLOSED.with(|c| c.get());
            if unsafe { GetTickCount64() }.saturating_sub(closed) > 250 {
                open_palette(hwnd);
            }
        }
        Btn::Undo => undo(hwnd),
        Btn::Copy => copy(hwnd),
        Btn::DragOut => drag_file_out(hwnd),
        Btn::Save => save_and_close(hwnd),
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// ドロップされたファイルを開く（最初の 1 つだけ）
fn drop_files(hwnd: HWND, hdrop: HDROP) {
    let path = unsafe {
        let n = DragQueryFileW(hdrop, 0, None);
        let mut buf = vec![0u16; n as usize + 1];
        DragQueryFileW(hdrop, 0, Some(&mut buf));
        DragFinish(hdrop);
        PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
    };
    // ほかの編集画面からドラッグした写しは開かない（開くと、保存が一時ファイルに行ってしまう）
    if drag_out::is_copy(&path) {
        return;
    }
    // 動画は、動画の編集画面で開く（この画像は、そのまま）
    if crate::app::is_video(&path) {
        crate::video_editor::open_or_report(&path, None);
        return;
    }
    win::bring_to_front(hwnd);
    if !confirm_discard(hwnd) {
        return;
    }
    match image::load_png(&path) {
        Ok(img) => {
            with(hwnd, |e| {
                e.doc = Doc::new(img);
                e.path = path;
                e.press = None;
            });
            refresh(hwnd);
        }
        Err(err) => {
            message(hwnd, &format!("開けない（PNG だけ開ける）。\n{}\n{}", path.display(), err), MB_OK | MB_ICONWARNING);
        }
    }
}

fn frame_metrics(hwnd: HWND) -> (i32, i32) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad)
    }
}

fn track_leave(hwnd: HWND, nonclient: bool) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if nonclient { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE },
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

fn set_hover(hwnd: HWND, h: Option<Hover>) {
    if with(hwnd, |e| std::mem::replace(&mut e.hover, h) != h) == Some(true) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn cap_hit(c: Cap) -> u32 {
    match c {
        Cap::Min => HTMINBUTTON,
        Cap::Max => HTMAXBUTTON,
        Cap::Close => HTCLOSE,
    }
}

fn hit_cap(ht: u32) -> Option<Cap> {
    match ht {
        HTMINBUTTON => Some(Cap::Min),
        HTMAXBUTTON => Some(Cap::Max),
        HTCLOSE => Some(Cap::Close),
        _ => None,
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<Editor>;
            if !p.is_null() {
                let e = Box::from_raw(p);
                for f in [e.borrow().font, e.borrow().font_small] {
                    let _ = DeleteObject(f.into());
                }
                OPEN.with(|o| o.set(o.get().saturating_sub(1)));
                // 編集画面だけで動いているとき、ループに数が変わったことを気づかせる
                let _ = PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0));
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        // タイトルの段を消して、道具の段をいちばん上に置く（左右と下の縁は残す）
        WM_NCCALCSIZE if wp.0 != 0 => {
            let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
            let top = params.rgrc[0].top;
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            params.rgrc[0].top = top;
            if IsZoomed(hwnd).as_bool() {
                // 最大化すると窓は画面の外へ縁の分はみ出すので、その分下げる
                params.rgrc[0].top += frame_metrics(hwnd).1;
            }
            r
        }
        WM_NCACTIVATE => DefWindowProcW(hwnd, msg, wp, LPARAM(-1)),
        WM_NCHITTEST => {
            let def = DefWindowProcW(hwnd, msg, wp, lp);
            if def.0 as u32 != HTCLIENT {
                return def;
            }
            let mut p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut p);
            let (_, fy) = frame_metrics(hwnd);
            let zoomed = IsZoomed(hwnd).as_bool();
            let ht = with(hwnd, |e| {
                let pt = (p.x, p.y);
                if !zoomed && p.y < fy {
                    let mut c = RECT::default();
                    let _ = GetClientRect(hwnd, &mut c);
                    return if p.x < fy * 2 {
                        HTTOPLEFT
                    } else if p.x >= c.right - fy * 2 {
                        HTTOPRIGHT
                    } else {
                        HTTOP
                    };
                }
                if p.y >= e.bar_h() {
                    return HTCLIENT;
                }
                if let Some(c) = e.cap_at(pt) {
                    return cap_hit(c);
                }
                if e.button_at(pt).is_some() {
                    return HTCLIENT;
                }
                HTCAPTION
            });
            LRESULT(ht.unwrap_or(HTCLIENT) as isize)
        }
        WM_NCMOUSEMOVE => {
            set_hover(hwnd, hit_cap(wp.0 as u32).map(Hover::Cap));
            track_leave(hwnd, true);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_NCMOUSELEAVE => {
            with(hwnd, |e| e.cap_down = None);
            if matches!(with(hwnd, |e| e.hover).flatten(), Some(Hover::Cap(_))) {
                set_hover(hwnd, None);
            }
            LRESULT(0)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if hit_cap(wp.0 as u32).is_some() => {
            with(hwnd, |e| e.cap_down = hit_cap(wp.0 as u32));
            LRESULT(0)
        }
        WM_NCLBUTTONUP if hit_cap(wp.0 as u32).is_some() => {
            let c = hit_cap(wp.0 as u32);
            let down = with(hwnd, |e| e.cap_down.take()).flatten();
            if down == c {
                match c {
                    Some(Cap::Min) => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    }
                    Some(Cap::Max) => {
                        let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                    }
                    Some(Cap::Close) => {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    None => {}
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            with(hwnd, |e| e.relayout(hwnd));
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            let r = &*(lp.0 as *const RECT);
            with(hwnd, |e| e.set_dpi(dpi));
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(hwnd, |e| e.relayout(hwnd));
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            if let Some((w, h)) = with(hwnd, |e| (e.min_client_w(), e.bar_h() + e.status_h() + e.scale(120))) {
                let (fx, fy) = frame_metrics(hwnd);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: w + fx * 2, y: h + fy };
            }
            LRESULT(0)
        }
        WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(hwnd, &mut p);
            let on_image = with(hwnd, |e| contains(&e.stage(hwnd), (p.x, p.y))).unwrap_or(false);
            SetCursor(LoadCursorW(None, if on_image { IDC_CROSS } else { IDC_ARROW }).ok());
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(c) = cell(hwnd) {
                if let Ok(e) = c.try_borrow() {
                    paint(hwnd, hdc, &e);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lparam_xy(lp);
            let btn = with(hwnd, |e| {
                if p.1 < e.bar_h() {
                    return e.button_at(p);
                }
                if contains(&e.stage(hwnd), p) {
                    e.press = Some(p);
                    e.drag_to = p;
                }
                None
            })
            .flatten();
            match btn {
                Some(b) => press_button(hwnd, b),
                None => {
                    if with(hwnd, |e| e.press.is_some()) == Some(true) {
                        SetCapture(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_xy(lp);
            let dragging = with(hwnd, |e| e.press.is_some().then(|| e.drag_to = p).is_some()) == Some(true);
            if dragging {
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else {
                let h = with(hwnd, |e| e.button_at(p)).flatten().map(Hover::Btn);
                set_hover(hwnd, h);
                track_leave(hwnd, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if matches!(with(hwnd, |e| e.hover).flatten(), Some(Hover::Btn(_))) {
                set_hover(hwnd, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = lparam_xy(lp);
            let changed = with(hwnd, |e| {
                e.drag_to = p;
                let r = e.drag_rect(hwnd);
                e.press = None;
                let Some(r) = r else { return false };
                let edit = match e.tool {
                    Tool::Fill => Edit::Fill(r, COLOR.with(|c| c.get())),
                    Tool::Mosaic => Edit::Mosaic(r),
                };
                e.doc.apply(edit)
            });
            // 放すのは、かけたあと。放すと WM_CAPTURECHANGED が来て、ドラッグをやめる処理が走るため
            let _ = ReleaseCapture();
            if changed.is_some() {
                refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_CAPTURECHANGED => {
            // ドラッグをやめる
            if with(hwnd, |e| e.press.take().is_some()) == Some(true) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if msg == WM_RBUTTONDOWN {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            match (ctrl, VIRTUAL_KEY(wp.0 as u16)) {
                (true, k) if k.0 == b'S' as u16 => {
                    save(hwnd);
                }
                (true, k) if k.0 == b'W' as u16 => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                (true, k) if k.0 == b'Z' as u16 => undo(hwnd),
                (true, k) if k.0 == b'C' as u16 => copy(hwnd),
                (false, VK_ESCAPE) => {
                    if with(hwnd, |e| e.press.is_some()) == Some(true) {
                        let _ = ReleaseCapture();
                    } else {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
            LRESULT(0)
        }
        WM_MORE_COLOR => {
            choose_color(hwnd);
            LRESULT(0)
        }
        WM_DROPFILES => {
            drop_files(hwnd, HDROP(wp.0 as *mut _));
            LRESULT(0)
        }
        WM_CLOSE => {
            if confirm_discard(hwnd) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn paint(hwnd: HWND, hdc: HDC, e: &Editor) {
    let mut c = RECT::default();
    let _ = GetClientRect(hwnd, &mut c);
    let (cw, ch) = (c.right.max(1), c.bottom.max(1));
    let f = |v: i32| v as f32;
    let u = |v: i32| e.scale(v);
    let uf = |v: f32| v * e.dpi as f32 / 96.0;
    // ちらつかないよう、裏で描いてから写す
    let back = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, cw, ch);
    let old_bmp = SelectObject(back, bmp.into());
    let bar = e.bar_h();
    let stage = e.stage(hwnd);
    fill(back, RECT { left: 0, top: 0, right: cw, bottom: bar }, cr(C_BAR));
    fill(back, RECT { left: 0, top: bar, right: cw, bottom: bar + 1 }, cr(C_LINE));
    fill(back, stage, cr(C_STAGE));
    fill(back, RECT { left: 0, top: stage.bottom, right: cw, bottom: stage.bottom + 1 }, cr(C_LINE));
    fill(back, RECT { left: 0, top: stage.bottom + 1, right: cw, bottom: ch }, cr(C_BAR));

    // 画像
    let img = &e.doc.img;
    let v = e.view(hwnd);
    let bmi = bitmap_info(img.w, img.h);
    SetStretchBltMode(back, if v.w == img.w { COLORONCOLOR } else { HALFTONE });
    let _ = SetBrushOrgEx(back, 0, 0, None);
    StretchDIBits(back, v.x, v.y, v.w, v.h, 0, 0, img.w, img.h, Some(img.px.as_ptr() as *const _), &bmi, DIB_RGB_COLORS, SRCCOPY);
    frame(back, RECT { left: v.x - 1, top: v.y - 1, right: v.x + v.w + 1, bottom: v.y + v.h + 1 }, 1, cr(C_IMG_BORDER));

    // ドラッグ中の四角: 内側に白、外側に黒の線（どんな色の上でも見えるように）
    if let Some(r) = e.drag_rect(hwnd) {
        let rc = to_client(v, img.w, img.h, r);
        let t = u(1).max(1);
        frame(back, inflate(rc, t), t, cr(0xffffff));
        frame(back, inflate(rc, 2 * t), t, cr(0));
    }

    let color = COLOR.with(|c| c.get());
    let zoomed = IsZoomed(hwnd).as_bool();
    let can_undo = e.doc.can_undo();
    {
        // 図形とアイコン（なめらかに）
        let g = G::new(back);
        let stroke = uf(1.6);
        g.icon(Icon::Image, f(u(10) + u(10)), f((bar - u(16)) / 2), f(u(16)), argb(C_MUTED), stroke);
        for &(b, r) in &e.lay.buttons {
            let hovered = e.hover == Some(Hover::Btn(b));
            let on = b == Btn::Tool(e.tool);
            let (x, y, w, h) = (f(r.left), f(r.top), f(r.right - r.left), f(r.bottom - r.top));
            let bg = match b {
                Btn::Save => Some(if hovered { C_SAVE_HOVER } else { C_SAVE }),
                _ if on => Some(C_ON),
                Btn::Color => Some(if hovered { C_ON } else { C_HOVER }),
                _ if hovered => Some(C_HOVER),
                _ => None,
            };
            if let Some(bg) = bg {
                g.fill_round(x, y, w, h, uf(6.0), argb(bg));
            }
            if on {
                g.fill_round(x + w / 2.0 - uf(8.0), y + h - uf(6.0), uf(16.0), uf(3.0), uf(1.5), argb(0xffffff));
            }
            let fg = if b == Btn::Undo && !can_undo { C_DISABLED } else { C_FG };
            let ix = x + f(u(10));
            let iy = |sz: i32| y + (h - f(u(sz))) / 2.0;
            match b {
                Btn::Tool(Tool::Fill) => g.icon(Icon::Fill, ix, iy(18), f(u(18)), argb(fg), stroke),
                Btn::Tool(Tool::Mosaic) => g.icon(Icon::Mosaic, ix, iy(18), f(u(18)), argb(fg), stroke),
                Btn::Undo => g.icon(Icon::Undo, ix, iy(18), f(u(18)), argb(fg), stroke),
                Btn::Copy => g.icon(Icon::Copy, ix, iy(18), f(u(18)), argb(fg), stroke),
                Btn::DragOut => g.icon(Icon::DragOut, ix, iy(18), f(u(18)), argb(fg), stroke),
                Btn::Save => g.icon(Icon::Save, x + f(u(14)), iy(16), f(u(16)), argb(0xffffff), uf(1.8)),
                Btn::Color => {
                    g.fill_round(ix, iy(16), f(u(16)), f(u(16)), uf(4.0), argb(bgr_rgb(color)));
                    g.stroke_round(ix + 0.5, iy(16) + 0.5, f(u(16)) - 1.0, f(u(16)) - 1.0, uf(4.0), 0x59808080, 1.0);
                    g.icon(Icon::Chevron, x + w - f(u(8)) - f(u(14)), iy(14), f(u(14)), argb(C_MUTED), uf(1.8));
                }
            }
        }
        for &dx in &e.lay.divs {
            g.fill_round(f(dx), f((bar - u(20)) / 2), f(u(1).max(1)), f(u(20)), 0.0, argb(C_DIV));
        }
        for &(cap, r) in &e.lay.caps {
            let hovered = e.hover == Some(Hover::Cap(cap));
            if hovered {
                g.fill_round(f(r.left), f(r.top), f(r.right - r.left), f(r.bottom - r.top), 0.0, argb(if cap == Cap::Close { C_CLOSE_HOVER } else { C_HOVER }));
            }
            let icon = match cap {
                Cap::Min => Icon::Min,
                Cap::Max if zoomed => Icon::Restore,
                Cap::Max => Icon::Max,
                Cap::Close => Icon::Close,
            };
            let sz = f(u(16));
            g.icon(icon, f(r.left) + (f(r.right - r.left) - sz) / 2.0, f(r.top) + (f(r.bottom - r.top) - sz) / 2.0, sz, argb(if hovered && cap == Cap::Close { 0xffffff } else { C_FG }), uf(1.0));
        }
        // 下の段: 倍率の虫めがね
        let sy = stage.bottom + 1;
        let zx = u(16) + text_w(back, e.font_small, &format!("{} × {} ピクセル", img.w, img.h)) + u(18);
        g.icon(Icon::Zoom, f(zx), f(sy + (ch - sy - u(13)) / 2), f(u(13)), argb(C_MUTED), uf(1.8));
    }

    // 文字
    SetBkMode(back, TRANSPARENT);
    for &(b, r) in &e.lay.buttons {
        let label = match b {
            Btn::Tool(Tool::Fill) => "塗りつぶし",
            Btn::Tool(Tool::Mosaic) => "モザイク",
            _ => continue, // ほかはアイコンだけ（説明は TIPS）
        };
        text(back, e.font, C_FG, label, RECT { left: r.left + u(10) + u(18) + u(8), ..r }, DT_LEFT);
    }
    let name = format!("{}{}", if e.doc.dirty() { "● " } else { "" }, e.file_name());
    text(back, e.font_small, C_MUTED, &name, e.lay.name, DT_CENTER | DT_END_ELLIPSIS);
    let sy = stage.bottom + 1;
    let srow = RECT { left: u(16), top: sy, right: cw - u(16), bottom: ch };
    let size = format!("{} × {} ピクセル", img.w, img.h);
    text(back, e.font_small, C_MUTED, &size, srow, DT_LEFT);
    let zx = u(16) + text_w(back, e.font_small, &size) + u(18) + u(13) + u(5);
    let pct = ((v.w as i64 * 100 + img.w as i64 / 2) / img.w as i64).max(1);
    text(back, e.font_small, C_MUTED, &format!("{}%", pct), RECT { left: zx, ..srow }, DT_LEFT);
    let hint = match e.tool {
        Tool::Mosaic => "ドラッグでモザイクをかける · Ctrl+Z で元に戻す",
        Tool::Fill => "ドラッグで塗りつぶす · Ctrl+Z で元に戻す",
    };
    text(back, e.font_small, C_MUTED, hint, srow, DT_RIGHT);

    let _ = BitBlt(hdc, 0, 0, cw, ch, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

// ---------------- 色の見本（「色」を押すと開く） ----------------

struct Palette {
    owner: HWND,
    dpi: u32,
    font: HFONT,
    font_small: HFONT,
    /// 0..7 は見本、7 は「ほかの色」
    hover: Option<usize>,
}

const POP_PAD: i32 = 12;
const POP_SW: i32 = 24;
const POP_GAP: i32 = 6;

impl Palette {
    fn u(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn size(&self) -> (i32, i32) {
        let w = self.u(POP_PAD) * 2 + self.u(POP_SW) * 7 + self.u(POP_GAP) * 6;
        (w, self.u(POP_PAD) + self.u(16) + self.u(10) + self.u(POP_SW) + self.u(12) + self.u(32) + self.u(POP_PAD))
    }

    fn swatch(&self, i: usize) -> RECT {
        let x = self.u(POP_PAD) + i as i32 * (self.u(POP_SW) + self.u(POP_GAP));
        let y = self.u(POP_PAD) + self.u(16) + self.u(10);
        RECT { left: x, top: y, right: x + self.u(POP_SW), bottom: y + self.u(POP_SW) }
    }

    fn more(&self) -> RECT {
        let (w, h) = self.size();
        RECT { left: self.u(POP_PAD), top: h - self.u(POP_PAD) - self.u(32), right: w - self.u(POP_PAD), bottom: h - self.u(POP_PAD) }
    }

    fn at(&self, p: (i32, i32)) -> Option<usize> {
        (0..7).find(|&i| contains(&inflate(self.swatch(i), self.u(3)), p)).or_else(|| contains(&self.more(), p).then_some(7))
    }
}

fn pop_cell(hwnd: HWND) -> Option<&'static RefCell<Palette>> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Palette>;
    unsafe { p.as_ref() }
}

fn with_pop<R>(hwnd: HWND, f: impl FnOnce(&mut Palette) -> R) -> Option<R> {
    pop_cell(hwnd)?.try_borrow_mut().ok().map(|mut p| f(&mut p))
}

fn open_palette(owner: HWND) {
    let Some(r) = with(owner, |e| e.button_rect(Btn::Color)).flatten() else { return };
    unsafe {
        let dpi = GetDpiForWindow(owner);
        let pal = Palette { owner, dpi, font: make_font(13 * dpi as i32 / 96, FW_NORMAL.0 as i32), font_small: make_font(12 * dpi as i32 / 96, FW_NORMAL.0 as i32), hover: None };
        let (w, h) = pal.size();
        let mut p = POINT { x: r.left, y: r.bottom + pal.u(6) };
        let _ = ClientToScreen(owner, &mut p);
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, POP_CLASS, w!(""), WS_POPUP, p.x, p.y, w, h, Some(owner), None, GetModuleHandleW(None).ok().map(|m| m.into()), None) else {
            return;
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(RefCell::new(pal))) as isize);
        win::dark_popup(hwnd, cr(C_POP_LINE));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn close_palette(hwnd: HWND) {
    POP_CLOSED.with(|c| c.set(unsafe { GetTickCount64() }));
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn pop_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<Palette>;
            if !p.is_null() {
                let pal = Box::from_raw(p);
                let _ = DeleteObject(pal.borrow().font.into());
                let _ = DeleteObject(pal.borrow().font_small.into());
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE => {
            close_palette(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            close_palette(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let p = lparam_xy(lp);
            if with_pop(hwnd, |s| {
                let h = s.at(p);
                std::mem::replace(&mut s.hover, h) != h
            }) == Some(true) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            track_leave(hwnd, false);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_pop(hwnd, |s| s.hover = None);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let p = lparam_xy(lp);
            if let Some((hit, owner)) = with_pop(hwnd, |s| (s.at(p), s.owner)) {
                match hit {
                    Some(7) => {
                        let _ = PostMessageW(Some(owner), WM_MORE_COLOR, WPARAM(0), LPARAM(0));
                        close_palette(hwnd);
                    }
                    Some(i) => {
                        COLOR.with(|c| c.set(PALETTE[i]));
                        let _ = InvalidateRect(Some(owner), None, false);
                        close_palette(hwnd);
                    }
                    None => {}
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(c) = pop_cell(hwnd) {
                if let Ok(s) = c.try_borrow() {
                    paint_palette(hwnd, hdc, &s);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn paint_palette(hwnd: HWND, hdc: HDC, s: &Palette) {
    let mut c = RECT::default();
    let _ = GetClientRect(hwnd, &mut c);
    let (cw, ch) = (c.right.max(1), c.bottom.max(1));
    let back = CreateCompatibleDC(Some(hdc));
    let bmp = CreateCompatibleBitmap(hdc, cw, ch);
    let old_bmp = SelectObject(back, bmp.into());
    fill(back, c, cr(C_POP));
    let f = |v: i32| v as f32;
    let uf = |v: f32| v * s.dpi as f32 / 96.0;
    let color = COLOR.with(|c| c.get());
    let more = s.more();
    {
        let g = G::new(back);
        for (i, sw) in PALETTE.iter().enumerate() {
            let r = s.swatch(i);
            let (x, y, w, h) = (f(r.left), f(r.top), f(r.right - r.left), f(r.bottom - r.top));
            if *sw == color {
                g.stroke_round(x - uf(3.0), y - uf(3.0), w + uf(6.0), h + uf(6.0), uf(8.0), argb(0xffffff), uf(2.0));
            } else if s.hover == Some(i) {
                g.stroke_round(x - uf(3.0), y - uf(3.0), w + uf(6.0), h + uf(6.0), uf(8.0), argb(0x6a6a6a), uf(2.0));
            }
            g.fill_round(x, y, w, h, uf(6.0), argb(bgr_rgb(*sw)));
            g.stroke_round(x + 0.5, y + 0.5, w - 1.0, h - 1.0, uf(6.0), 0x59808080, 1.0);
        }
        let (x, y, w, h) = (f(more.left), f(more.top), f(more.right - more.left), f(more.bottom - more.top));
        if s.hover == Some(7) {
            g.fill_round(x, y, w, h, uf(6.0), argb(0x262626));
        }
        g.stroke_round(x + 0.5, y + 0.5, w - 1.0, h - 1.0, uf(6.0), argb(C_POP_LINE), 1.0);
        let tw = text_w(back, s.font, "ほかの色");
        let ix = (more.left + more.right - tw - s.u(14) - s.u(6)) / 2;
        g.icon(Icon::Plus, f(ix), f((more.top + more.bottom - s.u(14)) / 2), f(s.u(14)), argb(C_FG), uf(2.0));
    }
    SetBkMode(back, TRANSPARENT);
    text(back, s.font_small, 0x9a9aa0, "色", RECT { left: s.u(POP_PAD), top: s.u(POP_PAD), right: cw, bottom: s.u(POP_PAD) + s.u(16) }, DT_LEFT);
    let tw = text_w(back, s.font, "ほかの色");
    let ix = (more.left + more.right - tw - s.u(14) - s.u(6)) / 2 + s.u(14) + s.u(6);
    text(back, s.font, C_FG, "ほかの色", RECT { left: ix, top: more.top, right: more.right, bottom: more.bottom }, DT_LEFT);
    let _ = BitBlt(hdc, 0, 0, cw, ch, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

pub fn register_class() {
    win::register_class(CLASS, Some(proc_));
    unsafe {
        let wc = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(pop_proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: POP_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

/// いま開いている編集画面の数
pub fn open_count() -> usize {
    OPEN.with(|o| o.get())
}

/// 画像を編集画面で開く。near は、ウィンドウを出すモニターを決める点（なければカーソルの位置）
pub fn open(path: &Path, near: Option<POINT>) -> Result<HWND, String> {
    let img = image::load_png(path).map_err(|e| format!("開けない（PNG だけ開ける）。\n{}\n{}", path.display(), e))?;
    unsafe {
        let pt = near.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dpi, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dy);

        let mut ed = Editor {
            path: path.to_path_buf(),
            doc: Doc::new(img),
            tool: Tool::Mosaic,
            dpi,
            font: HFONT::default(),
            font_small: HFONT::default(),
            tip: HWND::default(),
            lay: Layout::default(),
            hover: None,
            cap_down: None,
            press: None,
            drag_to: (0, 0),
        };
        ed.set_dpi(dpi);

        // 画像が等倍で入る大きさ。ただし作業領域の 9 割まで
        let work = mi.rcWork;
        let (ww, wh) = ((work.right - work.left) * 9 / 10, (work.bottom - work.top) * 9 / 10);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        let (fx, fy) = (GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad);
        let m = ed.scale(MARGIN);
        let cw = (ed.doc.img.w + m * 2).max(ed.scale(760));
        let chh = ed.doc.img.h + m * 2 + ed.bar_h() + ed.status_h() + 2;
        let (w, h) = ((cw + fx * 2).min(ww), (chh + fy).min(wh));
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);

        let title = wide(&ed.title());
        let hwnd = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(GetModuleHandleW(None).map_err(|e| e.to_string())?.into()),
            None,
        )
        .map_err(|e| format!("編集画面を出せない。\n{}", e))?;
        // 状態は、ここから WM_NCDESTROY まで、ウィンドウが持つ（それまでのメッセージは状態なしで流す）
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(RefCell::new(ed))) as isize);
        OPEN.with(|o| o.set(o.get() + 1));
        win::dark_frame(hwnd);
        // タイトルの段を消したので、窓の枠を計算し直させる
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        // 説明の窓を作れなくても、編集はできる
        let tip = create_tips(hwnd).unwrap_or_default();
        with(hwnd, |e| {
            e.tip = tip;
            e.relayout(hwnd);
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        win::bring_to_front(hwnd);
        let _ = UpdateWindow(hwnd);
        Ok(hwnd)
    }
}

/// 開く。開けなければメッセージ ボックスで知らせる
pub fn open_or_report(path: &Path, near: Option<POINT>) {
    if let Err(m) = open(path, near) {
        let t = wide(&m);
        unsafe {
            MessageBoxW(None, PCWSTR(t.as_ptr()), w!("screen-capture"), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
        }
    }
}

/// 試験用: 画像を表示している四角（スクリーンの座標）と画像の大きさ
pub fn view_on_screen(hwnd: HWND) -> Option<(RECT, i32, i32)> {
    let (v, iw, ih) = with(hwnd, |e| (e.view(hwnd), e.doc.img.w, e.doc.img.h))?;
    let mut p = POINT { x: v.x, y: v.y };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    Some((RECT { left: p.x, top: p.y, right: p.x + v.w, bottom: p.y + v.h }, iw, ih))
}

/// 試験用: 「ドラッグ」のボタンの真ん中（スクリーンの座標）
pub fn drag_button_on_screen(hwnd: HWND) -> Option<(i32, i32)> {
    let r = with(hwnd, |e| e.button_rect(Btn::DragOut)).flatten()?;
    let mut p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    Some((p.x, p.y))
}

/// 試験用: 道具と色を選ぶ
pub fn set_tool(hwnd: HWND, t: Tool, c: Bgr) {
    with(hwnd, |e| e.tool = t);
    COLOR.with(|x| x.set(c));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn fits_at_full_size_when_there_is_room() {
        let v = fit(300, 200, rc(0, 40, 500, 440));
        assert_eq!(v, View { x: 100, y: 140, w: 300, h: 200 });
        // 等倍なら、クライアントの 1 ピクセル = 画像の 1 ピクセル
        assert_eq!(to_image(v, 300, 200, (100, 140)), (0, 0));
        assert_eq!(to_image(v, 300, 200, (399, 339)), (299, 199));
        assert_eq!(to_image(v, 300, 200, (50, 500)), (0, 199)); // 外は端に寄せる
        assert_eq!(to_client(v, 300, 200, rc(10, 20, 30, 40)), rc(110, 160, 130, 180));
    }

    #[test]
    fn shrinks_keeping_the_aspect() {
        // 1000x500 を 500x500 に: 幅で決まって 500x250
        let v = fit(1000, 500, rc(0, 0, 500, 500));
        assert_eq!(v, View { x: 0, y: 125, w: 500, h: 250 });
        assert_eq!(to_image(v, 1000, 500, (0, 125)), (0, 0));
        assert_eq!(to_image(v, 1000, 500, (1, 125)), (2, 0));
        assert_eq!(to_image(v, 1000, 500, (499, 374)), (998, 498));
        // 画像の 3 ピクセル幅は、画面で 1.5 → 2 ピクセルを覆う
        assert_eq!(to_client(v, 1000, 500, rc(1, 0, 4, 2)), rc(0, 125, 2, 126));
        // 高さで決まる場合
        let v = fit(400, 800, rc(0, 0, 600, 400));
        assert_eq!(v, View { x: 200, y: 0, w: 200, h: 400 });
    }

    #[test]
    fn clipboard_dib_is_bottom_up_and_padded() {
        // 2x2: 上の行 (1,2,3) (4,5,6)、下の行 (7,8,9) (10,11,12)（B, G, R）
        let img = Image::new(2, 2, vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
        let d = dib24(&img);
        let h = std::mem::size_of::<BITMAPINFOHEADER>();
        assert_eq!(d.len(), h + 16); // 1 行 6 バイト → 8 バイトにそろえる
        assert_eq!(&d[h..h + 8], &[7, 8, 9, 10, 11, 12, 0, 0]);
        assert_eq!(&d[h + 8..h + 16], &[1, 2, 3, 4, 5, 6, 0, 0]);
    }

    #[test]
    fn colorref_round_trip() {
        assert_eq!(colorref([0x11, 0x22, 0x33]), COLORREF(0x00112233));
        assert_eq!(from_colorref(COLORREF(0x00112233)), [0x11, 0x22, 0x33]);
    }
}
