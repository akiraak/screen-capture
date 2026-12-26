//! 動画の編集画面: 動画 1 つにつき 1 つのウィンドウ。見た目は画像の編集画面（editor.rs）と同じ黒。
//! できるのは、再生して見ること、前と後ろを切り抜くこと、音を消すこと、保存、ドラッグでファイルを渡すこと。絵を変える編集は無い。
//!
//! - いちばん上: タイトルと道具の段（「音を消す」のスイッチ、「ドラッグ」、ファイル名、保存、最小化・最大化・閉じる）
//! - 真ん中: 動画（Media Foundation の Media Engine が、子ウィンドウに描く）
//! - 下: 再生の段（再生と一時停止、時間、位置のバー。バーの両端に、切り抜きの開始と終了のつまみ）
//!
//! 切り抜き: 開始と終了のつまみを動かすと、その間だけが残る。範囲を動かしてある間、再生は範囲の中だけ
//! （保存する前に、残る所を通して見られる）。範囲は、コマの番号で持つ（`Trim`）。
//! 保存は、いつも別のファイルに書く（元の名前に ` edit` を付けた名前。元の動画は変えない）。できたら、そのファイルに切り替える。
//! 書くのは別のスレッド（開始を切ると、絵を圧縮し直すので時間がかかる）。その間は進み具合を出し、Esc でやめられる。
//! 「ドラッグ」は、保存していなくても、いまの状態の写しを渡す。
//! 窓は、常駐と同じスレッドで動く。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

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
use crate::{app, capture, drag_out, mp4};

const CLASS: PCWSTR = w!("ScreenCaptureVideoEditor");
/// 動画を描く子ウィンドウ
const VIEW_CLASS: PCWSTR = w!("ScreenCaptureVideoView");
/// 再生の部品からの知らせ（wParam に、何が起きたか）
const WM_ENGINE: u32 = WM_APP + 20;
/// 動画の上をクリックした（子ウィンドウから）
const WM_VIEW_CLICK: u32 = WM_APP + 21;
/// 書き出し（保存、ドラッグで渡す写し）が終わった（別のスレッドから）
const WM_JOB_DONE: u32 = WM_APP + 22;
/// 再生の位置の表示を書き直す
const TIMER_TICK: usize = 1;
/// 切り抜きのつまみの色（動かしてあるとき）
const C_TRIM: u32 = 0xf2c14e;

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

/// 説明を出すもの
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tip {
    Btn(Btn),
    Handle(Handle),
}

/// カーソルを乗せると出る説明
const TIPS: [(Tip, PCWSTR); 6] = [
    (Tip::Btn(Btn::Mute), w!("音を消す。保存すると、音の無い動画を、別のファイルに作る（元の動画は残る）")),
    (Tip::Btn(Btn::DragOut), w!("ここからブラウザなどへドラッグして、いまの状態の動画をファイルで渡す。開始を切ってあるときは、先に押して写しを作る")),
    (Tip::Btn(Btn::Save), w!("別のファイルに保存して閉じる（Ctrl+S は保存だけ）。元の動画は残る")),
    (Tip::Btn(Btn::Play), w!("再生・一時停止（Space）。← → で 1 コマ、Shift+← → で 1 秒動く")),
    (Tip::Handle(Handle::Start), w!("開始。ここより前を切る（I: いまの位置を開始にする）")),
    (Tip::Handle(Handle::End), w!("終了。ここより後ろを切る（O: いまの位置を終了にする）")),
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
    Handle(Handle),
}

/// 試験用: 再生の音を、いつも出さない（「音を消す」のスイッチとは別）
static SILENT: AtomicBool = AtomicBool::new(false);
/// 試験用: 書き出しを、進み具合の知らせのたびに、このミリ秒だけ待たせる（途中でやめる試験のため）
static SLOW_MS: AtomicU32 = AtomicU32::new(0);

/// 試験用: これから開く編集画面の、再生の音を出さない
pub fn set_silent(on: bool) {
    SILENT.store(on, Ordering::Relaxed);
}

/// 試験用: 書き出しを遅くする（0 で戻す）
pub fn set_slow_jobs(ms: u32) {
    SLOW_MS.store(ms, Ordering::Relaxed);
}

