//! 動画の編集画面: 動画 1 つにつき 1 つのウィンドウ。見た目は画像の編集画面（editor.rs）と同じ黒。
//! できるのは、再生して見ること、音を消すこと、保存、ドラッグでファイルを渡すこと。絵を変える編集は無い。
//!
//! - いちばん上: タイトルと道具の段（「音を消す」のスイッチ、「ドラッグ」、ファイル名、保存、最小化・最大化・閉じる）
//! - 真ん中: 動画（Media Foundation の Media Engine が、子ウィンドウに描く）
//! - 下: 再生の段（再生と一時停止、時間、位置のバー）
//!
//! 「音を消す」を入れると、再生の音が消える。保存すると、音のトラックを取り除いた MP4 に入れ替える
//! （絵は圧縮し直さない）。保存するまでは、ファイルを変えない。
//! 常駐と同じスレッドで動く。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use windows::core::{implement, w, Interface, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::draw::{Icon, G};
use crate::editor::{self, fit, View};
use crate::recorder::clock;
use crate::theme::*;
use crate::win::{self, wide};
use crate::{app, drag_out, mp4};

const CLASS: PCWSTR = w!("ScreenCaptureVideoEditor");
/// 動画を描く子ウィンドウ
const VIEW_CLASS: PCWSTR = w!("ScreenCaptureVideoView");
/// 再生の部品からの知らせ（wParam に、何が起きたか）
const WM_ENGINE: u32 = WM_APP + 20;
/// 動画の上をクリックした（子ウィンドウから）
const WM_VIEW_CLICK: u32 = WM_APP + 21;
/// 再生の位置の表示を書き直す
const TIMER_TICK: usize = 1;

// 大きさ（96 dpi のとき。拡大率に合わせて広げる）
const BAR: i32 = 52;
const CONTROLS: i32 = 48;
const CAP_W: i32 = 46;
const MARGIN: i32 = 16;

/// 押せるもの
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Btn {
    /// 「音を消す」のスイッチ
    Mute,
    /// ここからほかのアプリへドラッグして、動画をファイルで渡す
    DragOut,
    Save,
    /// 再生と一時停止
    Play,
}

/// カーソルを乗せると出る説明
const TIPS: [(Btn, PCWSTR); 4] = [
    (Btn::Mute, w!("音を消す。保存すると、動画から音が無くなる（保存するまでは、切れば元に戻る）")),
    (Btn::DragOut, w!("ここからブラウザなどへドラッグして、動画をファイルで渡す")),
    (Btn::Save, w!("上書き保存して閉じる（Ctrl+S は保存だけ）")),
    (Btn::Play, w!("再生・一時停止（Space）")),
];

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
    Seek,
}

thread_local! {
    static OPEN: Cell<usize> = const { Cell::new(0) };
}

/// 再生の部品からの知らせを、ウィンドウのスレッドに渡す
#[implement(IMFMediaEngineNotify)]
struct Notify {
    hwnd: isize,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows::core::Result<()> {
        // 別のスレッドから呼ばれる
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_ENGINE, WPARAM(event as usize), LPARAM(param1 as isize));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Layout {
    buttons: Vec<(Btn, RECT)>,
    /// 「音を消す」のスイッチそのもの（ボタンの中）
    switch: RECT,
    name: RECT,
    caps: Vec<(Cap, RECT)>,
    left_end: i32,
    /// 時間の文字
    time: RECT,
    /// 位置のバー（押せる範囲）
    seek: RECT,
    /// 動画の大きさの文字
    info: RECT,
}

struct VideoEditor {
    path: PathBuf,
    /// 動画の大きさ
    w: i32,
    h: i32,
    /// ファイルに音のトラックがあるか
    has_audio: bool,
    /// 「音を消す」が入っている
    mute: bool,
    engine: Option<IMFMediaEngine>,
    /// 動画を描く子ウィンドウ
    view: HWND,
    /// 長さ（秒）。まだわからなければ 0
    duration: f64,
    /// 位置のバーをドラッグしている。値は、いま指している位置（秒）
    seeking: Option<f64>,
    /// ドラッグを始めたとき、再生していた
    resume: bool,
    /// 位置を変えている途中に、次に行く位置
    pending_seek: Option<f64>,
    /// 読み込んだら、ここへ行く（保存のあとの読み直し）
    start_at: Option<f64>,
    /// 再生できないときの説明
    error: Option<String>,
    /// 最後に描いた時間の文字（変わったときだけ描き直す）
    shown: String,
    dpi: u32,
    font: HFONT,
    font_small: HFONT,
    tip: HWND,
    lay: Layout,
    hover: Option<Hover>,
    cap_down: Option<Cap>,
    // Media Foundation を使っている間、持っておく。engine より後に放す
    _mf: mp4::Session,
}

impl VideoEditor {
    fn scale(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn bar_h(&self) -> i32 {
        self.scale(BAR)
    }

    fn controls_h(&self) -> i32 {
        self.scale(CONTROLS)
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

    /// 動画を置く場所（クライアントの座標）
    fn stage(&self, hwnd: HWND) -> RECT {
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut c);
        }
        RECT { left: c.left, top: self.bar_h() + 1, right: c.right, bottom: (c.bottom - self.controls_h() - 1).max(self.bar_h() + 2) }
    }

