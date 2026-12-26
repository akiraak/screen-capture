//! 再生の試作（Media Foundation の Media Engine）。親のウィンドウの中の子ウィンドウに、動画を出す。
//! 動画の編集画面で使えるか（再生、一時停止、位置を変える、音を消す、閉じたあとにファイルを入れ替えられるか）を確かめる。

use std::path::Path;
use std::time::Instant;

use windows::core::{implement, w, Interface, BSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::common::Res;

const WM_ENGINE: u32 = WM_APP + 1;

#[implement(IMFMediaEngineNotify)]
struct Notify {
    hwnd: isize,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows::core::Result<()> {
        // 別のスレッドから呼ばれる。ウィンドウのスレッドに渡す
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_ENGINE, WPARAM(event as usize), LPARAM(param1 as isize));
        }
        Ok(())
    }
}

struct State {
    engine: Option<IMFMediaEngine>,
    child: HWND,
    begin: Instant,
    step: u32,
    path: std::path::PathBuf,
    ok: bool,
}

fn event_name(e: u32) -> String {
    let names = [
        (MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, "LOADEDMETADATA"),
        (MF_MEDIA_ENGINE_EVENT_LOADEDDATA, "LOADEDDATA"),
        (MF_MEDIA_ENGINE_EVENT_CANPLAY, "CANPLAY"),
        (MF_MEDIA_ENGINE_EVENT_PLAYING, "PLAYING"),
        (MF_MEDIA_ENGINE_EVENT_SEEKED, "SEEKED"),
        (MF_MEDIA_ENGINE_EVENT_ENDED, "ENDED"),
        (MF_MEDIA_ENGINE_EVENT_ERROR, "ERROR"),
        (MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, "FIRSTFRAMEREADY"),
        (MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE, "DURATIONCHANGE"),
    ];
    names.iter().find(|n| n.0 .0 as u32 == e).map(|n| n.1.to_string()).unwrap_or_else(|| format!("{}", e))
}

/// 画面の r に出ている色の種類を数える（動画が描かれているかを見る）
fn colors_on_screen(r: RECT) -> usize {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(mem, dib.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
        let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
        let set: std::collections::HashSet<u32> = px.iter().map(|p| p & 0xf0f0f0).collect();
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        set.len()
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let st = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if st.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let st = &mut *st;
    let secs = st.begin.elapsed().as_secs_f64();
    match msg {
        WM_ENGINE => {
            let Some(e) = &st.engine else { return LRESULT(0) };
            let ev = wp.0 as u32;
            println!("  {:.2} 秒: {}", secs, event_name(ev));
            if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32 {
                let (mut cx, mut cy) = (0, 0);
                let _ = e.GetNativeVideoSize(Some(&mut cx), Some(&mut cy));
                println!("  長さ {:.3} 秒、大きさ {}x{}、絵 {}、音 {}", e.GetDuration(), cx, cy, e.HasVideo().as_bool(), e.HasAudio().as_bool());
                // 試作では音を出さない（消音での再生も、編集画面の「音を消す」で使う）
                let _ = e.SetMuted(true);
                let _ = e.Play();
            }
            if ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
                println!("  エラー {} {:#x}", lp.0, 0);
                st.ok = false;
                PostQuitMessage(0);
            }
            if ev == MF_MEDIA_ENGINE_EVENT_SEEKED.0 as u32 {
                println!("  位置を変えたあと: {:.3} 秒", e.GetCurrentTime());
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let Some(e) = st.engine.clone() else { return LRESULT(0) };
            if st.step == 0 && secs > 2.0 {
                st.step = 1;
                let mut r = RECT::default();
                let _ = GetWindowRect(st.child, &mut r);
                let colors = colors_on_screen(r);
                println!("  {:.2} 秒: 再生の位置 {:.3} 秒、止まっている {}、消音 {}、画面に出ている色の種類 {}", secs, e.GetCurrentTime(), e.IsPaused().as_bool(), e.GetMuted().as_bool(), colors);
                st.ok &= colors > 8 && e.GetCurrentTime() > 0.5;
                let _ = e.Pause();
                let _ = e.SetCurrentTime(1.0);
            } else if st.step == 1 && secs > 3.0 {
                st.step = 2;
                let t = e.GetCurrentTime();
                println!("  {:.2} 秒: 止めたまま。位置 {:.3} 秒、止まっている {}", secs, t, e.IsPaused().as_bool());
                st.ok &= (t - 1.0).abs() < 0.2 && e.IsPaused().as_bool();
                let _ = e.Play();
            } else if st.step == 2 && secs > 4.0 {
                st.step = 3;
                println!("  {:.2} 秒: もう一度再生。位置 {:.3} 秒", secs, e.GetCurrentTime());
                st.ok &= e.GetCurrentTime() > 1.5;
                // 閉じる。そのあと、ファイルを入れ替えられること（保存で、音を消した MP4 に入れ替えるため）
                let _ = e.Shutdown();
                st.engine = None;
                let tmp = st.path.with_extension("renamed.mp4");
                let r = std::fs::rename(&st.path, &tmp).and_then(|_| std::fs::rename(&tmp, &st.path));
                println!("  閉じたあとにファイルの名前を変えられる: {:?}", r.is_ok());
                st.ok &= r.is_ok();
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub fn play(path: &Path) -> Res<bool> {
    let path = std::path::absolute(path)?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        crate::mp4::startup()?;
        let class = w!("video-proto-player");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(DKGRAY_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc);
        // 親（編集画面のつもり）と、その中の動画を出す子
        let parent = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOPMOST, class, w!("video-proto player"), WS_POPUP | WS_CLIPCHILDREN, 300, 300, 700, 480, None, None, None, None)?;
        let child = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_CHILD | WS_VISIBLE, 30, 30, 640, 360, Some(parent), None, None, None)?;
        let mut st = Box::new(State { engine: None, child, begin: Instant::now(), step: 0, path: path.clone(), ok: true });
        SetWindowLongPtrW(parent, GWLP_USERDATA, &mut *st as *mut State as isize);
        let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);

        let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.unwrap();
        let notify: IMFMediaEngineNotify = Notify { hwnd: parent.0 as isize }.into();
        attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
        attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, child.0 as u64)?;
        let engine = factory.CreateInstance(0, &attrs)?;
        println!("  IMFMediaEngineEx を使える: {}", engine.cast::<IMFMediaEngineEx>().is_ok());
        engine.SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;
        engine.Load()?;
        st.engine = Some(engine);
        SetTimer(Some(parent), 1, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
            if st.begin.elapsed().as_secs() > 15 {
                println!("  時間切れ");
                st.ok = false;
                break;
            }
        }
        if let Some(e) = st.engine.take() {
            let _ = e.Shutdown();
        }
        SetWindowLongPtrW(parent, GWLP_USERDATA, 0);
        let _ = DestroyWindow(parent);
        Ok(st.ok)
    }
}