thread_local! {
    static OPEN: Cell<usize> = const { Cell::new(0) };
    /// 開いている編集画面（終了のときに、書き出しをやめさせるため）
    static WINDOWS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// 保存が終わったあとに、すること
#[derive(Clone, Debug, PartialEq)]
enum After {
    /// できたファイルに切り替える
    Stay,
    /// 編集画面を閉じる
    Close,
    /// 別の動画を開く（ドロップされたとき）
    Open(PathBuf),
}

/// 渡す写しが、どの状態のものか（動画、範囲、音を残すか）
type CopyKey = (PathBuf, Trim, bool);

enum JobKind {
    Save(After),
    /// ドラッグで渡す写し
    Copy(CopyKey),
}

/// 別のスレッドでの書き出し
struct Job {
    kind: JobKind,
    /// 書いている先
    dst: PathBuf,
    cancel: Arc<AtomicBool>,
    /// 進み具合（千分率）
    progress: Arc<AtomicU32>,
    /// できたら true、やめたら false
    thread: Option<JoinHandle<Result<bool, String>>>,
}

impl Job {
    /// やめさせて、終わるのを待つ。書きかけのファイルは、書く処理が消す
    fn stop(mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.dst);
    }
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
    /// 1 コマの長さ（秒）
    frame: f64,
    /// 「音を消す」が入っている
    mute: bool,
    /// 切り抜きの範囲
    trim: Trim,
    /// つまみをドラッグしている。値は、つまみと、つかんだ所からつまみまでの x の差
    grab: Option<(Handle, i32)>,
    /// 範囲の中を再生している（止める印を置いてある）
    range_play: bool,
    /// 開始のコマへ行ってから、再生を始める
    play_after_seek: bool,
    /// 書き出している（保存、ドラッグで渡す写し）
    job: Option<Job>,
    /// ドラッグで渡す写し（作るのに時間がかかるものを、取っておく）
    copy: Option<(CopyKey, PathBuf)>,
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

    /// 保存していない変更があるか（音を消すが入っていて、まだ音がある。または、範囲を動かしてある）
    fn dirty(&self) -> bool {
        (self.mute && self.has_audio) || !self.trim.is_whole()
    }

    /// 書き出している途中か（その間は、ボタンもつまみも受けない）
    fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// いまの状態（範囲、音を消す）を、切り抜いて書く処理への頼みにする
    fn cut(&self) -> mp4::Cut {
        self.trim.cut(self.frame, !self.mute)
    }

    fn copy_key(&self) -> CopyKey {
        (self.path.clone(), self.trim, !self.mute)
    }

    /// いまの状態の写しが、もう作ってあるか
    fn copy_ready(&self) -> Option<PathBuf> {
        self.copy.as_ref().filter(|(k, p)| *k == self.copy_key() && p.exists()).map(|(_, p)| p.clone())
    }

    /// いまの位置のコマ
    fn pos_frame(&self) -> i64 {
        frame_at(self.position(), self.frame, self.trim.count)
    }

    /// つまみを動かせるか（長さがわかっていて、いちばん短い長さより長い）
    fn can_trim(&self) -> bool {
        self.duration > 0.0 && self.engine.is_some() && self.trim.count > Trim::min_frames(self.frame)
    }

    /// つまみが指す、位置のバーの上の x
    fn handle_x(&self, h: Handle) -> i32 {
        let t = self.seek_track();
        let secs = match h {
            Handle::Start => self.trim.start_secs(self.frame),
            Handle::End => self.trim.end_secs(self.frame, self.duration),
        };
        x_at(secs, t.left, t.right, self.duration)
    }

    /// つまみの四角。範囲の外側に出す（開始は左、終了は右。再生の位置の丸と重ならないように）
    fn handle_rect(&self, h: Handle) -> RECT {
        let t = self.seek_track();
        let (w, hh) = (self.scale(4).max(3), self.scale(20));
        let (x, cy) = (self.handle_x(h), (t.top + t.bottom) / 2);
        match h {
            Handle::Start => RECT { left: x - w, top: cy - hh / 2, right: x, bottom: cy + hh / 2 },
            Handle::End => RECT { left: x, top: cy - hh / 2, right: x + w, bottom: cy + hh / 2 },
        }
    }

    /// p にある、つかめるつまみ
    fn handle_at(&self, p: (i32, i32)) -> Option<Handle> {
        if !contains(&self.lay.seek, p) || !self.can_trim() {
            return None;
        }
        grab_at(p.0, self.handle_x(Handle::Start), self.handle_x(Handle::End), self.scale(10), self.scale(3))
    }

    /// つまみを、位置のバーの x へ動かす。動画は、そのコマを出す
    fn drag_handle(&mut self, h: Handle, x: i32) {
        let n = handle_frame(h, self.seek_time(x), self.frame);
        let min = Trim::min_frames(self.frame);
        let shown = match h {
            Handle::Start => {
                self.trim.set_first(n, min, true);
                self.trim.first
            }
            Handle::End => {
                self.trim.set_last(n, min, true);
                self.trim.last
            }
        };
        self.show_frame(shown);
    }

    /// n 番のコマを出す（コマのまん中の時刻へ行く）
    fn show_frame(&mut self, n: i64) {
        self.seek(frame_center(n, self.frame));
    }

    /// いまの位置を、開始（終了）にする。いちばん短い長さより近くなるときは、動かさない
    fn mark(&mut self, h: Handle) -> bool {
        if !self.can_trim() {
            return false;
        }
        let (n, min) = (self.pos_frame(), Trim::min_frames(self.frame));
        match h {
            Handle::Start => self.trim.set_first(n, min, false),
            Handle::End => self.trim.set_last(n, min, false),
        }
    }

    /// 止めて、frames コマだけ動く
    fn step(&mut self, frames: i64) {
        if self.trim.count == 0 || self.engine.is_none() {
            return;
        }
        self.pause();
        let n = (self.pos_frame() + frames).clamp(0, self.trim.count - 1);
        self.show_frame(n);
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
        // 両端に、切り抜きのつまみが出る分をあける
        let (pad, t) = (self.scale(12), self.scale(4).max(2));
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
            for (i, (t, _)) in TIPS.iter().enumerate() {
                let rect = match t {
                    Tip::Btn(b) => self.button_rect(*b).unwrap_or_default(),
                    // つまみは細いので、つかめる所に広げる
                    Tip::Handle(h) if self.can_trim() => {
                        let r = self.handle_rect(*h);
                        let (out, inn) = (self.scale(6), self.scale(3));
                        match h {
                            Handle::Start => RECT { left: r.left - out, right: r.right + inn, ..r },
                            Handle::End => RECT { left: r.left - inn, right: r.right + out, ..r },
                        }
                    }
                    Tip::Handle(_) => RECT::default(),
                };
                let ti = TTTOOLINFOW { rect, ..tool_info(hwnd, i) };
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
        self.grab = None;
        self.range_play = false;
        self.play_after_seek = false;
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
                engine.SetMuted(self.mute || SILENT.load(Ordering::Relaxed))?;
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
        if self.playing() || self.play_after_seek {
            self.pause();
        } else {
            self.play();
        }
    }

    fn pause(&mut self) {
        if let Some(e) = &self.engine {
            unsafe {
                let _ = e.Pause();
            }
        }
        self.stop_range_play();
    }

    /// 範囲の中の再生の、止める印を取り消す
    fn stop_range_play(&mut self) {
        if self.range_play {
            if let Some(ex) = self.engine.as_ref().and_then(|e| e.cast::<IMFMediaEngineEx>().ok()) {
                unsafe {
                    let _ = ex.CancelTimelineMarkerTimer();
                }
            }
        }
        self.range_play = false;
        self.play_after_seek = false;
    }

    /// 再生する。範囲を動かしてあるときは、範囲の中だけ（範囲の外か、終了の所にいれば、開始から）
    fn play(&mut self) {
        let Some(e) = self.engine.clone() else { return };
        if self.trim.is_whole() || self.trim.count == 0 {
            unsafe {
                // 終わりまで行っていたら、頭から
                if e.IsEnded().as_bool() || (self.duration > 0.0 && e.GetCurrentTime() >= self.duration - 0.05) {
                    let _ = e.SetCurrentTime(0.0);
                }
                let _ = e.Play();
            }
            return;
        }
        match play_from(self.pos_frame(), &self.trim) {
            // 開始のコマが出てから、始める（位置を変えると、止める印が消えるので、印はそのあとに置く）
            Some(n) => {
                self.play_after_seek = true;
                self.show_frame(n);
            }
            None => self.start_range_play(),
        }
    }

    /// 止める印を置いて、再生を始める
    fn start_range_play(&mut self) {
        self.play_after_seek = false;
        let Some(e) = self.engine.clone() else { return };
        unsafe {
            if let Ok(ex) = e.cast::<IMFMediaEngineEx>() {
                let _ = ex.SetTimelineMarkerTimer(stop_frame(&self.trim) as f64 * self.frame);
            }
            let _ = e.Play();
        }
        self.range_play = true;
    }

    /// 範囲の中の再生が、止める所まで来た: 止めて、終了のコマを出す
    fn end_range_play(&mut self) {
        if self.range_play {
            self.pause();
            self.show_frame(self.trim.last);
        }
    }

    /// 動画の下に出す説明（文と色）
    fn note(&self) -> Option<(String, u32)> {
        if let Some(m) = &self.error {
            return Some((m.clone(), 0xff7a72));
        }
        if let Some(j) = &self.job {
            let pct = j.progress.load(Ordering::Relaxed) / 10;
            let what = match j.kind {
                JobKind::Save(_) => "書き出している",
                JobKind::Copy(_) => "ドラッグで渡す写しを作っている",
            };
            return Some((format!("{}… {}%（Esc でやめる）", what, pct), C_FG));
        }
        if self.copy_ready().is_some() && self.cut().reencodes() {
            return Some(("写しができた。「ドラッグ」から、ドラッグして渡す".into(), C_FG));
        }
        let muting = self.mute && self.has_audio;
        if !self.trim.is_whole() {
            let (a, b) = (self.trim.start_secs(self.frame), self.trim.end_secs(self.frame, self.duration));
            let what = if muting { "選んだ所だけの、音の無い動画" } else { "選んだ所だけの動画" };
            return Some((format!("切り抜き {} – {}（{}）　保存すると、{}を、別のファイルに作る（元の動画は残る）", clock_tenths(a), clock_tenths(b), clock_tenths(b - a), what), C_MUTED));
        }
        if muting {
            return Some(("保存すると、音の無い動画を、別のファイルに作る（元の動画は残る）".into(), C_MUTED));
        }
        if !self.has_audio {
            return Some(("この動画に、音は入っていない".into(), C_MUTED));
        }
        None
    }
}

/// 切り抜きのつまみ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Start,
    End,
}

