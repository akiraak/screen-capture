//! 範囲の中の再生の試作（docs/plans/archive/video-trim.md の Step 2）。再生の部品（Media Engine）で確かめる:
//! - 止めたまま位置を変えたとき、その時刻を含むコマが出るか（切り抜きの「つまみで見えているコマ」と合うか）
//! - 終了で再生を止めたとき、終了より後のコマが画面に出ないか（止め方を 3 つ比べる）
//! - 再生の部品が動画を開いたまま、同じ動画を読んで切り抜けるか
//!
//! 画面に、試験用の動画の小さいウィンドウを出す（音は出さない。マウスとキーは使わない）。
//! 動画のコマの番号は、画面に出ている絵から読む（cut.rs の、左上の白黒の四角）。

use std::cell::RefCell;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::{implement, w, Interface, BSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::common::Res;
use crate::cut;

const WM_ENGINE: u32 = WM_APP + 1;
const W: i32 = 640;
const H: i32 = 360;

#[implement(IMFMediaEngineNotify)]
struct Notify {
    hwnd: isize,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows::core::Result<()> {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_ENGINE, WPARAM(event as usize), LPARAM(param1 as isize));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Events {
    loaded: bool,
    seeked: bool,
    marker: bool,
    error: Option<isize>,
}

thread_local! {
    static EVENTS: RefCell<Events> = RefCell::new(Events::default());
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ENGINE {
        let ev = wp.0 as i32;
        EVENTS.with(|e| {
            let mut e = e.borrow_mut();
            if ev == MF_MEDIA_ENGINE_EVENT_LOADEDDATA.0 {
                e.loaded = true;
            } else if ev == MF_MEDIA_ENGINE_EVENT_SEEKED.0 {
                e.seeked = true;
            } else if ev == MF_MEDIA_ENGINE_EVENT_TIMELINE_MARKER.0 {
                e.marker = true;
            } else if ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 {
                e.error = Some(lp.0);
            }
        });
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// たまっているメッセージを処理する
fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

/// cond が true になるまで待つ（メッセージを処理しながら）。間に合わなければ false
fn wait(ms: u64, cond: impl Fn(&Events) -> bool) -> bool {
    let t = Instant::now();
    loop {
        pump();
        if EVENTS.with(|e| cond(&e.borrow())) {
            return true;
        }
        if t.elapsed() > Duration::from_millis(ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn rest(ms: u64) {
    wait(ms, |_| false);
}

/// 画面に出ている動画の、コマの番号を読む（child の左上の帯を撮る）
fn frame_on_screen(child: HWND) -> Option<i64> {
    let (w, h) = (W, 32);
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(child, &mut r);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old = SelectObject(mem, dib.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
        let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
        let n = cut::frame_number(px, w);
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        n
    }
}

thread_local! {
    /// 位置を変えた知らせ（SEEKED）から、絵が変わるまでの、いちばん長かった時間（ミリ秒）
    static WORST_LAG: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

/// 止めたまま t へ行き、出ているコマの番号を返す。
/// 位置を変えた知らせ（SEEKED）のあと、絵が画面に出るまで少しかかるので、絵が 0.3 秒変わらなくなるまで待つ
fn seek_and_read(engine: &IMFMediaEngine, child: HWND, t: f64) -> Option<i64> {
    unsafe {
        EVENTS.with(|e| e.borrow_mut().seeked = false);
        let _ = engine.SetCurrentTime(t);
        wait(3000, |e| e.seeked);
        let begin = Instant::now();
        let mut last = frame_on_screen(child);
        let mut changed = Instant::now();
        let mut lag = 0.0;
        while begin.elapsed() < Duration::from_millis(2000) && changed.elapsed() < Duration::from_millis(300) {
            rest(5);
            let n = frame_on_screen(child);
            if n != last {
                last = n;
                changed = Instant::now();
                lag = begin.elapsed().as_secs_f64() * 1000.0;
            }
        }
        WORST_LAG.with(|w| w.set(w.get().max(lag)));
        last
    }
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    /// 再生の部品の印（SetTimelineMarkerTimer）。lead は、印を終了の何秒手前に置くか
    Marker { lead: f64 },
    /// ms ミリ秒ごとに、いまの位置を見る
    Poll { ms: u64, lead: f64 },
}

/// start から再生して、end で止める。返すのは（再生中に画面に出た、いちばん後のコマ。止めて終了へ戻したあとに出ているコマ。止めた合図から何ミリ秒で止まったか）
fn play_range(engine: &IMFMediaEngine, child: HWND, start: f64, end: f64, back_to: f64, how: Stop) -> (Option<i64>, Option<i64>, f64) {
    unsafe {
        let _ = engine.Pause();
        seek_and_read(engine, child, start);
        let ex: Option<IMFMediaEngineEx> = engine.cast().ok();
        EVENTS.with(|e| e.borrow_mut().marker = false);
        if let (Stop::Marker { lead }, Some(ex)) = (how, &ex) {
            let _ = ex.SetTimelineMarkerTimer(end - lead);
        }
        let _ = engine.Play();
        let begin = Instant::now();
        let mut checked = Instant::now();
        let mut max_seen: Option<i64> = None;
        let mut see = |child: HWND| {
            if let Some(n) = frame_on_screen(child) {
                max_seen = Some(max_seen.map_or(n, |m: i64| m.max(n)));
            }
        };
        let mut fired_at = 0.0;
        loop {
            pump();
            see(child);
            let fire = match how {
                Stop::Marker { .. } => EVENTS.with(|e| e.borrow().marker),
                Stop::Poll { ms, lead } => {
                    if checked.elapsed() >= Duration::from_millis(ms) {
                        checked = Instant::now();
                        engine.GetCurrentTime() >= end - lead
                    } else {
                        false
                    }
                }
            };
            if fire {
                fired_at = engine.GetCurrentTime();
                let _ = engine.Pause();
                break;
            }
            if begin.elapsed() > Duration::from_secs_f64(end - start + 4.0) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // 止めたあとも、しばらく画面を見る（止める合図のあとに出るコマがあるか）
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(300) {
            pump();
            see(child);
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(ex) = &ex {
            let _ = ex.CancelTimelineMarkerTimer();
        }
        // 終了のコマへ戻す
        let last = seek_and_read(engine, child, back_to);
        (max_seen, last, (fired_at - end) * 1000.0)
    }
}

pub fn run(dir: &Path) -> Res<bool> {
    let src = dir.join("range-src.mp4");
    cut::make(&src, W as u32, H as u32, 10.0, true)?;
    let mut ok = true;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        timeBeginPeriod(1);
        let class = w!("video-proto-range");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: GetModuleHandleW(None).unwrap_or_default().into(), lpszClassName: class, hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), ..Default::default() };
        RegisterClassW(&wc);
        // じゃまにならないよう、画面の右下に出す
        let (sx, sy) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let parent = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class, w!("video-proto range"), WS_POPUP | WS_CLIPCHILDREN, sx - W - 40, sy - H - 100, W, H, None, None, None, None)?;
        let child = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_CHILD | WS_VISIBLE, 0, 0, W, H, Some(parent), None, None, None)?;
        let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);

        let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.unwrap();
        let notify: IMFMediaEngineNotify = Notify { hwnd: parent.0 as isize }.into();
        attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
        attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, child.0 as u64)?;
        let engine = factory.CreateInstance(0, &attrs)?;
        engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
        engine.SetMuted(true)?;
        engine.SetSource(&BSTR::from(src.to_string_lossy().as_ref()))?;
        engine.Load()?;
        if !wait(8000, |e| e.loaded || e.error.is_some()) || EVENTS.with(|e| e.borrow().error.is_some()) {
            println!("NG 動画を読み込めない");
            ok = false;
        } else {
            let fps = cut::FPS as f64;
            // 1. 止めたまま位置を変える: その時刻を含むコマが出るか
            println!("[1] 止めたまま位置を変えたとき、出ているコマ");
            for t in [2.35, 7.52, 4.7, 0.0, 9.95, 3.0] {
                let got = seek_and_read(&engine, child, t);
                let want = (t * fps + 1e-6).floor() as i64;
                let good = got == Some(want);
                ok &= good;
                println!("    {} {:.4} 秒 → {:?} 番（その時刻を含むコマは {} 番）", if good { "OK" } else { "NG" }, t, got, want);
            }
            // コマの境目（141 番は 4.7000 秒から）の近く: どこで切り替わるか
            let mut line = Vec::new();
            for ms in [-33.0, -25.0, -17.0, -10.0, -5.0, -2.0, -1.0, -0.5, -0.1, 0.0, 0.1, 5.0, 16.0] {
                // いつも同じ所から行く（近い所への移動を、はしょらないように）
                seek_and_read(&engine, child, 1.0);
                let got = seek_and_read(&engine, child, 4.7 + ms / 1000.0);
                line.push(format!("{:+} ms → {}", ms, got.map_or("?".into(), |n| n.to_string())));
            }
            println!("    141 番のコマの頭（4.7 秒）から: {}", line.join("、"));
            // コマのまん中を指せば、いつもそのコマが出るか
            let mut good = true;
            for n in [0i64, 1, 70, 138, 139, 140, 141, 225, 298, 299] {
                seek_and_read(&engine, child, 1.0);
                let got = seek_and_read(&engine, child, (n as f64 + 0.5) / fps);
                good &= got == Some(n);
                if got != Some(n) {
                    println!("    NG {} 番のまん中を指したら {:?} 番", n, got);
                }
            }
            ok &= good;
            println!("    {} コマのまん中の時刻を指すと、そのコマが出る（10 か所）", if good { "OK" } else { "NG" });
            // 2. 範囲の中の再生: 終了で止める
            println!("[2] 2.35 秒から再生して、4.6 秒（138 番のコマ）で止める。止めたあと、138 番のまん中へ行く");
            let (start, end) = (2.35, 4.6);
            let end_frame = (end * fps + 1e-6).floor() as i64;
            let frame = 1.0 / fps;
            let back_to = (end_frame as f64 + 0.5) / fps;
            let mut cases: Vec<(String, Stop, usize)> = vec![("0.1 秒ごとに位置を見る（いまの編集画面と同じ）".into(), Stop::Poll { ms: 100, lead: 0.0 }, 3), ("再生の部品の印を、終了に置く".into(), Stop::Marker { lead: 0.0 }, 3)];
            for k in [2.0, 3.0, 4.0] {
                cases.push((format!("再生の部品の印を、{} コマ手前に置く", k), Stop::Marker { lead: frame * k }, 10));
            }
            for (name, how, times) in cases {
                let mut line = Vec::new();
                let mut lasts = Vec::new();
                for _ in 0..times {
                    let (seen, last, _) = play_range(&engine, child, start, end, back_to, how);
                    line.push(seen.map_or("?".into(), |s| format!("{:+}", s - end_frame)));
                    lasts.push(last);
                }
                let back_ok = lasts.iter().all(|l| *l == Some(end_frame));
                println!("    {}: 終了を過ぎて出たコマ {}。止めたあとに出ているコマは 138 番: {}", name, line.join(" "), back_ok);
            }
            println!("    位置を変えた知らせから、絵が画面に出るまで: いちばん長くて {:.0} ミリ秒", WORST_LAG.with(|w| w.get()));
            // 3. 再生の部品が開いたまま、同じ動画を切り抜く
            println!("[3] 再生の部品が動画を開いたまま、切り抜く");
            for (name, reencode) in [("そのまま写す", false), ("圧縮し直す", true)] {
                let dst = dir.join("range-cut.mp4");
                let o = cut::CutOptions { start: if reencode { 23_500_000 } else { 0 }, end: 75_200_000, reencode, on_gpu: true, keep_audio: true, processing: true, bitrate_scale: 1.0 };
                match cut::cut(&src, &dst, &o) {
                    Ok(st) => println!("    OK {}: 絵 {} コマ、{:.2} 秒", name, st.frames, st.secs),
                    Err(e) => {
                        println!("    NG {}: {}", name, e);
                        ok = false;
                    }
                }
                let _ = std::fs::remove_file(&dst);
            }
            // 切り抜いたあとも、再生の部品は動くか
            let got = seek_and_read(&engine, child, 5.0);
            println!("    {} 切り抜いたあと、5 秒へ行くと {:?} 番（150 番のはず）", if got == Some(150) { "OK" } else { "NG" }, got);
            ok &= got == Some(150);
        }
        let _ = engine.Shutdown();
        drop(engine);
        let _ = DestroyWindow(parent);
        timeEndPeriod(1);
    }
    let _ = std::fs::remove_file(&src);
    Ok(ok)
}