    /// 動画を表示する四角。入りきるなら等倍、入らなければ縦横の比を保って縮める
    fn view_rect(&self, hwnd: HWND) -> View {
        let s = self.stage(hwnd);
        let m = self.scale(MARGIN);
        fit(self.w, self.h, RECT { left: s.left + m, top: s.top + m, right: s.right - m, bottom: s.bottom - m })
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// 保存していない変更があるか（音を消すが入っていて、まだ音がある）
    fn dirty(&self) -> bool {
        self.mute && self.has_audio
    }

    fn title(&self) -> String {
        format!("{}{} - screen-capture", if self.dirty() { "*" } else { "" }, self.file_name())
    }

    fn playing(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| unsafe { !e.IsPaused().as_bool() && !e.IsEnded().as_bool() })
    }

    /// いまの位置（秒）。位置のバーをドラッグしている間は、指している位置
    fn position(&self) -> f64 {
        self.seeking.or(self.pending_seek).unwrap_or_else(|| self.engine.as_ref().map(|e| unsafe { e.GetCurrentTime() }).unwrap_or(0.0))
    }

    fn time_text(&self) -> String {
        format!("{} / {}", clock(self.position().max(0.0) as u64), clock(self.duration.max(0.0) as u64))
    }

    /// 位置のバーの線（押せる範囲の中の、細い線）
    fn seek_track(&self) -> RECT {
        let s = self.lay.seek;
        let (pad, t) = (self.scale(8), self.scale(4).max(2));
        let y = (s.top + s.bottom - t) / 2;
        RECT { left: s.left + pad, top: y, right: (s.right - pad).max(s.left + pad + 1), bottom: y + t }
    }

    /// 位置のバーの上の x（クライアントの座標）→ 位置（秒）
    fn seek_time(&self, x: i32) -> f64 {
        let t = self.seek_track();
        time_at(x, t.left, t.right, self.duration)
    }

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
        // 「音を消す」: 文字とスイッチ
        let label_w = text_w(hdc, self.font, "音を消す");
        let mute = RECT { left: x, top, right: x + u(10) + label_w + u(10) + u(40) + u(10), bottom: top + bh };
        let sw_top = (mute.top + mute.bottom - u(22)) / 2;
        lay.switch = RECT { left: mute.right - u(10) - u(40), top: sw_top, right: mute.right - u(10), bottom: sw_top + u(22) };
        lay.buttons.push((Btn::Mute, mute));
        x = mute.right + u(8);
        lay.buttons.push((Btn::DragOut, RECT { left: x, top, right: x + u(38), bottom: top + bh }));
        x += u(38) + u(2);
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
        // 下の段: 再生、時間、位置のバー、大きさ
        let cy = self.stage(hwnd).bottom + 1;
        let ch = (c.bottom - cy).max(1);
        let pt = cy + (ch - u(36)) / 2;
        lay.buttons.push((Btn::Play, RECT { left: u(10), top: pt, right: u(10) + u(36), bottom: pt + u(36) }));
        // 時間の幅は、いちばん長いとき（数字はどれも同じ幅とは限らないので、少し余らせる）
        let d = clock(self.duration.max(0.0) as u64);
        let tw = text_w(hdc, self.font_small, &format!("{0} / {0}", d.replace(|c: char| c.is_ascii_digit(), "0"))) + u(8);
        lay.time = RECT { left: u(10) + u(36) + u(8), top: cy, right: u(10) + u(36) + u(8) + tw, bottom: c.bottom };
        let iw = text_w(hdc, self.font_small, &format!("{} × {} ピクセル", self.w, self.h));
        lay.info = RECT { left: (c.right - u(16) - iw).max(lay.time.right), top: cy, right: c.right - u(16), bottom: c.bottom };
        lay.seek = RECT { left: lay.time.right + u(4), top: cy, right: (lay.info.left - u(12)).max(lay.time.right + u(4) + 1), bottom: c.bottom };
        unsafe {
            ReleaseDC(Some(hwnd), hdc);
        }
        self.lay = lay;
        self.place_tips(hwnd);
        self.place_view(hwnd);
    }

    /// 動画を描く子ウィンドウを、表示する四角に合わせる
    fn place_view(&self, hwnd: HWND) {
        if self.view.is_invalid() {
            return;
        }
        let v = self.view_rect(hwnd);
        unsafe {
            let _ = SetWindowPos(self.view, None, v.x, v.y, v.w, v.h, SWP_NOZORDER | SWP_NOACTIVATE);
            // 再生の部品に、描く大きさが変わったことを知らせる
            if let Some(ex) = self.engine.as_ref().and_then(|e| e.cast::<IMFMediaEngineEx>().ok()) {
                let dst = RECT { left: 0, top: 0, right: v.w, bottom: v.h };
                let _ = ex.UpdateVideoStream(None, Some(&dst), None);
            }
        }
    }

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

