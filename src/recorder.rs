//! 録画の本体。モニター 1 枚を取り込み、選んだ四角を切り出して、音と一緒に MP4 に書く。
//! 取り込みと書き出しは、録画のスレッドで動く。座標は物理ピクセル（仮想スクリーンの座標）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::{Interface, Result as WinResult};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::audio::{self, qpc, AudioStats, Loopback};
use crate::gpu::{Capture, Converter, Gpu};
use crate::mp4::{self, Input, Writer, WriterOptions};

/// 1 秒あたりのコマ数
pub const FPS: u32 = 30;
/// 録る範囲の下限（幅と高さ）。これより小さいと、エンコーダーが受けないことがある
pub const MIN_SIZE: i32 = 64;

/// 1920x1080 で 8 Mbps を目安に、画素の数に合わせる（下は 1 Mbps、上は 40 Mbps）
pub fn bitrate_for(w: u32, h: u32) -> u32 {
    let b = (w as u64 * h as u64 * 8_000_000) / (1920 * 1080);
    b.clamp(1_000_000, 40_000_000) as u32
}

/// 四角を、モニターの中に収めて、幅と高さを偶数にする（H.264 の決まり。右と下を削る）
pub fn fit(r: RECT, mon: RECT) -> RECT {
    let left = r.left.max(mon.left);
    let top = r.top.max(mon.top);
    let right = r.right.min(mon.right).max(left);
    let bottom = r.bottom.min(mon.bottom).max(top);
    RECT { left, top, right: right - (right - left) % 2, bottom: bottom - (bottom - top) % 2 }
}

/// 録れる大きさか
pub fn big_enough(r: &RECT) -> bool {
    r.right - r.left >= MIN_SIZE && r.bottom - r.top >= MIN_SIZE
}

/// 経過時間の書き方（`0:07`、`12:34`、`1:02:03`）
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    /// 取り込むモニター（HMONITOR）
    pub monitor: isize,
    /// モニターの四角
    pub mon_rect: RECT,
    /// 録る四角。モニターの中にあり、幅と高さが偶数であること（fit を通したもの）
    pub rect: RECT,
    pub path: PathBuf,
    /// 音を取り込むデバイス（試験用）。None なら、既定の再生デバイス
    pub audio_device: Option<String>,
}

impl Request {
    /// rect のいちばん重なるモニターの中で、rect を録る。小さすぎれば None
    pub fn new(rect: RECT, path: &Path) -> Option<Request> {
        unsafe {
            let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
            let rect = fit(rect, info.rcMonitor);
            big_enough(&rect).then(|| Request { monitor: monitor.0 as isize, mon_rect: info.rcMonitor, rect, path: path.to_path_buf(), audio_device: None })
        }
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// 書いたコマ
    pub frames: u64,
    /// 間に合わずに飛ばしたコマ
    pub late: u64,
    /// 動画の長さ（100 ナノ秒の単位）
    pub duration: i64,
    pub has_audio: bool,
    /// 音を取り込めなかった理由
    pub audio_error: Option<String>,
    /// 途中で止まった理由（そこまでの動画は残っている）
    pub stopped: Option<String>,
    /// 黄色い枠を消せたか
    pub borderless: bool,
    /// GPU の上で色を変えて渡したか
    pub on_gpu: bool,
    pub encoder: String,
    pub audio: Option<AudioStats>,
}

/// 動いている録画
pub struct Recording {
    stop: Arc<AtomicBool>,
    started: Arc<AtomicI64>,
    thread: JoinHandle<Result<Outcome, String>>,
}

impl Recording {
    /// 止める合図を出す。終わると、start に渡した done が呼ばれる
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// 最初のコマを録ってからの時間。まだなら None
    pub fn elapsed(&self) -> Option<Duration> {
        let t = self.started.load(Ordering::SeqCst);
        (t != 0).then(|| Duration::from_nanos(((qpc() - t).max(0) * 100) as u64))
    }

    /// 終わるのを待って、結果を受け取る
    pub fn join(self) -> Result<Outcome, String> {
        self.thread.join().unwrap_or_else(|_| Err("録画のスレッドが落ちた".into()))
    }
}

/// 録画を始める。終わったら（止めた、失敗した）、録画のスレッドから done を呼ぶ
pub fn start(req: Request, done: impl FnOnce() + Send + 'static) -> Recording {
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicI64::new(0));
    let (stop2, started2) = (stop.clone(), started.clone());
    let thread = std::thread::spawn(move || {
        let r = record(&req, &stop2, &started2);
        // 1 コマも書けなかったら、空のファイルを残さない
        if !matches!(&r, Ok(o) if o.frames > 0) {
            let _ = std::fs::remove_file(&req.path);
        }
        done();
        r.and_then(|o| if o.frames > 0 { Ok(o) } else { Err(o.stopped.unwrap_or_else(|| "1 コマも録れなかった".into())) })
    });
    Recording { stop, started, thread }
}