/// 切り抜きの、いちばん短い長さ（秒）。つまみは、これより近づかない
pub const MIN_LEN: f64 = 0.1;
/// 範囲の中の再生を、終了の何コマ手前で止めるか。止める命令は、効くまでに 2〜3 コマかかる。
/// ちょうどで止めると、切ったはずのコマが出る（試作で測った。4 コマ手前なら、10 回とも出なかった）
pub const STOP_LEAD: i64 = 4;

/// 切り抜きの範囲。コマの番号で持つ: first 番から last 番までを残す。count は、動画のコマの数（まだわからなければ 0）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trim {
    pub first: i64,
    pub last: i64,
    pub count: i64,
}

impl Trim {
    /// 切らない
    pub fn whole(count: i64) -> Trim {
        let count = count.max(0);
        Trim { first: 0, last: (count - 1).max(0), count }
    }

    /// 長さ duration（秒）、1 コマ frame（秒）の動画の、切らない範囲
    pub fn of(duration: f64, frame: f64) -> Trim {
        if duration <= 0.0 || frame <= 0.0 {
            return Trim::whole(0);
        }
        Trim::whole(((duration / frame).round() as i64).max(1))
    }

    pub fn is_whole(&self) -> bool {
        self.first <= 0 && self.last >= self.count - 1
    }

    /// いちばん短い長さのコマの数
    pub fn min_frames(frame: f64) -> i64 {
        if frame <= 0.0 {
            return 1;
        }
        // 30 コマ毎秒で 3 コマ（割り算の端数で 4 にならないように、少し引く）
        ((MIN_LEN / frame - 1e-3).ceil() as i64).max(1)
    }

    /// 開始を n 番にする。clamp なら、動かせる所まで（終了より、いちばん短い長さだけ手前まで）。
    /// clamp でなければ、そこへ動かせないときは動かさない。変わったら true
    pub fn set_first(&mut self, n: i64, min: i64, clamp: bool) -> bool {
        let max = self.last - min + 1;
        if max < 0 || (!clamp && !(0..=max).contains(&n)) {
            return false;
        }
        let n = n.clamp(0, max);
        std::mem::replace(&mut self.first, n) != n
    }

    /// 終了を n 番にする（set_first と同じ決まり）
    pub fn set_last(&mut self, n: i64, min: i64, clamp: bool) -> bool {
        let (lo, hi) = (self.first + min - 1, self.count - 1);
        if lo > hi || (!clamp && !(lo..=hi).contains(&n)) {
            return false;
        }
        let n = n.clamp(lo, hi);
        std::mem::replace(&mut self.last, n) != n
    }

    /// 開始のつまみの位置（秒）: 最初のコマの頭
    pub fn start_secs(&self, frame: f64) -> f64 {
        self.first.max(0) as f64 * frame
    }

    /// 終了のつまみの位置（秒）: 最後のコマの終わり。動かしていなければ、動画の終わり
    pub fn end_secs(&self, frame: f64, duration: f64) -> f64 {
        if self.last >= self.count - 1 {
            duration
        } else {
            ((self.last + 1) as f64 * frame).min(duration)
        }
    }

    /// 切り抜いて書く処理への頼み。時刻は、コマのまん中を指す（コマの境目から、いちばん遠い所。
    /// 再生の部品が出すコマと、切り抜きが残すコマが、同じになる）
    pub fn cut(&self, frame: f64, keep_audio: bool) -> mp4::Cut {
        let hns = |n: i64| (frame_center(n, frame) * 1e7).round() as i64;
        mp4::Cut { start: if self.first <= 0 { 0 } else { hns(self.first) }, end: if self.last >= self.count - 1 { i64::MAX } else { hns(self.last) }, keep_audio }
    }
}

/// n 番のコマのまん中の時刻（秒）
pub fn frame_center(n: i64, frame: f64) -> f64 {
    (n as f64 + 0.5) * frame
}

/// 時刻 t（秒）を含むコマの番号
pub fn frame_at(t: f64, frame: f64, count: i64) -> i64 {
    if frame <= 0.0 {
        return 0;
    }
    ((t / frame).floor() as i64).clamp(0, (count - 1).max(0))
}

/// つまみを、位置 t（秒）へドラッグしたときの、コマの番号。開始は t から始まるコマ、終了は t で終わるコマ
pub fn handle_frame(h: Handle, t: f64, frame: f64) -> i64 {
    if frame <= 0.0 {
        return 0;
    }
    let edge = (t / frame).round() as i64;
    match h {
        Handle::Start => edge,
        Handle::End => edge - 1,
    }
}

