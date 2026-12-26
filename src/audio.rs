//! 音。PC から出ている音の取り込み（WASAPI のループバック）。動画を撮るときだけ使う。
//! 試験用（--selftest）に、決まった高さの音を鳴らすことと、録った音からその音を探すことも入れてある。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows::core::Result;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::mp4::{hns_to_frames, Writer, AUDIO_CH, AUDIO_RATE};

/// いまの時刻（QueryPerformanceCounter）を、100 ナノ秒の単位で返す。
/// 音の取り込み（WASAPI）が付ける時刻と同じ時計
pub fn qpc() -> i64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as i64
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: AUDIO_CH as u16,
        nSamplesPerSec: AUDIO_RATE,
        nAvgBytesPerSec: AUDIO_RATE * AUDIO_CH * 2,
        nBlockAlign: (AUDIO_CH * 2) as u16,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// デバイスの形が違っても、Windows に 16 ビット・2 チャンネル・48 kHz へそろえてもらう
const CONVERT: u32 = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

fn default_device() -> Result<(IMMDevice, String)> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let d = e.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = device_id(&d)?;
        Ok((d, id))
    }
}

fn device_id(d: &IMMDevice) -> Result<String> {
    unsafe {
        let id = d.GetId()?;
        let s = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as _));
        Ok(s)
    }
}

/// id のデバイス。None なら、既定の再生デバイス
fn device(id: Option<&str>) -> Result<(IMMDevice, String)> {
    let Some(id) = id else { return default_device() };
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let w: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
        Ok((e.GetDevice(windows::core::PCWSTR(w.as_ptr()))?, id.to_string()))
    }
}

/// 使える再生デバイスの一覧（id、名前、既定か）
pub fn devices() -> Result<Vec<(String, String, bool)>> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::STGM_READ;
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let default = default_device().map(|d| d.1).unwrap_or_default();
        let list = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut out = Vec::new();
        for i in 0..list.GetCount()? {
            let d = list.Item(i)?;
            let id = device_id(&d)?;
            let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default();
            out.push((id.clone(), name, id == default));
        }
        Ok(out)
    }
}

pub struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pub device: String,
}

impl Loopback {
    /// id のデバイスから出ている音を取り込む。None なら、既定の再生デバイス
    pub fn open(id: Option<&str>) -> Result<Loopback> {
        unsafe {
            let (d, device) = device(id)?;
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            // バッファーは 1 秒。書き出しが少し止まっても、あふれないように
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | CONVERT, 10_000_000, 0, &format(), None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Loopback { client, capture, device })
        }
    }

    /// たまっている音を 1 かたまり読んで f に渡す（サンプル、最初のサンプルの時刻。時刻が当てにならなければ None）。
    /// もう無ければ false
    fn next(&self, mut f: impl FnMut(&[i16], Option<i64>)) -> Result<bool> {
        unsafe {
            if self.capture.GetNextPacketSize()? == 0 {
                return Ok(false);
            }
            let (mut data, mut frames, mut flags, mut pos) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
            self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut pos))?;
            let n = frames as usize * AUDIO_CH as usize;
            let time = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0).then_some(pos as i64);
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                f(&vec![0i16; n], time);
            } else {
                f(std::slice::from_raw_parts(data as *const i16, n), time);
            }
            self.capture.ReleaseBuffer(frames)?;
            Ok(true)
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// 読んだ音を、動画の時間のどこに置くかを決める。
/// written: もう書いたサンプルの数。pos: この音の最初のサンプルが、動画の頭から何サンプル目か。
/// 返すのは（先に入れる無音の数、この音の頭から捨てる数）
pub fn place(written: i64, pos: i64, tolerance: i64) -> (i64, i64) {
    let delta = pos - written;
    if delta > tolerance {
        (delta, 0) // 音が来ない間があった。無音で埋める
    } else if delta < -tolerance {
        (0, -delta) // 重なった（録画を始める前の音など）。重なる分を捨てる
    } else {
        (0, 0) // 続き
    }
}

#[derive(Debug, Default, Clone)]
pub struct AudioStats {
    pub packets: u64,
    /// 取り込んだサンプル
    pub captured: i64,
    /// 入れた無音
    pub silence: i64,
    /// 無音を入れた回数
    pub gaps: u64,
    /// 捨てたサンプル
    pub dropped: i64,
    /// 続きと見なした音の、時刻のずれの最小と最大（サンプル）
    pub jitter_min: i64,
    pub jitter_max: i64,
    /// デバイスを開き直した回数
    pub reopened: u64,
    pub written: i64,
    /// 音に付いた時刻が、届いた時刻よりどれだけ先か（サンプル）
    pub lead: i64,
    pub error: Option<String>,
}

/// ずれがこの数以内なら、続きと見なす（20 ミリ秒）
const TOLERANCE: i64 = AUDIO_RATE as i64 / 50;
/// これだけの間、音が届かなければ、何も鳴っていないと見なして無音で埋める（200 ミリ秒）
const QUIET: i64 = 2_000_000;
/// 無音で埋めるとき、いまの時刻のこれだけ手前までにする（200 ミリ秒）。遅れて届く音を捨てないための余裕
const MARGIN: i64 = AUDIO_RATE as i64 / 5;