    fn min_client_w(&self) -> i32 {
        let save = self.button_rect(Btn::Save).map(|r| r.right - r.left).unwrap_or(0);
        self.lay.left_end + self.scale(60) + save + self.scale(8) + self.scale(CAP_W) * 3
    }

    /// 再生の部品を閉じて、ファイルを放す
    fn close_engine(&mut self) {
        if let Some(e) = self.engine.take() {
            unsafe {
                let _ = e.Shutdown();
            }
        }
        self.pending_seek = None;
        self.seeking = None;
    }

    /// 再生の部品を作って、いまのファイルを読み込ませる
    fn open_engine(&mut self, hwnd: HWND) -> Result<(), String> {
        self.close_engine();
        self.error = None;
        let r = unsafe {
            (|| -> windows::core::Result<IMFMediaEngine> {
                let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL)?;
                let attrs = mp4::attributes()?;
                let notify: IMFMediaEngineNotify = Notify { hwnd: hwnd.0 as isize }.into();
                attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
                attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, self.view.0 as u64)?;
                let engine = factory.CreateInstance(0, &attrs)?;
                // 再生しなくても、最初のコマを出す
                engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
                engine.SetMuted(self.mute)?;
                engine.SetSource(&BSTR::from(self.path.to_string_lossy().as_ref()))?;
                engine.Load()?;
                Ok(engine)
            })()
        };
        match r {
            Ok(e) => {
                self.engine = Some(e);
                Ok(())
            }
            Err(e) => {
                let m = format!("再生できない（{}）", e.message());
                self.error = Some(m.clone());
                Err(m)
            }
        }
    }

    /// 位置を変える。前の移動がまだ終わっていなければ、終わってから行く
    fn seek(&mut self, t: f64) {
        let Some(e) = &self.engine else { return };
        let t = t.clamp(0.0, self.duration.max(0.0));
        unsafe {
            if e.IsSeeking().as_bool() {
                self.pending_seek = Some(t);
            } else {
                self.pending_seek = None;
                let _ = e.SetCurrentTime(t);
            }
        }
    }

    fn toggle_play(&mut self) {
        let Some(e) = &self.engine else { return };
        unsafe {
            if self.playing() {
                let _ = e.Pause();
            } else {
                // 終わりまで行っていたら、頭から
                if e.IsEnded().as_bool() || (self.duration > 0.0 && e.GetCurrentTime() >= self.duration - 0.05) {
                    let _ = e.SetCurrentTime(0.0);
                }
                let _ = e.Play();
            }
        }
    }
}

/// 位置のバーの線（left から right）の上の x → 位置（秒）。線の外は、端に寄せる
pub fn time_at(x: i32, left: i32, right: i32, duration: f64) -> f64 {
    if right <= left || duration <= 0.0 {
        return 0.0;
    }
    ((x - left) as f64 / (right - left) as f64).clamp(0.0, 1.0) * duration
}

/// 位置（秒）→ 位置のバーの線の上の x
pub fn x_at(t: f64, left: i32, right: i32, duration: f64) -> i32 {
    if duration <= 0.0 {
        return left;
    }
    left + ((t / duration).clamp(0.0, 1.0) * (right - left) as f64).round() as i32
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

fn create_tips(hwnd: HWND) -> windows::core::Result<HWND> {
    unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        let style = WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX);
        let tip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, None, style, 0, 0, 0, 0, Some(hwnd), None, None, None)?;
        SendMessageW(tip, TTM_SETTIPBKCOLOR, Some(WPARAM(cr(C_POP).0 as usize)), None);
        SendMessageW(tip, TTM_SETTIPTEXTCOLOR, Some(WPARAM(cr(C_FG).0 as usize)), None);
        let dpi = GetDpiForWindow(hwnd) as i32;
        let m = 6 * dpi / 96;
        let margin = RECT { left: m, top: m / 2, right: m, bottom: m / 2 };
        SendMessageW(tip, TTM_SETMARGIN, None, Some(LPARAM(&margin as *const _ as isize)));
        // 長い説明は折り返す
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM((360 * dpi / 96) as isize)));
        for (i, (_, t)) in TIPS.iter().enumerate() {
            let ti = TTTOOLINFOW { lpszText: windows::core::PWSTR(t.0 as *mut _), ..tool_info(hwnd, i) };
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&ti as *const _ as isize)));
        }
        Ok(tip)
    }
}

fn cell(hwnd: HWND) -> Option<&'static RefCell<VideoEditor>> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<VideoEditor>;
    // ウィンドウが生きている間（WM_NCDESTROY まで）は有効
    unsafe { p.as_ref() }
}