/// 押した所 x で、どのつまみをつかむか。sx と ex は、開始と終了のつまみの x。
/// つまみは、範囲の外側に出ている（開始は左、終了は右）。外側へ out、内側へ inn までが、つかめる。
/// 両方に届くときは、近い方。同じ近さなら、左にあれば開始、右にあれば終了
pub fn grab_at(x: i32, sx: i32, ex: i32, out: i32, inn: i32) -> Option<Handle> {
    let start = x >= sx - out && x <= sx + inn;
    let end = x >= ex - inn && x <= ex + out;
    match (start, end) {
        (true, true) => Some(if 2 * x < sx + ex { Handle::Start } else { Handle::End }),
        (true, false) => Some(Handle::Start),
        (false, true) => Some(Handle::End),
        (false, false) => None,
    }
}

/// 範囲を動かしてあるときに再生を押したら、どこから始めるか。pos は、いまの位置のコマ。
/// 範囲の中なら、いまの位置から（None）。範囲の外か、終了の所（止める印より後ろ）なら、開始から
pub fn play_from(pos: i64, trim: &Trim) -> Option<i64> {
    if pos < trim.first || pos >= stop_frame(trim) {
        Some(trim.first)
    } else {
        None
    }
}

/// 範囲の中の再生を止める印を置くコマ（このコマの頭で、止める）
pub fn stop_frame(trim: &Trim) -> i64 {
    (trim.last - STOP_LEAD).max(trim.first + 1)
}

/// 時間の文字（分:秒.10 分の 1 秒）。切り抜きの範囲を出すのに使う
pub fn clock_tenths(secs: f64) -> String {
    let t = (secs.max(0.0) * 10.0).round() as u64;
    format!("{}:{:02}.{}", t / 600, t / 10 % 60, t % 10)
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

/// 同じフォルダーに作る、書きかけのファイルの名前（できてから、決めた名前に変える）
pub fn temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{}.{}-{}.tmp", name, std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)))
}

/// 別のスレッドで、src の cut の範囲を dst に書く。終わったら、hwnd に WM_JOB_DONE を送る
fn spawn_cut(hwnd: HWND, src: PathBuf, dst: PathBuf, cut: mp4::Cut, cancel: Arc<AtomicBool>, progress: Arc<AtomicU32>) -> std::io::Result<JoinHandle<Result<bool, String>>> {
    let target = hwnd.0 as isize;
    std::thread::Builder::new().name("video-cut".into()).spawn(move || {
        let r = (|| -> Result<bool, String> {
            let _com = crate::recorder::ComGuard::new();
            let _mf = mp4::Session::start().map_err(|e| e.message())?;
            let done = mp4::cut(&src, &dst, &cut, &mut |p| {
                let slow = SLOW_MS.load(Ordering::Relaxed);
                if slow > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(slow as u64));
                }
                progress.store((p * 1000.0) as u32, Ordering::Relaxed);
                !cancel.load(Ordering::SeqCst)
            })
            .map_err(|e| e.message())?;
            Ok(done.is_some())
        })();
        unsafe {
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_JOB_DONE, WPARAM(0), LPARAM(0));
        }
        r
    })
}

/// 書き出しを始める。始められなければ、わけを返す
fn start_job(hwnd: HWND, kind: JobKind) -> Result<(), String> {
    let Some((src, name, cut, busy)) = with(hwnd, |e| (e.path.clone(), e.file_name(), e.cut(), e.busy())) else { return Ok(()) };
    if busy {
        return Ok(());
    }
    let dst = match &kind {
        JobKind::Save(_) => temp_path(&src),
        JobKind::Copy(_) => drag_out::copy_path(&name).map_err(|e| e.to_string())?,
    };
    let (cancel, progress) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let thread = spawn_cut(hwnd, src, dst.clone(), cut, cancel.clone(), progress.clone()).map_err(|e| e.to_string())?;
    with(hwnd, |e| {
        // 書いている間は、再生を止める
        e.pause();
        e.job = Some(Job { kind, dst, cancel, progress, thread: Some(thread) });
    });
    set_hover(hwnd, None);
    redraw(hwnd);
    Ok(())
}

/// 書き出しが終わった（できた、やめた、失敗した）
fn on_job_done(hwnd: HWND) {
    let Some(mut job) = with(hwnd, |e| e.job.take()).flatten() else { return };
    let r = job.thread.take().map(|t| t.join().unwrap_or_else(|_| Err("書き出しの途中で、止まった".into()))).unwrap_or(Ok(false));
    redraw(hwnd);
    let Some(path) = with(hwnd, |e| e.path.clone()) else { return };
    match (job.kind, r) {
        // やめた。書きかけのファイルは、書く処理が消してある
        (_, Ok(false)) => {}
        (JobKind::Save(after), Ok(true)) => {
            // 名前を取っておいて、書きかけのファイルを、その名前にする
            let placed = capture::reserve_edited(&path).and_then(|to| {
                std::fs::rename(&job.dst, &to).map(|_| to.clone()).inspect_err(|_| {
                    let _ = std::fs::remove_file(&to);
                })
            });
            match placed {
                Ok(saved) => finish_save(hwnd, after, Some(saved)),
                Err(e) => {
                    let _ = std::fs::remove_file(&job.dst);
                    message(hwnd, &format!("保存できない。元の動画は変わっていない。\n{}\n{}", path.display(), e), MB_OK | MB_ICONWARNING);
                }
            }
        }
        (JobKind::Copy(key), Ok(true)) => {
            with(hwnd, |e| e.copy = Some((key, job.dst.clone())));
            redraw(hwnd);
        }
        (JobKind::Save(_), Err(m)) => {
            let _ = std::fs::remove_file(&job.dst);
            message(hwnd, &format!("保存できない。元の動画は変わっていない。\n{}\n{}", path.display(), m), MB_OK | MB_ICONWARNING);
        }
        (JobKind::Copy(_), Err(m)) => {
            let _ = std::fs::remove_file(&job.dst);
            message(hwnd, &format!("ドラッグで渡す写しを作れない。\n{}", m), MB_OK | MB_ICONWARNING);
        }
    }
}

/// 保存のあとにすること。saved は、できたファイル（変更が無くて、何も作らなかったときは None）
fn finish_save(hwnd: HWND, after: After, saved: Option<PathBuf>) {
    match (after, saved) {
        (After::Close, _) => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        (After::Open(p), _) => load(hwnd, p),
        // できたファイルに切り替える（結果を、そのまま再生して見られる）
        (After::Stay, Some(p)) => load(hwnd, p),
        (After::Stay, None) => {}
    }
}