/// 別のスレッドで COM を使う間、持っておく（録画、動画の書き出し）
pub(crate) struct ComGuard;

impl ComGuard {
    pub(crate) fn new() -> ComGuard {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        ComGuard
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

enum Fail {
    /// 始める前に失敗した（別の渡し方で、やり直せる）
    Setup(String),
    /// 録っている途中で失敗した
    Run(String),
}

fn setup<T>(what: &str, r: WinResult<T>) -> Result<T, Fail> {
    r.map_err(|e| Fail::Setup(format!("{}: {}", what, e.message())))
}

/// stop が true になるまで録る（呼んだスレッドで動く）
fn record(req: &Request, stop: &AtomicBool, started: &AtomicI64) -> Result<Outcome, String> {
    let _com = ComGuard::new();
    if !mp4::available() {
        return Err("この Windows では動画を撮れない（Media Foundation が無い）".into());
    }
    let _mf = mp4::Session::start().map_err(|e| format!("Media Foundation を使えない: {}", e.message()))?;
    // GPU の上で色を変えて渡す。できない PC では、メモリーに読んで渡す
    let mut last = String::new();
    for input in [Input::Nv12, Input::Memory] {
        match record_with(req, stop, started, input) {
            Ok(o) => return Ok(o),
            Err(Fail::Run(e)) => return Err(e),
            Err(Fail::Setup(e)) => last = e,
        }
    }
    Err(last)
}

/// 音のスレッド。どこで抜けても、止めてから終わる
struct AudioTask {
    t0: Arc<AtomicI64>,
    end: Arc<AtomicI64>,
    thread: Option<JoinHandle<Option<AudioStats>>>,
    writer_tx: Option<mpsc::Sender<Arc<Writer>>>,
    pub error: Option<String>,
}

impl AudioTask {
    /// 音のデバイスを開く。開けたかどうかが決まるまで待つ（音のトラックを作るかを、書き始める前に決めるため）
    fn open(device: Option<String>) -> AudioTask {
        let t0 = Arc::new(AtomicI64::new(0));
        let end = Arc::new(AtomicI64::new(-1));
        let (ready_tx, ready_rx) = mpsc::channel::<Option<String>>();
        let (writer_tx, writer_rx) = mpsc::channel::<Arc<Writer>>();
        let (t0b, endb) = (t0.clone(), end.clone());
        let thread = std::thread::spawn(move || -> Option<AudioStats> {
            let _com = ComGuard::new();
            match Loopback::open(device.as_deref()) {
                Ok(lb) => {
                    let _ = ready_tx.send(None);
                    let writer = writer_rx.recv().ok()?;
                    Some(audio::run(lb, device, writer, t0b, endb))
                }
                Err(e) => {
                    let _ = ready_tx.send(Some(e.message()));
                    None
                }
            }
        });
        let error = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(None) => None,
            Ok(Some(e)) => Some(e),
            Err(_) => Some("音のデバイスが応えない".into()),
        };
        AudioTask { t0, end, thread: Some(thread), writer_tx: Some(writer_tx), error }
    }

    fn has_audio(&self) -> bool {
        self.error.is_none()
    }

    /// 音を、絵と同じ長さ（duration）で終わらせる
    fn finish(&mut self, duration: i64) -> Option<AudioStats> {
        self.end.store(duration, Ordering::SeqCst);
        self.writer_tx = None; // 書く先を渡す前なら、ここで音のスレッドが終わる
        match (self.thread.take(), self.has_audio()) {
            (Some(t), true) => t.join().ok().flatten(),
            _ => None, // 応えないデバイスは待たない
        }
    }
}

impl Drop for AudioTask {
    fn drop(&mut self) {
        self.finish(0);
    }
}

fn record_with(req: &Request, stop: &AtomicBool, started: &AtomicI64, input: Input) -> Result<Outcome, Fail> {
    let (w, h) = ((req.rect.right - req.rect.left) as u32, (req.rect.bottom - req.rect.top) as u32);
    let (x, y) = ((req.rect.left - req.mon_rect.left) as u32, (req.rect.top - req.mon_rect.top) as u32);
    let on_gpu = input == Input::Nv12;
    let mut out = Outcome { on_gpu, ..Default::default() };

    let gpu = setup("GPU を使えない", Gpu::new())?;
    let manager = if on_gpu {
        unsafe {
            let (mut token, mut m) = (0u32, None);
            setup("GPU を使えない", MFCreateDXGIDeviceManager(&mut token, &mut m))?;
            let m = m.unwrap();
            setup("GPU を使えない", m.ResetDevice(&gpu.device, token))?;
            Some(m)
        }
    } else {
        None
    };
    // いまの絵（切り出したもの）。画面が変わらない間は、これをくり返し書く
    let current = setup("GPU を使えない", gpu.texture(w, h, !on_gpu))?;
    let gpu_path = match &manager {
        Some(m) => Some((setup("GPU の上で絵を渡せない", allocator(m, w, h))?, setup("GPU の上で色を変えられない", Converter::new(&gpu, &current, w, h, FPS))?)),
        None => None,
    };
    let mut cpu_px: Vec<u8> = Vec::new();

    let mut audio = AudioTask::open(req.audio_device.clone());
    out.has_audio = audio.has_audio();
    out.audio_error = audio.error.clone();

    let options = WriterOptions { w, h, fps: FPS, bitrate: bitrate_for(w, h), audio: out.has_audio, input, manager: manager.as_ref() };
    let writer = Arc::new(setup(&format!("{}x{} の動画を作れない", w, h), Writer::create(&req.path, &options))?);
    out.encoder = writer.encoder_name();
    let cap = setup("画面を取り込めない", Capture::new(&gpu, req.monitor, true))?;
    out.borderless = cap.borderless;
    if let Some(tx) = &audio.writer_tx {
        let _ = tx.send(writer.clone());
    }

    let dur = 10_000_000 / FPS as i64;
    let mut have = false;
    let mut start = 0i64;
    let mut n: i64 = 0; // 次に書くコマの番号
    let wait_from = qpc();
    unsafe {
        timeBeginPeriod(1);
    }
    let result: Result<(), String> = (|| {
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if have {
                // n 番目のコマの時刻まで待つ
                let (due, now) = (start + n * dur, qpc());
                if now < due {
                    std::thread::sleep(Duration::from_nanos(((due - now) * 100) as u64));
                }
            }
            if let Some(f) = cap.latest() {
                if f.size != cap.size {
                    out.stopped = Some("画面の大きさが変わった".into());
                    break;
                }
                gpu.copy_region(&current, &f.texture, x, y, w, h);
                f.done(&gpu);
                if !on_gpu {
                    gpu.read(&current, w, h, &mut cpu_px).map_err(|e| format!("画面を読めない: {}", e.message()))?;
                }
                if !have {
                    // 最初のコマが届いた時が、動画の頭
                    have = true;
                    start = qpc();
                    audio.t0.store(start, Ordering::SeqCst);
                    started.store(start, Ordering::SeqCst);
                }
            } else if !have {
                if qpc() - wait_from > 30_000_000 {
                    return Err("画面のコマが届かない".into());
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let sample = match &gpu_path {
                Some((allocator, converter)) => match gpu_sample(allocator, converter) {
                    Ok(s) => s,
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                        // エンコーダーが追いつかない。このコマは飛ばす
                        out.late += 1;
                        n += 1;
                        continue;
                    }
                    Err(e) => return Err(format!("絵を渡せない: {}", e.message())),
                },
                None => mp4::memory_sample(&cpu_px).map_err(|e| format!("絵を渡せない: {}", e.message()))?,
            };
            if let Err(e) = writer.write_video(&sample, n * dur, dur) {
                // 保存先がいっぱい、など。そこまでの動画を閉じて残す
                out.stopped = Some(format!("動画に書けない: {}", e.message()));
                break;
            }
            out.frames += 1;
            // 次のコマ。遅れていたら、過ぎた分は飛ばす（動画の時間を、実際の時間に合わせる）
            let should = (qpc() - start) / dur;
            if should > n + 1 {
                out.late += (should - n - 1) as u64;
                n = should;
            } else {
                n += 1;
            }
        }
        Ok(())
    })();
    unsafe {
        timeEndPeriod(1);
    }
    drop(cap);
    out.duration = n * dur;
    out.audio = audio.finish(out.duration);
    if let Some(e) = out.audio.as_ref().and_then(|a| a.error.clone()) {
        out.stopped.get_or_insert(format!("音を書けない: {}", e));
    }
    let finished = writer.finish();
    if out.frames == 0 && result.is_ok() && out.stopped.is_none() {
        // 始まる前に止めた。失敗ではないが、動画は無い
        return Ok(out);
    }
    result.map_err(Fail::Run)?;
    finished.map_err(|e| Fail::Run(format!("動画を閉じられない: {}", e.message())))?;
    Ok(out)
}

/// GPU の上のテクスチャ（NV12）を入れるサンプルの置き場。使い終わったものを使い回す
pub(crate) fn allocator(manager: &IMFDXGIDeviceManager, w: u32, h: u32) -> WinResult<IMFVideoSampleAllocatorEx> {
    unsafe {
        let mut p = std::ptr::null_mut();
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p)?;
        let a = IMFVideoSampleAllocatorEx::from_raw(p);
        a.SetDirectXManager(manager)?;
        let attrs = mp4::attributes()?;
        // 色を変えた結果を書き込むので、描く先にできること
        attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        attrs.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
        a.InitializeSampleAllocatorEx(2, 30, &attrs, &mp4::video_input_type(w, h, FPS, Input::Nv12)?)?;
        Ok(a)
    }
}