/// 状態を少しの間だけ借りる。メッセージ ボックスなどを出している間は借りないこと
fn with<R>(hwnd: HWND, f: impl FnOnce(&mut VideoEditor) -> R) -> Option<R> {
    cell(hwnd)?.try_borrow_mut().ok().map(|mut e| f(&mut e))
}

fn redraw(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn refresh(hwnd: HWND) {
    if let Some(t) = with(hwnd, |e| e.title()) {
        let t = wide(&t);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(t.as_ptr()));
        }
        redraw(hwnd);
    }
}

fn message(hwnd: HWND, text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), w!("screen-capture"), flags) }
}

/// 時間のかかる処理の間、砂時計を出す
fn busy<R>(f: impl FnOnce() -> R) -> R {
    unsafe {
        let old = SetCursor(LoadCursorW(None, IDC_WAIT).ok());
        let r = f();
        SetCursor(Some(old));
        r
    }
}

/// 同じフォルダーに作る、書きかけのファイルの名前（できてから、元のファイルと入れ替える）
pub fn temp_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{}.{}.tmp", name, std::process::id()))
}

/// 音のトラックを取り除いた MP4 で、path を入れ替える。失敗したら、元のファイルは変わらない
pub fn remove_audio(path: &Path) -> Result<(), String> {
    let tmp = temp_path(path);
    let r = mp4::strip_audio(path, &tmp).map_err(|e| e.message()).and_then(|_| std::fs::rename(&tmp, path).map_err(|e| e.to_string()));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// 保存する。できたら true。「音を消す」が入っていなければ、することは無い
fn save(hwnd: HWND) -> bool {
    let Some((dirty, path)) = with(hwnd, |e| (e.dirty(), e.path.clone())) else { return false };
    if !dirty {
        return true;
    }
    // ファイルを入れ替えるので、再生の部品にファイルを放させる。終わったら、同じ位置で開き直す
    let at = with(hwnd, |e| {
        let t = e.position();
        e.close_engine();
        t
    })
    .unwrap_or(0.0);
    let r = busy(|| remove_audio(&path));
    with(hwnd, |e| {
        if r.is_ok() {
            e.has_audio = false;
            e.mute = false;
        }
        e.start_at = Some(at);
        let _ = e.open_engine(hwnd);
    });
    refresh(hwnd);
    match r {
        Ok(()) => true,
        Err(m) => {
            message(hwnd, &format!("保存できない。元のファイルは変わっていない。\n{}\n{}", path.display(), m), MB_OK | MB_ICONWARNING);
            false
        }
    }
}

fn save_and_close(hwnd: HWND) {
    if save(hwnd) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 保存していない変更があれば、保存するかを聞く。先へ進んでよければ true
fn confirm_discard(hwnd: HWND) -> bool {
    let Some((dirty, name)) = with(hwnd, |e| (e.dirty(), e.file_name())) else { return true };
    if !dirty {
        return true;
    }
    match message(hwnd, &format!("{} の音を消したのを、保存していない。保存する？", name), MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => save(hwnd),
        IDNO => true,
        _ => false,
    }
}

/// いまの状態の写しを作る（「音を消す」が入っていれば、音の無い写し）。元のファイルは変えない
fn make_copy(path: &Path, name: &str, without_audio: bool) -> Result<PathBuf, String> {
    let copy = drag_out::copy_path(name).map_err(|e| e.to_string())?;
    if without_audio {
        mp4::strip_audio(path, &copy).map_err(|e| e.message())?;
    } else {
        std::fs::copy(path, &copy).map_err(|e| e.to_string())?;
    }
    Ok(copy)
}

/// 「ドラッグ」を押したとき: そのまま動かしたら、いまの動画をファイルとしてドラッグする。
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
    let Some((path, name, dirty)) = with(hwnd, |e| (e.path.clone(), e.file_name(), e.dirty())) else { return };
    // 隠している間は、再生を止める
    with(hwnd, |e| {
        if let Some(en) = &e.engine {
            unsafe {
                let _ = en.Pause();
            }
        }
    });
    let r = busy(|| make_copy(&path, &name, dirty)).and_then(|copy| unsafe {
        // ドラッグしている間は、この窓には落とせないようにする
        DragAcceptFiles(hwnd, false);
        // 落とす先にかぶってじゃまになるので、ドラッグしている間は隠す
        let _ = ShowWindow(hwnd, SW_HIDE);
        let r = drag_out::run(hwnd, &copy);
        DragAcceptFiles(hwnd, true);
        editor::show_after_drag(hwnd, matches!(r, Ok(true)));
        r.map(|_| ()).map_err(|e| e.to_string())
    });
    set_hover(hwnd, None);
    if let Err(err) = r {
        message(hwnd, &format!("ドラッグで渡せない。\n{}", err), MB_OK | MB_ICONWARNING);
    }
}

fn press_button(hwnd: HWND, b: Btn) {
    match b {
        Btn::Mute => {
            with(hwnd, |e| {
                // 音の無い動画では、押せない
                if e.has_audio {
                    e.mute = !e.mute;
                    if let Some(en) = &e.engine {
                        unsafe {
                            let _ = en.SetMuted(e.mute);
                        }
                    }
                }
            });
            refresh(hwnd);
        }
        Btn::DragOut => drag_file_out(hwnd),
        Btn::Save => save_and_close(hwnd),
        Btn::Play => {
            with(hwnd, |e| e.toggle_play());
        }
    }
    redraw(hwnd);
}

/// 動画を、この編集画面で開き直す（ドロップされたとき）
fn load(hwnd: HWND, path: PathBuf) {
    let probe = match mp4::probe(&path) {
        Ok(p) => p,
        Err(e) => {
            message(hwnd, &format!("開けない（MP4 だけ開ける）。\n{}\n{}", path.display(), e.message()), MB_OK | MB_ICONWARNING);
            return;
        }
    };
    with(hwnd, |e| {
        e.close_engine();
        e.path = path;
        (e.w, e.h, e.has_audio) = (probe.w, probe.h, probe.has_audio);
        e.mute = false;
        e.duration = 0.0;
        e.start_at = None;
        e.relayout(hwnd);
        let _ = e.open_engine(hwnd);
    });
    refresh(hwnd);
}

/// ドロップされたファイルを開く（最初の 1 つだけ）。画像なら、画像の編集画面で開く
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
    if !app::is_video(&path) {
        editor::open_or_report(&path, None);
        return;
    }
    win::bring_to_front(hwnd);
    if confirm_discard(hwnd) {
        load(hwnd, path);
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
    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: if nonclient { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE }, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

fn set_hover(hwnd: HWND, h: Option<Hover>) {
    if with(hwnd, |e| std::mem::replace(&mut e.hover, h) != h) == Some(true) {
        redraw(hwnd);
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

/// 再生の部品からの知らせ
fn on_engine_event(hwnd: HWND, event: u32, param: isize) {
    let ev = MF_MEDIA_ENGINE_EVENT(event as i32);
    match ev {
        MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA | MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE => {
            with(hwnd, |e| {
                let Some(en) = e.engine.clone() else { return };
                let d = unsafe { en.GetDuration() };
                if d.is_finite() && d > 0.0 {
                    e.duration = d;
                }
                if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA {
                    if let Some(t) = e.start_at.take() {
                        e.seek(t);
                    }
                }
                e.relayout(hwnd);
            });
        }
        MF_MEDIA_ENGINE_EVENT_SEEKED => {
            // 待たせていた移動があれば、行く
            with(hwnd, |e| {
                if let Some(t) = e.pending_seek.take() {
                    e.seek(t);
                }
            });
        }
        MF_MEDIA_ENGINE_EVENT_ERROR => {
            with(hwnd, |e| {
                // param は MF_MEDIA_ENGINE_ERR（1: やめた、2: 読めない、3: 形がこわれている、4: 開けない形）
                e.error = Some(format!("再生できない（エラー {}）。この PC が再生できる形の MP4 ではないか、ファイルがこわれている", param));
            });
        }
        _ => {}
    }
    redraw(hwnd);
}

unsafe extern "system" fn view_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // 動画は、再生の部品がこの上に描く。出るまでは黒
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            fill(hdc, r, cr(0));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = PostMessageW(Some(parent), WM_VIEW_CLICK, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let p = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<VideoEditor>;
            if !p.is_null() {
                let e = Box::from_raw(p);
                e.borrow_mut().close_engine();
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
            redraw(hwnd);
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
            if let Some((w, h)) = with(hwnd, |e| (e.min_client_w(), e.bar_h() + e.controls_h() + e.scale(120))) {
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
            let hand = with(hwnd, |e| contains(&e.lay.seek, (p.x, p.y)) && e.duration > 0.0).unwrap_or(false);
            SetCursor(LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).ok());
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(c) = cell(hwnd) {
                if let Ok(mut e) = c.try_borrow_mut() {
                    e.shown = e.time_text();
                    paint(hwnd, hdc, &e);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TICK => {
            // 再生の位置が進んだら、下の段を描き直す
            let changed = with(hwnd, |e| e.playing() || e.shown != e.time_text());
            if changed == Some(true) {
                if let Some(r) = with(hwnd, |e| RECT { left: 0, top: e.stage(hwnd).bottom, right: i32::MAX / 2, bottom: i32::MAX / 2 }) {
                    let _ = InvalidateRect(Some(hwnd), Some(&r), false);
                }
            }
            LRESULT(0)
        }
        WM_ENGINE => {
            on_engine_event(hwnd, wp.0 as u32, lp.0);
            LRESULT(0)
        }
        WM_VIEW_CLICK => {
            with(hwnd, |e| e.toggle_play());
            redraw(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lparam_xy(lp);
            let btn = with(hwnd, |e| e.button_at(p)).flatten();
            if let Some(b) = btn {
                press_button(hwnd, b);
                return LRESULT(0);
            }
            // 位置のバー: 押した所へ行き、そのままドラッグで動かせる
            let started = with(hwnd, |e| {
                if !contains(&e.lay.seek, p) || e.duration <= 0.0 || e.engine.is_none() {
                    return false;
                }
                e.resume = e.playing();
                if let Some(en) = &e.engine {
                    let _ = en.Pause();
                }
                let t = e.seek_time(p.0);
                e.seeking = Some(t);
                e.seek(t);
                true
            });
            if started == Some(true) {
                SetCapture(hwnd);
                redraw(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_xy(lp);
            let dragging = with(hwnd, |e| {
                if e.seeking.is_none() {
                    return false;
                }
                let t = e.seek_time(p.0);
                e.seeking = Some(t);
                e.seek(t);
                true
            });
            if dragging == Some(true) {
                redraw(hwnd);
            } else {
                let h = with(hwnd, |e| e.button_at(p).map(Hover::Btn).or_else(|| contains(&e.lay.seek, p).then_some(Hover::Seek))).flatten();
                set_hover(hwnd, h);
                track_leave(hwnd, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if matches!(with(hwnd, |e| e.hover).flatten(), Some(Hover::Btn(_) | Hover::Seek)) {
                set_hover(hwnd, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            // 位置のバーのドラッグの終わり
            let ended = with(hwnd, |e| {
                let Some(t) = e.seeking.take() else { return false };
                // 指していた位置が、次の表示まで出つづけるように
                if e.pending_seek.is_none() && e.engine.as_ref().is_some_and(|en| en.IsSeeking().as_bool()) {
                    e.pending_seek = Some(t);
                }
                if e.resume {
                    if let Some(en) = &e.engine {
                        let _ = en.Play();
                    }
                }
                true
            });
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
            if ended == Some(true) {
                redraw(hwnd);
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
                (false, VK_SPACE) => {
                    with(hwnd, |e| e.toggle_play());
                    redraw(hwnd);
                }
                (false, VK_ESCAPE) => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                _ => return DefWindowProcW(hwnd, msg, wp, lp),
            }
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

unsafe fn paint(hwnd: HWND, hdc: HDC, e: &VideoEditor) {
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
    let v = e.view_rect(hwnd);
    frame(back, RECT { left: v.x - 1, top: v.y - 1, right: v.x + v.w + 1, bottom: v.y + v.h + 1 }, 1, cr(C_IMG_BORDER));

    let zoomed = IsZoomed(hwnd).as_bool();
    let playing = e.playing();
    let track = e.seek_track();
    let pos = e.position();
    {
        let g = G::new(back);
        let stroke = uf(1.6);
        g.icon(Icon::Video, f(u(10) + u(10)), f((bar - u(16)) / 2), f(u(16)), argb(C_MUTED), stroke);
        for &(b, r) in &e.lay.buttons {
            let hovered = e.hover == Some(Hover::Btn(b));
            let (x, y, w, h) = (f(r.left), f(r.top), f(r.right - r.left), f(r.bottom - r.top));
            let bg = match b {
                Btn::Save => Some(if hovered { C_SAVE_HOVER } else { C_SAVE }),
                Btn::Mute if !e.has_audio => None,
                _ if hovered => Some(C_HOVER),
                _ => None,
            };
            if let Some(bg) = bg {
                g.fill_round(x, y, w, h, uf(6.0), argb(bg));
            }
            let iy = |sz: i32| y + (h - f(u(sz))) / 2.0;
            match b {
                Btn::Mute => {
                    // スイッチ（設定画面と同じ形）
                    let s = e.lay.switch;
                    let (sx, sy, sw, sh) = (f(s.left), f(s.top), f(s.right - s.left), f(s.bottom - s.top));
                    let on = e.mute && e.has_audio;
                    g.fill_round(sx, sy, sw, sh, sh / 2.0, argb(if on { C_FG } else { C_SAVE }));
                    let k = sh - uf(6.0);
                    let kx = if on { sx + sw - uf(3.0) - k } else { sx + uf(3.0) };
                    g.fill_round(kx, sy + uf(3.0), k, k, k / 2.0, argb(if on { C_BAR } else if e.has_audio { C_MUTED } else { C_DISABLED }));
                }
                Btn::DragOut => g.icon(Icon::DragOut, x + f(u(10)), iy(18), f(u(18)), argb(C_FG), stroke),
                Btn::Save => g.icon(Icon::Save, x + f(u(14)), iy(16), f(u(16)), argb(0xffffff), uf(1.8)),
                Btn::Play => {
                    let fg = if e.engine.is_some() && e.error.is_none() { C_FG } else { C_DISABLED };
                    g.icon(if playing { Icon::Pause } else { Icon::Play }, x + (w - f(u(18))) / 2.0, iy(18), f(u(18)), argb(fg), stroke);
                }
            }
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
        // 位置のバー: 線、進んだ分、つまみ
        let (tx, ty, tw, th) = (f(track.left), f(track.top), f(track.right - track.left), f(track.bottom - track.top));
        g.fill_round(tx, ty, tw, th, th / 2.0, argb(C_SAVE));
        if e.duration > 0.0 {
            let kx = f(x_at(pos, track.left, track.right, e.duration));
            g.fill_round(tx, ty, (kx - tx).max(th), th, th / 2.0, argb(C_FG));
            let big = e.seeking.is_some() || e.hover == Some(Hover::Seek);
            g.fill_circle(kx, ty + th / 2.0, uf(if big { 7.0 } else { 5.5 }), argb(0xffffff));
        }
    }

    SetBkMode(back, TRANSPARENT);
    if let Some(r) = e.button_rect(Btn::Mute) {
        let label = RECT { left: r.left + u(10), right: e.lay.switch.left - u(10), ..r };
        text(back, e.font, if e.has_audio { C_FG } else { C_DISABLED }, "音を消す", label, DT_LEFT);
    }
    let name = format!("{}{}", if e.dirty() { "● " } else { "" }, e.file_name());
    text(back, e.font_small, C_MUTED, &name, e.lay.name, DT_CENTER | DT_END_ELLIPSIS);
    text(back, e.font_small, C_FG, &e.time_text(), e.lay.time, DT_LEFT);
    if e.lay.info.right - e.lay.info.left > u(40) {
        text(back, e.font_small, C_MUTED, &format!("{} × {} ピクセル", e.w, e.h), e.lay.info, DT_RIGHT | DT_END_ELLIPSIS);
    }
    // 動画の下の説明: 音のこと、再生できないとき
    let note = match (&e.error, e.has_audio, e.mute) {
        (Some(m), _, _) => Some((m.as_str(), 0xff7a72)),
        (None, false, _) => Some(("この動画に、音は入っていない", C_MUTED)),
        (None, true, true) => Some(("保存すると、この動画から音が無くなる（元に戻せない）", C_MUTED)),
        _ => None,
    };
    if let Some((t, color)) = note {
        let m = u(MARGIN);
        let at = RECT { left: stage.left + m, top: (v.y + v.h).min(stage.bottom - m), right: stage.right - m, bottom: stage.bottom };
        if at.bottom - at.top >= u(14) {
            text(back, e.font_small, color, t, at, DT_CENTER | DT_END_ELLIPSIS);
        }
    }

    // 動画の子ウィンドウの上には描かない（WS_CLIPCHILDREN）
    let _ = BitBlt(hdc, 0, 0, cw, ch, Some(back), 0, 0, SRCCOPY);
    SelectObject(back, old_bmp);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(back);
}

pub fn register_class() {
    win::register_class(CLASS, Some(proc_));
    win::register_class(VIEW_CLASS, Some(view_proc));
}

/// いま開いている、動画の編集画面の数
pub fn open_count() -> usize {
    OPEN.with(|o| o.get())
}

/// 動画を編集画面で開く。near は、ウィンドウを出すモニターを決める点（なければカーソルの位置）
pub fn open(path: &Path, near: Option<POINT>) -> Result<HWND, String> {
    if !mp4::available() {
        return Err("この Windows では動画を開けない（動画を扱う部品の Media Foundation が入っていない）。".into());
    }
    let cannot = |e: windows::core::Error| format!("開けない（MP4 だけ開ける）。\n{}\n{}", path.display(), e.message());
    let session = mp4::Session::start().map_err(cannot)?;
    let probe = mp4::probe(path).map_err(cannot)?;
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
        let mut ed = VideoEditor {
            path: path.to_path_buf(),
            w: probe.w.max(1),
            h: probe.h.max(1),
            has_audio: probe.has_audio,
            mute: false,
            engine: None,
            view: HWND::default(),
            duration: 0.0,
            seeking: None,
            resume: false,
            pending_seek: None,
            start_at: None,
            error: None,
            shown: String::new(),
            dpi,
            font: HFONT::default(),
            font_small: HFONT::default(),
            tip: HWND::default(),
            lay: Layout::default(),
            hover: None,
            cap_down: None,
            _mf: session,
        };
        ed.set_dpi(dpi);
        // 動画が等倍で入る大きさ。ただし作業領域の 9 割まで
        let work = mi.rcWork;
        let (ww, wh) = ((work.right - work.left) * 9 / 10, (work.bottom - work.top) * 9 / 10);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        let (fx, fy) = (GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad);
        let m = ed.scale(MARGIN);
        let cw = (ed.w + m * 2).max(ed.scale(640));
        // 動画の下に、説明の行が入る分をあける
        let chh = (ed.h + m * 2 + ed.scale(8)).max(ed.scale(200)) + ed.bar_h() + ed.controls_h() + 2;
        let (w, h) = ((cw + fx * 2).min(ww), (chh + fy).min(wh));
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);
        let title = wide(&ed.title());
        let instance: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
        let hwnd = CreateWindowExW(WS_EX_ACCEPTFILES, CLASS, PCWSTR(title.as_ptr()), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, x, y, w, h, None, None, Some(instance), None).map_err(|e| format!("編集画面を出せない。\n{}", e))?;
        // 状態は、ここから WM_NCDESTROY まで、ウィンドウが持つ（それまでのメッセージは状態なしで流す）
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(RefCell::new(ed))) as isize);
        OPEN.with(|o| o.set(o.get() + 1));
        win::dark_frame(hwnd);
        // タイトルの段を消したので、窓の枠を計算し直させる
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let view = CreateWindowExW(WINDOW_EX_STYLE(0), VIEW_CLASS, w!(""), WS_CHILD | WS_VISIBLE, 0, 0, 1, 1, Some(hwnd), None, Some(instance), None).unwrap_or_default();
        // 説明の窓を作れなくても、使える
        let tip = create_tips(hwnd).unwrap_or_default();
        with(hwnd, |e| {
            e.view = view;
            e.tip = tip;
            e.relayout(hwnd);
            // 再生できなくても、窓は出す（理由を中に書く）。音を消して保存することはできる
            let _ = e.open_engine(hwnd);
        });
        SetTimer(Some(hwnd), TIMER_TICK, 100, None);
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

// ---------------- 試験用（--selftest） ----------------

/// 試験用: いまの様子
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub duration: f64,
    pub position: f64,
    pub playing: bool,
    pub has_audio: bool,
    pub mute: bool,
    pub dirty: bool,
    pub error: Option<String>,
}

pub fn status(hwnd: HWND) -> Option<Status> {
    with(hwnd, |e| Status { duration: e.duration, position: e.position(), playing: e.playing(), has_audio: e.has_audio, mute: e.mute, dirty: e.dirty(), error: e.error.clone() })
}

/// 試験用: 動画を表示している四角（スクリーンの座標）と、動画の大きさ
pub fn view_on_screen(hwnd: HWND) -> Option<(RECT, i32, i32)> {
    let (v, w, h) = with(hwnd, |e| (e.view_rect(hwnd), e.w, e.h))?;
    let mut p = POINT { x: v.x, y: v.y };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    Some((RECT { left: p.x, top: p.y, right: p.x + v.w, bottom: p.y + v.h }, w, h))
}

fn on_screen(hwnd: HWND, r: RECT) -> (i32, i32) {
    let mut p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    (p.x, p.y)
}

/// 試験用: 押せるものの真ん中（スクリーンの座標）。名前は "mute"、"drag"、"save"、"play"
pub fn button_on_screen(hwnd: HWND, name: &str) -> Option<(i32, i32)> {
    let b = match name {
        "mute" => Btn::Mute,
        "drag" => Btn::DragOut,
        "save" => Btn::Save,
        _ => Btn::Play,
    };
    let r = with(hwnd, |e| e.button_rect(b)).flatten()?;
    Some(on_screen(hwnd, r))
}

/// 試験用: 位置のバーの、頭から frac（0〜1）の所（スクリーンの座標）
pub fn seek_on_screen(hwnd: HWND, frac: f64) -> Option<(i32, i32)> {
    let t = with(hwnd, |e| e.seek_track())?;
    let x = t.left + ((t.right - t.left) as f64 * frac) as i32;
    Some(on_screen(hwnd, RECT { left: x, right: x, ..t }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_bar_maps_positions_both_ways() {
        // 線は x = 100〜300、動画は 10 秒
        assert_eq!(time_at(100, 100, 300, 10.0), 0.0);
        assert_eq!(time_at(200, 100, 300, 10.0), 5.0);
        assert_eq!(time_at(300, 100, 300, 10.0), 10.0);
        // 線の外は、端
        assert_eq!(time_at(50, 100, 300, 10.0), 0.0);
        assert_eq!(time_at(999, 100, 300, 10.0), 10.0);
        // 長さがまだわからない
        assert_eq!(time_at(200, 100, 300, 0.0), 0.0);
        assert_eq!(x_at(0.0, 100, 300, 10.0), 100);
        assert_eq!(x_at(2.5, 100, 300, 10.0), 150);
        assert_eq!(x_at(99.0, 100, 300, 10.0), 300);
        assert_eq!(x_at(1.0, 100, 300, 0.0), 100);
        for x in [100, 137, 251, 300] {
            assert_eq!(x_at(time_at(x, 100, 300, 12.3), 100, 300, 12.3), x);
        }
    }

    #[test]
    fn temp_file_is_next_to_the_video() {
        let t = temp_path(Path::new(r"D:\動画\2026-12-25 101500.mp4"));
        assert_eq!(t.parent(), Some(Path::new(r"D:\動画")));
        let name = t.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(".2026-12-25 101500.mp4.") && name.ends_with(".tmp"), "{}", name);
    }
}