/// 保存する（別のファイルに）。変更が無ければ、何も作らない。終わったら、after をする
fn save(hwnd: HWND, after: After) {
    let Some((dirty, busy)) = with(hwnd, |e| (e.dirty(), e.busy())) else { return };
    if busy {
        return;
    }
    if !dirty {
        finish_save(hwnd, after, None);
        return;
    }
    if let Err(m) = start_job(hwnd, JobKind::Save(after)) {
        message(hwnd, &format!("保存できない。\n{}", m), MB_OK | MB_ICONWARNING);
    }
}

/// 保存していない変更があれば、保存するかを聞く。すぐ先へ進んでよければ true。
/// 保存するときは false を返し、保存が終わってから after をする
fn confirm_discard(hwnd: HWND, after: After) -> bool {
    let Some((dirty, name, trimmed, muting)) = with(hwnd, |e| (e.dirty(), e.file_name(), !e.trim.is_whole(), e.mute && e.has_audio)) else { return true };
    if !dirty {
        return true;
    }
    let what = match (trimmed, muting) {
        (true, true) => "切り抜きと、音を消したの",
        (true, false) => "切り抜き",
        _ => "音を消したの",
    };
    match message(hwnd, &format!("{} の{}を、保存していない。別のファイルに保存する？（元の動画は残る）", name, what), MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => {
            save(hwnd, after);
            false
        }
        IDNO => true,
        _ => false,
    }
}

/// いまの状態の写しを、すぐ作る（圧縮し直さないとき）。changed でなければ、そのまま写す。元のファイルは変えない
fn make_copy(path: &Path, name: &str, cut: &mp4::Cut, changed: bool) -> Result<PathBuf, String> {
    let copy = drag_out::copy_path(name).map_err(|e| e.to_string())?;
    if changed {
        mp4::cut(path, &copy, cut, &mut |_| true).map_err(|e| e.message())?;
    } else {
        std::fs::copy(path, &copy).map_err(|e| e.to_string())?;
    }
    Ok(copy)
}

