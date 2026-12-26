//! 録画の本体。モニター 1 枚を取り込み、選んだ四角を切り出して、MP4 に書く。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::audio::{self, AudioStats, Loopback};
use crate::common::{qpc, Res};
use crate::mp4::{self, Input, Writer, WriterOptions};
use crate::wgc::{Capture, Converter, Gpu};

#[derive(Clone)]
pub struct Options {
    pub monitor: isize,
    /// モニターの四角（仮想スクリーンの座標、物理ピクセル）
    pub mon_rect: RECT,
    /// 録る四角。モニターの中にあり、幅と高さが偶数であること
    pub rect: RECT,
    pub path: PathBuf,
    pub audio: bool,
    /// 音を取り込むデバイス（試験用）。None なら、既定の再生デバイス
    pub audio_device: Option<String>,
    /// コマの渡し方
    pub input: Input,
    /// GPU のエンコーダーを使ってよいか
    pub hw: bool,
    pub cursor: bool,
    /// 黄色い枠を出したままにする（比べるため）
    pub border: bool,
    pub fps: u32,
    pub bitrate: u32,
    pub fragmented: bool,
    /// 試験用: この回数ごとに、1 コマを書かずに飛ばす（0 なら飛ばさない）
    pub skip_every: u64,
}

#[derive(Debug, Default)]
pub struct Stats {
    /// 書いたコマ
    pub frames: u64,
    /// 画面から届いたコマ
    pub captured: u64,
    /// 間に合わずに飛ばしたコマ
    pub late: u64,
    pub write_ms_avg: f64,
    pub write_ms_max: f64,
    pub borderless: bool,
    pub encoder: String,
    pub audio: Option<AudioStats>,
    /// 音を取り込めなかった理由
    pub audio_error: Option<String>,
    pub duration: i64,
    /// 途中で止まった理由
    pub stopped: Option<String>,
}

/// 1920x1080 で 8 Mbps を目安に、画素の数に合わせる（下は 1 Mbps、上は 40 Mbps）
pub fn bitrate_for(w: u32, h: u32) -> u32 {
    let b = (w as u64 * h as u64 * 8_000_000) / (1920 * 1080);
    b.clamp(1_000_000, 40_000_000) as u32
}

/// 四角を、モニターの中に収めて、幅と高さを偶数にする（右と下を削る）
pub fn fit(r: RECT, mon: RECT) -> RECT {
    let left = r.left.max(mon.left);
    let top = r.top.max(mon.top);
    let right = r.right.min(mon.right).max(left);
    let bottom = r.bottom.min(mon.bottom).max(top);
    RECT { left, top, right: right - (right - left) % 2, bottom: bottom - (bottom - top) % 2 }
}

pub struct GpuPath {
    pub allocator: IMFVideoSampleAllocatorEx,
    /// 自分で色を変えるとき
    pub converter: Option<Converter>,
}