/// いまの絵を、色を変えて、新しいサンプルに入れる
pub(crate) fn gpu_sample(allocator: &IMFVideoSampleAllocatorEx, converter: &Converter) -> WinResult<IMFSample> {
    unsafe {
        let sample = allocator.AllocateSample()?;
        let buf = sample.GetBufferByIndex(0)?;
        let dxgi: IMFDXGIBuffer = buf.cast()?;
        let mut p = std::ptr::null_mut();
        dxgi.GetResource(&ID3D11Texture2D::IID, &mut p)?;
        let tex = ID3D11Texture2D::from_raw(p);
        converter.convert(&tex)?;
        // 長さを入れておかないと、中身が無いサンプルと見なされる
        let b2: IMF2DBuffer = buf.cast()?;
        buf.SetCurrentLength(b2.GetContiguousLength()?)?;
        Ok(sample)
    }
}

/// 試験用: req の四角を 1 コマだけ取り込む（BGRA、上の行から）。カーソルは写さない
pub fn grab(req: &Request) -> Result<Vec<u8>, String> {
    let (w, h) = ((req.rect.right - req.rect.left) as u32, (req.rect.bottom - req.rect.top) as u32);
    let (x, y) = ((req.rect.left - req.mon_rect.left) as u32, (req.rect.top - req.mon_rect.top) as u32);
    let e = |e: windows::core::Error| e.message();
    let gpu = Gpu::new().map_err(e)?;
    let staging = gpu.texture(w, h, true).map_err(e)?;
    let cap = Capture::new(&gpu, req.monitor, false).map_err(e)?;
    let from = qpc();
    loop {
        if let Some(f) = cap.latest() {
            gpu.copy_region(&staging, &f.texture, x, y, w, h);
            f.done(&gpu);
            let mut px = Vec::new();
            gpu.read(&staging, w, h, &mut px).map_err(e)?;
            return Ok(px);
        }
        if qpc() - from > 30_000_000 {
            return Err("画面のコマが届かない".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_clamps_and_makes_even() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let r = fit(RECT { left: 10, top: 20, right: 111, bottom: 221 }, mon);
        assert_eq!((r.left, r.top, r.right, r.bottom), (10, 20, 110, 220));
        let r = fit(RECT { left: -50, top: 1000, right: 2000, bottom: 1200 }, mon);
        assert_eq!((r.left, r.top, r.right, r.bottom), (0, 1000, 1920, 1080));
        // 左にあるモニター（座標が負）
        let mon = RECT { left: -2560, top: 0, right: 0, bottom: 1440 };
        let r = fit(RECT { left: -101, top: 3, right: 50, bottom: 10 }, mon);
        assert_eq!((r.left, r.top, r.right, r.bottom), (-101, 3, -1, 9));
        // モニターの外の四角は、空になる
        let r = fit(RECT { left: 100, top: 0, right: 300, bottom: 200 }, mon);
        assert_eq!((r.right - r.left, r.bottom - r.top), (0, 200));
    }

    #[test]
    fn small_rects_are_refused() {
        assert!(big_enough(&RECT { left: 0, top: 0, right: 64, bottom: 64 }));
        assert!(!big_enough(&RECT { left: 0, top: 0, right: 62, bottom: 400 }));
        assert!(!big_enough(&RECT { left: 0, top: 0, right: 400, bottom: 62 }));
        assert!(!big_enough(&RECT { left: 5, top: 5, right: 5, bottom: 5 }));
    }

    #[test]
    fn bitrate_scales_with_pixels() {
        assert_eq!(bitrate_for(1920, 1080), 8_000_000);
        assert_eq!(bitrate_for(3840, 2160), 32_000_000);
        assert_eq!(bitrate_for(100, 100), 1_000_000);
        assert_eq!(bitrate_for(7680, 4320), 40_000_000);
    }

    #[test]
    fn clock_text() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(7), "0:07");
        assert_eq!(clock(754), "12:34");
        assert_eq!(clock(3723), "1:02:03");
    }
}