/// 「ドラッグ」を押したとき: そのまま動かしたら、いまの状態の動画をファイルとしてドラッグする。
/// ドラッグしている間は、編集画面を隠す。
/// 写しを作るのに時間がかかるとき（開始を切ってあるとき）は、押すと作りはじめる。できてから、もう一度ここからドラッグする
fn drag_file_out(hwnd: HWND) {
    let Some((path, name, dirty, cut, ready)) = with(hwnd, |e| (e.path.clone(), e.file_name(), e.dirty(), e.cut(), e.copy_ready())) else { return };
    if cut.reencodes() && ready.is_none() {
        let Some(key) = with(hwnd, |e| e.copy_key()) else { return };
        if let Err(m) = start_job(hwnd, JobKind::Copy(key)) {
            message(hwnd, &format!("ドラッグで渡す写しを作れない。\n{}", m), MB_OK | MB_ICONWARNING);
        }
        return;
    }
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // 動かさずに放したら何もしない
        if !DragDetect(hwnd, p).as_bool() {
            return;
        }
    }
    // 隠している間は、再生を止める
    with(hwnd, |e| e.pause());
    let copy = match ready {
        Some(c) => Ok(c),
        None => busy(|| make_copy(&path, &name, &cut, dirty)),
    };
    let r = copy.and_then(|copy| unsafe {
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
    // 書き出している間は、受けない
    if with(hwnd, |e| e.busy()) != Some(false) {
        return;
    }
    match b {
        Btn::Mute => {
            with(hwnd, |e| {
                // 音の無い動画では、押せない
                if e.has_audio {
                    e.mute = !e.mute;
                    if let Some(en) = &e.engine {
                        unsafe {
                            let _ = en.SetMuted(e.mute || SILENT.load(Ordering::Relaxed));
                        }
                    }
                }
            });
            refresh(hwnd);
        }
        Btn::DragOut => drag_file_out(hwnd),
        Btn::Save => save(hwnd, After::Close),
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
        e.frame = probe.frame_dur as f64 / 1e7;
        e.mute = false;
        e.duration = 0.0;
        e.trim = Trim::whole(0);
        e.copy = None;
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
    // 書き出している間は、受けない
    if with(hwnd, |e| e.busy()) != Some(false) {
        return;
    }
    if !app::is_video(&path) {
        editor::open_or_report(&path, None);
        return;
    }
    win::bring_to_front(hwnd);
    if confirm_discard(hwnd, After::Open(path.clone())) {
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
                    // コマの数がわかった（変わった）ら、範囲を「切らない」にする
                    let whole = Trim::of(d, e.frame);
                    if whole.count != e.trim.count {
                        e.trim = whole;
                    }
                }
                e.relayout(hwnd);
            });
        }
        MF_MEDIA_ENGINE_EVENT_SEEKED => {
            with(hwnd, |e| {
                // 待たせていた移動があれば、行く
                if let Some(t) = e.pending_seek.take() {
                    e.seek(t);
                } else if e.play_after_seek {
                    // 開始のコマが出た。ここから、範囲の中を再生する
                    e.start_range_play();
                }
            });
        }
        MF_MEDIA_ENGINE_EVENT_TIMELINE_MARKER => {
            // 範囲の中の再生が、終了の手前まで来た
            with(hwnd, |e| e.end_range_play());
        }
        MF_MEDIA_ENGINE_EVENT_ENDED => {
            with(hwnd, |e| e.stop_range_play());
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
                // 書き出している途中なら、やめる（書きかけのファイルを残さない）
                if let Some(job) = e.borrow_mut().job.take() {
                    job.stop();
                }
                WINDOWS.with(|w| w.borrow_mut().retain(|h| *h != hwnd.0 as isize));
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
            let cursor = with(hwnd, |e| {
                if e.busy() {
                    IDC_ARROW
                } else if e.grab.is_some() || e.handle_at((p.x, p.y)).is_some() {
                    IDC_SIZEWE
                } else if contains(&e.lay.seek, (p.x, p.y)) && e.duration > 0.0 {
                    IDC_HAND
                } else {
                    IDC_ARROW
                }
            })
            .unwrap_or(IDC_ARROW);
            SetCursor(LoadCursorW(None, cursor).ok());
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
            with(hwnd, |e| {
                let Some(en) = e.engine.clone() else { return };
                // 位置を変えた知らせが来なかったときの備え
                if e.play_after_seek && e.pending_seek.is_none() && !en.IsSeeking().as_bool() {
                    e.start_range_play();
                }
                // 止める印の知らせが来なかったときの備え: 終了のコマに入ったら、止める
                if e.range_play && en.GetCurrentTime() >= e.trim.last as f64 * e.frame {
                    e.end_range_play();
                }
            });
            // 再生の位置が進んだら、下の段を描き直す。書き出している間は、進み具合も
            let (changed, busy) = with(hwnd, |e| (e.playing() || e.shown != e.time_text(), e.busy())).unwrap_or((false, false));
            if busy {
                redraw(hwnd);
            } else if changed {
                if let Some(r) = with(hwnd, |e| RECT { left: 0, top: e.stage(hwnd).bottom, right: i32::MAX / 2, bottom: i32::MAX / 2 }) {
                    let _ = InvalidateRect(Some(hwnd), Some(&r), false);
                }
            }
            LRESULT(0)
        }
        WM_JOB_DONE => {
            on_job_done(hwnd);
            LRESULT(0)
        }
        WM_ENGINE => {
            on_engine_event(hwnd, wp.0 as u32, lp.0);
            LRESULT(0)
        }
        WM_VIEW_CLICK => {
            with(hwnd, |e| {
                if !e.busy() {
                    e.toggle_play();
                }
            });
            redraw(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lparam_xy(lp);
            if with(hwnd, |e| e.busy()) != Some(false) {
                return LRESULT(0);
            }
            let btn = with(hwnd, |e| e.button_at(p)).flatten();
            if let Some(b) = btn {
                press_button(hwnd, b);
                return LRESULT(0);
            }
            // 切り抜きのつまみ: つかんで、ドラッグで動かす。動画は、つまみのコマを出す
            let grabbed = with(hwnd, |e| {
                let Some(h) = e.handle_at(p) else { return false };
                e.pause();
                e.grab = Some((h, e.handle_x(h) - p.0));
                e.show_frame(match h {
                    Handle::Start => e.trim.first,
                    Handle::End => e.trim.last,
                });
                true
            });
            if grabbed == Some(true) {
                SetCapture(hwnd);
                redraw(hwnd);
                return LRESULT(0);
            }
            // 位置のバー: 押した所へ行き、そのままドラッグで動かせる
            let started = with(hwnd, |e| {
                if !contains(&e.lay.seek, p) || e.duration <= 0.0 || e.engine.is_none() {
                    return false;
                }
                e.resume = e.playing();
                e.pause();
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
                if let Some((h, dx)) = e.grab {
                    e.drag_handle(h, p.0 + dx);
                    e.place_tips(hwnd);
                    return true;
                }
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
                let h = with(hwnd, |e| {
                    if e.busy() {
                        return None;
                    }
                    e.button_at(p).map(Hover::Btn).or_else(|| e.handle_at(p).map(Hover::Handle)).or_else(|| contains(&e.lay.seek, p).then_some(Hover::Seek))
                })
                .flatten();
                set_hover(hwnd, h);
                track_leave(hwnd, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if matches!(with(hwnd, |e| e.hover).flatten(), Some(Hover::Btn(_) | Hover::Seek | Hover::Handle(_))) {
                set_hover(hwnd, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            // つまみと、位置のバーの、ドラッグの終わり
            let ended = with(hwnd, |e| {
                if e.grab.take().is_some() {
                    e.place_tips(hwnd);
                    return Some(true);
                }
                let t = e.seeking.take()?;
                // 指していた位置が、次の表示まで出つづけるように
                if e.pending_seek.is_none() && e.engine.as_ref().is_some_and(|en| en.IsSeeking().as_bool()) {
                    e.pending_seek = Some(t);
                }
                // 再生していたら、続ける。範囲を動かしてあって、範囲の外へ行ったときは、止めたまま
                // （続けると開始へ飛んで、押した所が見られない）
                if e.resume {
                    if e.trim.is_whole() {
                        if let Some(en) = &e.engine {
                            let _ = en.Play();
                        }
                    } else if play_from(e.pos_frame(), &e.trim).is_none() {
                        e.start_range_play();
                    }
                }
                Some(false)
            })
            .flatten();
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
            match ended {
                // 範囲が変わったかもしれない（タイトルの印）
                Some(true) => refresh(hwnd),
                Some(false) => redraw(hwnd),
                None => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let busy = with(hwnd, |e| e.busy()) != Some(false);
            match (ctrl, VIRTUAL_KEY(wp.0 as u16)) {
                // 書き出している間の Esc は、やめる
                (false, VK_ESCAPE) if busy => {
                    with(hwnd, |e| {
                        if let Some(j) = &e.job {
                            j.cancel.store(true, Ordering::SeqCst);
                        }
                    });
                }
                (true, k) if k.0 == b'W' as u16 => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                (false, VK_ESCAPE) => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                // 書き出している間は、ほかのキーを受けない
                _ if busy => {}
                (true, k) if k.0 == b'S' as u16 => save(hwnd, After::Stay),
                (false, VK_SPACE) => {
                    with(hwnd, |e| e.toggle_play());
                    redraw(hwnd);
                }
                // ← →: 1 コマ。Shift を押しながらで 1 秒
                (false, VK_LEFT | VK_RIGHT) => {
                    with(hwnd, |e| {
                        let n = if shift { (1.0 / e.frame.max(1e-6)).round() as i64 } else { 1 };
                        e.step(if wp.0 as u16 == VK_LEFT.0 { -n } else { n });
                    });
                    redraw(hwnd);
                }
                // I: いまの位置を開始に。O: 終了に
                (false, k) if k.0 == b'I' as u16 || k.0 == b'O' as u16 => {
                    with(hwnd, |e| {
                        if e.mark(if k.0 == b'I' as u16 { Handle::Start } else { Handle::End }) {
                            e.pause();
                            e.place_tips(hwnd);
                        }
                    });
                    refresh(hwnd);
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
            if with(hwnd, |e| e.busy()) == Some(true) {
                // 聞いている間に、書き終わることもある
                if message(hwnd, "書き出している途中。やめる？", MB_YESNO | MB_ICONQUESTION) == IDYES {
                    with(hwnd, |e| {
                        if let Some(j) = &e.job {
                            j.cancel.store(true, Ordering::SeqCst);
                        }
                    });
                }
                return LRESULT(0);
            }
            if confirm_discard(hwnd, After::Close) {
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
                // 渡す写しができている（ここからドラッグできる）
                Btn::DragOut if e.cut().reencodes() && e.copy_ready().is_some() => Some(if hovered { C_SAVE_HOVER } else { C_ON }),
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
        // 位置のバー: 線、範囲、進んだ分、切り抜きのつまみ、再生の位置の丸
        let (tx, ty, tw, th) = (f(track.left), f(track.top), f(track.right - track.left), f(track.bottom - track.top));
        if let Some(j) = &e.job {
            // 書き出している間は、進み具合の線にする
            let done = j.progress.load(Ordering::Relaxed).min(1000) as f32 / 1000.0;
            g.fill_round(tx, ty, tw, th, th / 2.0, argb(C_SAVE));
            g.fill_round(tx, ty, (tw * done).max(th), th, th / 2.0, argb(C_FG));
        } else {
            let trimmed = !e.trim.is_whole() && e.duration > 0.0;
            let (sx, ex) = (f(e.handle_x(Handle::Start)), f(e.handle_x(Handle::End)));
            if trimmed {
                // 範囲の外は暗く、中は明るく
                g.fill_round(tx, ty, tw, th, th / 2.0, argb(0x242424));
                g.fill_round(sx, ty, (ex - sx).max(1.0), th, 0.0, argb(0x5a5a5e));
            } else {
                g.fill_round(tx, ty, tw, th, th / 2.0, argb(C_SAVE));
            }
            if e.duration > 0.0 {
                let kx = f(x_at(pos, track.left, track.right, e.duration));
                if trimmed {
                    // 進んだ分は、範囲の中だけ
                    let to = kx.min(ex);
                    if to > sx {
                        g.fill_round(sx, ty, to - sx, th, 0.0, argb(C_FG));
                    }
                } else {
                    g.fill_round(tx, ty, (kx - tx).max(th), th, th / 2.0, argb(C_FG));
                }
                if e.can_trim() {
                    for h in [Handle::Start, Handle::End] {
                        let r = e.handle_rect(h);
                        let moved = match h {
                            Handle::Start => e.trim.first > 0,
                            Handle::End => e.trim.last < e.trim.count - 1,
                        };
                        let active = e.grab.is_some_and(|(g, _)| g == h) || e.hover == Some(Hover::Handle(h));
                        let grow = if active { uf(1.0) } else { 0.0 };
                        let color = if moved { C_TRIM } else if active { C_FG } else { C_MUTED };
                        g.fill_round(f(r.left) - grow, f(r.top) - grow, f(r.right - r.left) + grow * 2.0, f(r.bottom - r.top) + grow * 2.0, uf(1.5), argb(color));
                    }
                }
                let big = e.seeking.is_some() || e.hover == Some(Hover::Seek);
                g.fill_circle(kx, ty + th / 2.0, uf(if big { 7.0 } else { 5.5 }), argb(0xffffff));
            }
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
    // 動画の下の説明: 切り抜きの範囲、保存するとどうなるか、進み具合、再生できないとき
    if let Some((t, color)) = e.note() {
        let m = u(MARGIN);
        let at = RECT { left: stage.left + m, top: (v.y + v.h).min(stage.bottom - m), right: stage.right - m, bottom: stage.bottom };
        if at.bottom - at.top >= u(14) {
            text(back, e.font_small, color, &t, at, DT_CENTER | DT_END_ELLIPSIS);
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
            frame: probe.frame_dur as f64 / 1e7,
            mute: false,
            trim: Trim::whole(0),
            grab: None,
            range_play: false,
            play_after_seek: false,
            job: None,
            copy: None,
            engine: None,
            view: HWND::default(),
            duration: 0.0,
            seeking: None,
            resume: false,
            pending_seek: None,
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
        WINDOWS.with(|w| w.borrow_mut().push(hwnd.0 as isize));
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

/// 書き出している途中の編集画面があれば、やめさせる（アプリを終了するとき。書きかけのファイルを残さない）
pub fn stop_jobs() {
    for h in WINDOWS.with(|w| w.borrow().clone()) {
        if let Some(job) = with(HWND(h as *mut _), |e| e.job.take()).flatten() {
            job.stop();
        }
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
    pub path: PathBuf,
    pub duration: f64,
    pub position: f64,
    pub playing: bool,
    pub has_audio: bool,
    pub mute: bool,
    pub dirty: bool,
    pub error: Option<String>,
    /// 切り抜きの範囲と、1 コマの長さ（秒）
    pub trim: Trim,
    pub frame: f64,
    /// 書き出している途中か
    pub busy: bool,
    /// ドラッグで渡す写しが、できているか
    pub copy_ready: bool,
}

pub fn status(hwnd: HWND) -> Option<Status> {
    with(hwnd, |e| Status {
        path: e.path.clone(),
        duration: e.duration,
        position: e.position(),
        playing: e.playing(),
        has_audio: e.has_audio,
        mute: e.mute,
        dirty: e.dirty(),
        error: e.error.clone(),
        trim: e.trim,
        frame: e.frame,
        busy: e.busy(),
        copy_ready: e.copy_ready().is_some(),
    })
}

/// 試験用: 切り抜きのつまみの、つかめる所（スクリーンの座標）。名前は "start"、"end"
pub fn handle_on_screen(hwnd: HWND, name: &str) -> Option<(i32, i32)> {
    let r = with(hwnd, |e| e.handle_rect(if name == "start" { Handle::Start } else { Handle::End }))?;
    Some(on_screen(hwnd, r))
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

    const F: f64 = 0.0333333;

    #[test]
    fn trim_starts_whole() {
        let t = Trim::of(10.0, F);
        assert_eq!((t.first, t.last, t.count), (0, 299, 300));
        assert!(t.is_whole());
        // 長さがまだわからない
        assert_eq!(Trim::of(0.0, F), Trim::whole(0));
        assert!(Trim::whole(0).is_whole());
        // 1 コマより短い動画も、1 コマ
        assert_eq!(Trim::of(0.01, F).count, 1);
        // 切らなければ、そのまま写す頼みになる
        assert_eq!(t.cut(F, true), mp4::Cut::whole(true));
        assert_eq!(t.cut(F, false), mp4::Cut::whole(false));
        assert_eq!((t.start_secs(F), t.end_secs(F, 10.0)), (0.0, 10.0));
    }

    #[test]
    fn handles_stop_at_the_shortest_length() {
        let min = Trim::min_frames(F);
        assert_eq!(min, 3);
        assert_eq!(Trim::min_frames(1.0 / 60.0), 6);
        assert_eq!(Trim::min_frames(1.0 / 24.0), 3);
        let mut t = Trim::of(10.0, F);
        assert!(t.set_first(70, min, true));
        assert!(t.set_last(225, min, true));
        assert_eq!((t.first, t.last), (70, 225));
        assert!(!t.is_whole());
        // ドラッグ: 終了を越えない。開始を越えない。端で止まる
        assert!(t.set_first(999, min, true));
        assert_eq!(t.first, 223);
        assert!(!t.set_last(0, min, true));
        assert_eq!(t.last, 225);
        assert!(t.set_first(-5, min, true));
        assert_eq!(t.first, 0);
        assert!(t.set_last(999, min, true));
        assert_eq!(t.last, 299);
        assert!(t.is_whole());
        // 同じ所へは、変わらない
        assert!(!t.set_first(0, min, true));
        // I と O: 越えるときは、動かさない
        let mut t = Trim { first: 100, last: 200, count: 300 };
        assert!(!t.set_first(199, min, false));
        assert!(!t.set_last(101, min, false));
        assert!(!t.set_first(-1, min, false));
        assert!(!t.set_last(300, min, false));
        assert_eq!((t.first, t.last), (100, 200));
        assert!(t.set_first(198, min, false));
        assert!(!t.set_last(200, min, false));
        assert_eq!((t.first, t.last), (198, 200));
        // いちばん短い長さより短い動画では、動かせない
        let mut short = Trim::whole(2);
        assert!(!short.set_first(1, min, true));
        assert!(!short.set_last(0, min, true));
        assert!(short.is_whole());
        let mut unknown = Trim::whole(0);
        assert!(!unknown.set_first(1, min, true));
        assert!(!unknown.set_last(5, min, true));
    }

    #[test]
    fn trim_asks_for_frame_centers() {
        let t = Trim { first: 70, last: 225, count: 300 };
        let c = t.cut(F, true);
        // 70 番のコマ（2.3333〜2.3667 秒）のまん中と、225 番のコマ（7.5〜7.5333 秒）のまん中
        assert!((c.start - 23_500_000).abs() < 1000, "{}", c.start);
        assert!((c.end - 75_166_000).abs() < 1000, "{}", c.end);
        assert!(c.keep_audio && c.reencodes());
        // 終わりだけを切るときは、頭は 0 のまま（そのまま写す）
        let c = Trim { first: 0, last: 225, count: 300 }.cut(F, false);
        assert_eq!(c.start, 0);
        assert!(!c.reencodes() && !c.keep_audio);
        // 開始だけを切るときは、終わりまで
        assert_eq!(Trim { first: 70, last: 299, count: 300 }.cut(F, true).end, i64::MAX);
        // つまみの位置は、コマの境目
        assert!((t.start_secs(F) - 70.0 * F).abs() < 1e-9);
        assert!((t.end_secs(F, 10.0) - 226.0 * F).abs() < 1e-9);
        // まん中の時刻は、そのコマの中
        for n in [0, 1, 70, 141, 299] {
            assert_eq!(frame_at(frame_center(n, F), F, 300), n);
        }
        assert_eq!(frame_at(99.0, F, 300), 299);
        assert_eq!(frame_at(-1.0, F, 300), 0);
    }

    #[test]
    fn dragging_a_handle_picks_the_frame_at_the_edge() {
        // 開始を 2.34 秒へ: 70 番のコマの頭（2.333）がいちばん近いので、70 番から
        assert_eq!(handle_frame(Handle::Start, 2.34, F), 70);
        assert_eq!(handle_frame(Handle::Start, 0.0, F), 0);
        // 終了を 7.53 秒へ: 225 番のコマの終わり（7.533）がいちばん近いので、225 番まで
        assert_eq!(handle_frame(Handle::End, 7.53, F), 225);
        assert_eq!(handle_frame(Handle::End, 10.0, F), 299);
        // つまみの位置から戻すと、同じコマ
        let t = Trim { first: 70, last: 225, count: 300 };
        assert_eq!(handle_frame(Handle::Start, t.start_secs(F), F), 70);
        assert_eq!(handle_frame(Handle::End, t.end_secs(F, 10.0), F), 225);
    }

    #[test]
    fn which_handle_is_grabbed() {
        // 開始は x = 100、終了は x = 300。外側へ 10、内側へ 3 まで
        let g = |x| grab_at(x, 100, 300, 10, 3);
        assert_eq!(g(100), Some(Handle::Start));
        assert_eq!(g(90), Some(Handle::Start));
        assert_eq!(g(103), Some(Handle::Start));
        assert_eq!(g(89), None);
        assert_eq!(g(104), None);
        assert_eq!(g(200), None);
        assert_eq!(g(297), Some(Handle::End));
        assert_eq!(g(310), Some(Handle::End));
        assert_eq!(g(311), None);
        // 2 つが近いとき: 近い方。同じ近さなら、左が開始、右が終了
        let g = |x| grab_at(x, 100, 104, 10, 3);
        assert_eq!(g(95), Some(Handle::Start));
        assert_eq!(g(101), Some(Handle::Start));
        assert_eq!(g(102), Some(Handle::End));
        assert_eq!(g(103), Some(Handle::End));
        assert_eq!(g(110), Some(Handle::End));
        // 同じ所にあるとき: 左から押せば開始、右から押せば終了
        let g = |x| grab_at(x, 100, 100, 10, 3);
        assert_eq!(g(98), Some(Handle::Start));
        assert_eq!(g(102), Some(Handle::End));
    }

    #[test]
    fn play_starts_inside_the_range() {
        let t = Trim { first: 70, last: 225, count: 300 };
        assert_eq!(stop_frame(&t), 221);
        // 範囲の中なら、いまの位置から
        assert_eq!(play_from(70, &t), None);
        assert_eq!(play_from(150, &t), None);
        assert_eq!(play_from(220, &t), None);
        // 範囲の外と、終了の所からは、開始から
        assert_eq!(play_from(0, &t), Some(70));
        assert_eq!(play_from(69, &t), Some(70));
        assert_eq!(play_from(221, &t), Some(70));
        assert_eq!(play_from(225, &t), Some(70));
        assert_eq!(play_from(299, &t), Some(70));
        // ごく短い範囲でも、印は開始より後ろ
        let short = Trim { first: 70, last: 72, count: 300 };
        assert_eq!(stop_frame(&short), 71);
        assert_eq!(play_from(70, &short), None);
        assert_eq!(play_from(71, &short), Some(70));
    }

    #[test]
    fn range_times_show_tenths() {
        assert_eq!(clock_tenths(0.0), "0:00.0");
        assert_eq!(clock_tenths(2.34), "0:02.3");
        assert_eq!(clock_tenths(59.96), "1:00.0");
        assert_eq!(clock_tenths(754.25), "12:34.3");
        assert_eq!(clock_tenths(-1.0), "0:00.0");
    }

    #[test]
    fn temp_file_is_next_to_the_video() {
        let t = temp_path(Path::new(r"D:\動画\2026-12-25 101500.mp4"));
        assert_eq!(t.parent(), Some(Path::new(r"D:\動画")));
        let name = t.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(".2026-12-25 101500.mp4.") && name.ends_with(".tmp"), "{}", name);
    }
}