/// stop が true になるまで録る（呼んだスレッドで動く）
pub fn record(o: &Options, stop: Arc<AtomicBool>) -> Res<Stats> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    mp4::startup()?;
    let (w, h) = ((o.rect.right - o.rect.left) as u32, (o.rect.bottom - o.rect.top) as u32);
    let (x, y) = ((o.rect.left - o.mon_rect.left) as u32, (o.rect.top - o.mon_rect.top) as u32);
    let mut st = Stats::default();

    // 音は別のスレッド。開けたかどうかを先に聞く（音のトラックを作るかを、書き始める前に決めるため）
    let t0 = Arc::new(AtomicI64::new(0));
    let end = Arc::new(AtomicI64::new(-1));
    let (ready_tx, ready_rx) = mpsc::channel::<Option<String>>();
    let (writer_tx, writer_rx) = mpsc::channel::<Arc<Writer>>();
    let audio_thread = o.audio.then(|| {
        let (t0, end, dev) = (t0.clone(), end.clone(), o.audio_device.clone());
        std::thread::spawn(move || -> Option<AudioStats> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            match Loopback::open(dev.as_deref()) {
                Ok(lb) => {
                    let _ = ready_tx.send(None);
                    let writer = writer_rx.recv().ok()?;
                    Some(audio::run(lb, dev, writer, t0, end))
                }
                Err(e) => {
                    let _ = ready_tx.send(Some(format!("{}", e)));
                    None
                }
            }
        })
    });
    let has_audio = match &audio_thread {
        Some(_) => match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(None) => true,
            Ok(Some(e)) => {
                st.audio_error = Some(e);
                false
            }
            Err(_) => {
                st.audio_error = Some("音のデバイスが応えない".into());
                false
            }
        },
        None => false,
    };

    let gpu = Gpu::new()?;
    let on_gpu = o.input != Input::Memory;
    let manager = if on_gpu {
        unsafe {
            let (mut token, mut m) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut m)?;
            let m = m.unwrap();
            m.ResetDevice(&gpu.device, token)?;
            Some(m)
        }
    } else {
        None
    };
    let writer = Arc::new(Writer::create(&o.path, &WriterOptions { w, h, fps: o.fps, bitrate: o.bitrate, audio: has_audio, input: o.input, manager: manager.as_ref(), hw: o.hw, fragmented: o.fragmented })?);
    st.encoder = writer.encoder_name();
    let _ = writer_tx.send(writer.clone());

    // いまの絵（切り出したもの）。画面が変わらない間は、これをくり返し書く
    let current = gpu.texture(w, h, !on_gpu)?;
    let gpu_path = match &manager {
        Some(m) => Some(GpuPath { allocator: allocator(m, w, h, o.fps, o.input)?, converter: if o.input == Input::Nv12 { Some(Converter::new(&gpu, &current, w, h, o.fps)?) } else { None } }),
        None => None,
    };
    let mut cpu_px: Vec<u8> = Vec::new();

    let cap = Capture::new(&gpu, o.monitor, o.cursor, o.border)?;
    st.borderless = cap.borderless;

    let dur = 10_000_000 / o.fps as i64;
    let mut have = false;
    let mut start = 0i64;
    let mut n: i64 = 0; // 次に書くコマの番号
    let mut write_sum = 0f64;
    let wait_from = qpc();
    unsafe {
        timeBeginPeriod(1);
    }
    let result: Res<()> = (|| {
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if have {
                // n 番目のコマの時刻まで待つ
                let due = start + n * dur;
                let now = qpc();
                if now < due {
                    std::thread::sleep(Duration::from_nanos(((due - now) * 100) as u64));
                }
            }
            if let Some((tex, size, count)) = cap.latest() {
                st.captured += count as u64;
                if size != cap.size {
                    st.stopped = Some(format!("画面の大きさが変わった（{}x{} → {}x{}）", cap.size.Width, cap.size.Height, size.Width, size.Height));
                    break;
                }
                gpu.copy_region(&current, 0, &tex, x, y, w, h);
                if !on_gpu {
                    gpu.read(&current, w, h, &mut cpu_px)?;
                }
                if !have {
                    // 最初のコマが届いた時が、動画の頭
                    have = true;
                    start = qpc();
                    t0.store(start, Ordering::SeqCst);
                }
            } else if !have {
                if qpc() - wait_from > 30_000_000 {
                    return Err("画面のコマが届かない".into());
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            if o.skip_every > 0 && (n as u64 + 1) % o.skip_every == 0 {
                n += 1; // 試験用: わざと飛ばす
                continue;
            }
            let sample = match &gpu_path {
                Some(g) => match gpu_sample(&gpu, g, &current) {
                    Ok(s) => s,
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                        // エンコーダーが追いつかない。このコマは飛ばす
                        st.late += 1;
                        n += 1;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                },
                None => mp4::memory_sample(&cpu_px)?,
            };
            let before = qpc();
            writer.write_video(&sample, n * dur, dur)?;
            let ms = (qpc() - before) as f64 / 10_000.0;
            write_sum += ms;
            st.write_ms_max = st.write_ms_max.max(ms);
            st.frames += 1;
            // 次のコマ。遅れていたら、過ぎた分は飛ばす（動画の時間を、実際の時間に合わせる）
            let should = (qpc() - start) / dur;
            if should > n + 1 {
                st.late += (should - n - 1) as u64;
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
    st.duration = n * dur;
    // 音を、絵と同じ長さで終わらせる
    end.store(st.duration, Ordering::SeqCst);
    if let Some(t) = audio_thread {
        st.audio = t.join().ok().flatten();
    }
    let finished = writer.finish();
    st.write_ms_avg = write_sum / st.frames.max(1) as f64;
    result?;
    finished?;
    Ok(st)
}

/// GPU の上のテクスチャを入れるサンプルの置き場。使い終わったものを使い回す
pub fn allocator(manager: &IMFDXGIDeviceManager, w: u32, h: u32, fps: u32, input: Input) -> Result<IMFVideoSampleAllocatorEx> {
    unsafe {
        let mut p = std::ptr::null_mut();
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p)?;
        let a = IMFVideoSampleAllocatorEx::from_raw(p);
        a.SetDirectXManager(manager)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        // 色を変えた結果を書き込むので、描く先にできること
        let bind = if input == Input::Nv12 { D3D11_BIND_RENDER_TARGET.0 } else { D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0 };
        attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, bind as u32)?;
        attrs.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
        a.InitializeSampleAllocatorEx(2, 30, &attrs, &mp4::video_input_type(w, h, fps, input)?)?;
        Ok(a)
    }
}

pub fn gpu_sample(gpu: &Gpu, g: &GpuPath, current: &ID3D11Texture2D) -> Result<IMFSample> {
    unsafe {
        let sample = g.allocator.AllocateSample()?;
        let buf = sample.GetBufferByIndex(0)?;
        let dxgi: IMFDXGIBuffer = buf.cast()?;
        let mut p = std::ptr::null_mut();
        dxgi.GetResource(&ID3D11Texture2D::IID, &mut p)?;
        let tex = ID3D11Texture2D::from_raw(p);
        match &g.converter {
            Some(c) => c.convert(&tex)?,
            None => gpu.ctx.CopySubresourceRegion(&tex, dxgi.GetSubresourceIndex()?, 0, 0, 0, current, 0, None),
        }
        // 長さを入れておかないと、中身が無いサンプルと見なされる
        let b2: IMF2DBuffer = buf.cast()?;
        buf.SetCurrentLength(b2.GetContiguousLength()?)?;
        Ok(sample)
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
    }

    #[test]
    fn bitrate_scales_with_pixels() {
        assert_eq!(bitrate_for(1920, 1080), 8_000_000);
        assert_eq!(bitrate_for(3840, 2160), 32_000_000);
        assert_eq!(bitrate_for(100, 100), 1_000_000);
        assert_eq!(bitrate_for(7680, 4320), 40_000_000);
    }
}