/// 音を取り込んで writer に書きつづける。
/// t0: 動画の頭の時刻（0 の間は、まだ始まっていない）。end: 動画の終わり（頭からの時間。負の間は録画中）
///
/// 音を置く場所は、Windows が音に付けた時刻で決める（届いた時刻ではなく）。
/// その時刻は、デバイスによって、届いた時刻より先のことがある（スピーカーから出るまでの遅れの分）。
pub fn run(first: Loopback, fixed: Option<String>, writer: Arc<Writer>, t0: Arc<AtomicI64>, end: Arc<AtomicI64>) -> AudioStats {
    let ch = AUDIO_CH as i64;
    let mut st = AudioStats { jitter_min: i64::MAX, jitter_max: i64::MIN, ..Default::default() };
    let mut lb = Some(first);
    // 録画が始まる前に届いた音（最後の 1 秒）。付いている時刻が動画の頭より後なら、使う
    let mut early: std::collections::VecDeque<(Vec<i16>, Option<i64>)> = Default::default();
    let mut early_frames = 0i64;
    let mut pending: Vec<i16> = Vec::new(); // まだ書いていない音。flushed 番目から
    let mut written = 0i64; // pending も含めた数
    let mut flushed = 0i64;
    let mut lead = 0i64; // 音に付いた時刻が、届いた時刻よりどれだけ先か（サンプル）
    let mut last_packet = qpc();
    let mut last_check = qpc();
    loop {
        let start = t0.load(Ordering::SeqCst);
        let stop = end.load(Ordering::SeqCst);
        // たまっている音を読む
        let mut packets: Vec<(Vec<i16>, Option<i64>)> = Vec::new();
        let mut failed = false;
        if let Some(l) = &lb {
            loop {
                match l.next(|pcm, time| packets.push((pcm.to_vec(), time))) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => {
                        failed = true; // デバイスが無くなった、など
                        break;
                    }
                }
            }
        }
        let now = qpc();
        if !packets.is_empty() {
            last_packet = now;
        }
        // 再生デバイスが変わったら（イヤホンを挿したなど）、開き直す。1 秒ごとに見る
        if failed || now - last_check > 10_000_000 {
            last_check = now;
            // デバイスを決めて録っているとき（試験）は、既定のデバイスが変わっても追いかけない
            let current = fixed.clone().or_else(|| default_device().map(|d| d.1).ok());
            if failed || lb.as_ref().map(|l| Some(&l.device) != current.as_ref()).unwrap_or(true) {
                lb = Loopback::open(fixed.as_deref()).ok();
                st.reopened += 1;
            }
        }
        if start == 0 {
            if stop >= 0 {
                break; // 1 コマも録れずに終わった
            }
            // まだ始まっていない。最後の 1 秒だけ取っておく
            for p in packets {
                early_frames += p.0.len() as i64 / ch;
                early.push_back(p);
            }
            while early_frames > AUDIO_RATE as i64 {
                early_frames -= early.pop_front().map(|p| p.0.len() as i64 / ch).unwrap_or(0);
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        for (pcm, time) in early.drain(..).chain(packets) {
            st.packets += 1;
            let frames = pcm.len() as i64 / ch;
            let pos = time.map(|t| hns_to_frames(t - start)).unwrap_or(written);
            let (silence, skip) = place(written, pos, TOLERANCE);
            if silence == 0 && skip == 0 {
                st.jitter_min = st.jitter_min.min(pos - written);
                st.jitter_max = st.jitter_max.max(pos - written);
            }
            if silence > 0 {
                st.silence += silence;
                st.gaps += 1;
                pending.resize(pending.len() + (silence * ch) as usize, 0);
                written += silence;
            }
            let skip = skip.min(frames);
            st.dropped += skip;
            pending.extend_from_slice(&pcm[(skip * ch) as usize..]);
            written += frames - skip;
            st.captured += frames - skip;
            lead = written - hns_to_frames(now - start);
        }
        st.lead = lead;
        let real = hns_to_frames(now - start);
        if stop >= 0 {
            // 終わり。動画と同じ長さにする（足りなければ無音、多ければ切る）
            let target = hns_to_frames(stop);
            if written < target {
                st.silence += target - written;
                pending.resize(pending.len() + ((target - written) * ch) as usize, 0);
            } else {
                let cut = (written - target).min(pending.len() as i64 / ch);
                pending.truncate(pending.len() - (cut * ch) as usize);
            }
            written = flushed + pending.len() as i64 / ch;
        } else if now - last_packet > QUIET {
            // 何も鳴っていない間は、音が届かない。無音で埋めないと、次の音が前に詰まる
            let target = real + lead - MARGIN;
            if written < target {
                st.silence += target - written;
                pending.resize(pending.len() + ((target - written) * ch) as usize, 0);
                written = target;
            }
        }
        // いまの時刻より先の音は、まだ書かない（終わりで切れるように）
        let n = if stop >= 0 { written - flushed } else { (written.min(real) - flushed).max(0) };
        if n > 0 {
            if let Err(e) = writer.write_audio(&pending[..(n * ch) as usize], flushed) {
                st.error = Some(format!("{}", e));
                break;
            }
            pending.drain(..(n * ch) as usize);
            flushed += n;
        }
        if stop >= 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    st.written = flushed;
    if st.jitter_min == i64::MAX {
        (st.jitter_min, st.jitter_max) = (0, 0);
    }
    st
}

// ---- 試験用 ----

/// 試験用の音を鳴らす
pub struct Tone {
    client: IAudioClient,
    render: IAudioRenderClient,
}

impl Tone {
    pub fn open(id: Option<&str>) -> Result<Tone> {
        unsafe {
            let (d, _) = device(id)?;
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, 5_000_000, 0, &format(), None)?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            Ok(Tone { client, render })
        }
    }

    /// hz の高さの音を ms ミリ秒、すぐに鳴らす
    pub fn beep(&self, hz: f32, ms: u32, volume: f32) -> Result<()> {
        let frames = AUDIO_RATE * ms / 1000;
        unsafe {
            let p = self.render.GetBuffer(frames)? as *mut i16;
            for i in 0..frames as usize {
                let v = ((i as f32 * hz * std::f32::consts::TAU / AUDIO_RATE as f32).sin() * volume * 32767.0) as i16;
                for c in 0..AUDIO_CH as usize {
                    *p.add(i * AUDIO_CH as usize + c) = v;
                }
            }
            self.render.ReleaseBuffer(frames, 0)
        }
    }
}

impl Drop for Tone {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// 再生デバイスの消音の状態を読む・変える
pub fn mute(id: Option<&str>, set: Option<bool>) -> Result<bool> {
    unsafe {
        let (d, _) = device(id)?;
        let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
        let old = v.GetMute()?.as_bool();
        if let Some(m) = set {
            v.SetMute(m, std::ptr::null())?;
        }
        Ok(old)
    }
}

/// pcm（2 チャンネル）の中で、hz の音が始まる所をすべて探す（サンプルの番号）。
/// 5 ミリ秒ごとに、その高さの音の強さを見る。ほかの音（音楽など）と間違えないよう、
/// その高さの音が十分に強く、音の大半を占めるときだけ数える
pub fn find_tones(pcm: &[i16], hz: f32) -> Vec<i64> {
    let win = AUDIO_RATE as usize / 200; // 5 ミリ秒
    let w = std::f32::consts::TAU * hz / AUDIO_RATE as f32;
    let mono: Vec<f32> = pcm.chunks_exact(AUDIO_CH as usize).map(|c| c.iter().map(|v| *v as f32).sum::<f32>() / (AUDIO_CH as f32 * 32768.0)).collect();
    let strong: Vec<bool> = mono
        .chunks_exact(win)
        .map(|c| {
            let (mut re, mut im, mut sq) = (0f32, 0f32, 0f32);
            for (k, v) in c.iter().enumerate() {
                re += v * (w * k as f32).cos();
                im += v * (w * k as f32).sin();
                sq += v * v;
            }
            let amp = 2.0 * (re * re + im * im).sqrt() / win as f32;
            let rms = (sq / win as f32).sqrt();
            amp > 0.1 && amp > rms * 1.2 // きれいな正弦波なら amp = rms × 1.41
        })
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= strong.len() {
        // 20 ミリ秒つづいたら、鳴り始め
        if strong[i..i + 4].iter().all(|b| *b) {
            let from = (i * win).saturating_sub(win);
            let at = (from..(i + 1) * win).find(|&k| mono[k].abs() > 0.03).unwrap_or(i * win);
            out.push(at as i64);
            // 鳴り終わるまで進む
            while i < strong.len() && strong[i] {
                i += 1;
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_fills_gaps_and_drops_overlaps() {
        assert_eq!(place(1000, 1000, 960), (0, 0));
        assert_eq!(place(1000, 1500, 960), (0, 0)); // 少しのずれは続きと見なす
        assert_eq!(place(1000, 5000, 960), (4000, 0)); // 音が無かった間
        assert_eq!(place(0, -3000, 960), (0, 3000)); // 録画の前の音
    }

    #[test]
    fn finds_tone_starts() {
        let mut pcm = vec![0i16; 48000 * 2 * 2];
        for start in [10000usize, 60000] {
            for i in 0..4800 {
                let v = ((i as f32 * 1000.0 * std::f32::consts::TAU / 48000.0).sin() * 12000.0) as i16;
                pcm[(start + i) * 2] = v;
                pcm[(start + i) * 2 + 1] = v;
            }
        }
        let found = find_tones(&pcm, 1000.0);
        assert_eq!(found.len(), 2);
        assert!((found[0] - 10000).abs() < 48 && (found[1] - 60000).abs() < 48, "{:?}", found);
    }
}
