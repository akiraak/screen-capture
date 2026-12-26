//! 切り抜きの試作（docs/plans/archive/video-trim.md の Step 2）。
//! 試験用の動画を作る（画面も音も使わない）、切り抜く、確かめる。
//!
//! 試験用の動画: コマごとに番号が絵に入っている（左上の白黒の四角 16 個）。
//! 1 秒ごとに、まん中の四角が 5 コマだけ白くなり、同時に 3000 Hz の音が 150 ミリ秒鳴る。

use std::path::Path;
use std::time::Instant;

use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;

use crate::common::{wide_path, Res};
use crate::mp4::{self, Input, Writer, WriterOptions};
use crate::rec;
use crate::testwin;
use crate::wgc::{Converter, Gpu};

pub const FPS: i64 = 30;
const CELL: i32 = 16;
const BITS: i32 = 16;
pub const TONE_HZ: f32 = 3000.0;

/// n 番目のコマの時刻（100 ナノ秒の単位）
pub fn frame_time(n: i64) -> i64 {
    n * 10_000_000 / FPS
}

fn rect(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, c: [u8; 3]) {
    for yy in y.max(0)..(y + rh).min(h) {
        for xx in x.max(0)..(x + rw).min(w) {
            let a = ((yy * w + xx) * 4) as usize;
            px[a..a + 3].copy_from_slice(&c);
        }
    }
}

/// n 番目のコマを描く（BGRX、上の行から）
pub fn draw(px: &mut [u8], base: &[u8], w: i32, h: i32, n: i64) {
    px.copy_from_slice(base);
    // 番号: 白い印、16 ビット（上の桁から）、黒い印
    rect(px, w, h, 8, 8, CELL, CELL, [255; 3]);
    for i in 0..BITS {
        let on = (n >> (BITS - 1 - i)) & 1 == 1;
        rect(px, w, h, 8 + (i + 1) * CELL, 8, CELL, CELL, if on { [255; 3] } else { [0; 3] });
    }
    rect(px, w, h, 8 + (BITS + 1) * CELL, 8, CELL, CELL, [0; 3]);
    // まん中: 1 秒ごとに、5 コマだけ白（音と同時）
    let flash = n >= FPS && n % FPS < 5;
    rect(px, w, h, w / 2 - 32, h / 2 - 32, 64, 64, if flash { [255; 3] } else { [0; 3] });
    // 動く四角（毎コマ、絵が少し変わる）
    let x = ((n * 4) % (w as i64 - 32).max(1)) as i32;
    rect(px, w, h, x, h - 48, 32, 32, [40, 200, 250]);
}

fn bright(px: &[u8], w: i32, x: i32, y: i32) -> bool {
    let a = ((y * w + x) * 4) as usize;
    px[a] as u32 + px[a + 1] as u32 + px[a + 2] as u32 > 384
}

/// 絵から、コマの番号を読む。印が見つからなければ None
pub fn frame_number(px: &[u8], w: i32) -> Option<i64> {
    let at = |i: i32| bright(px, w, 8 + i * CELL + CELL / 2, 8 + CELL / 2);
    if !at(0) || at(BITS + 1) {
        return None;
    }
    Some((0..BITS).fold(0i64, |v, i| (v << 1) | at(i + 1) as i64))
}

/// from から to（サンプルの番号）までの音。1 秒ごとに、150 ミリ秒の音
fn tone(from: i64, to: i64) -> Vec<i16> {
    let mut v = Vec::with_capacity(((to - from) * 2) as usize);
    for s in from..to {
        let k = s % 48000;
        let x = if s >= 48000 && k < 7200 { ((k as f32 * TONE_HZ * std::f32::consts::TAU / 48000.0).sin() * 16000.0) as i16 } else { 0 };
        v.push(x);
        v.push(x);
    }
    v
}

fn manager_for(gpu: &Gpu) -> Res<IMFDXGIDeviceManager> {
    unsafe {
        let (mut token, mut m) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut m)?;
        let m = m.unwrap();
        m.ResetDevice(&gpu.device, token)?;
        Ok(m)
    }
}

/// 試験用の動画を作る。録画と同じ書き方（GPU の上で NV12 に変えて、H.264 と AAC）。返すのは、エンコーダーの名前
pub fn make(path: &Path, w: u32, h: u32, secs: f64, on_gpu: bool) -> Res<String> {
    let gpu = Gpu::new()?;
    let manager = if on_gpu { Some(manager_for(&gpu)?) } else { None };
    let input = if on_gpu { Input::Nv12 } else { Input::Memory };
    let fps = FPS as u32;
    let writer = Writer::create(path, &WriterOptions { w, h, fps, bitrate: rec::bitrate_for(w, h), audio: true, input, manager: manager.as_ref(), hw: true, fragmented: false })?;
    let name = writer.encoder_name();
    let current = gpu.texture(w, h, false)?;
    let g = match &manager {
        Some(m) => Some(rec::GpuPath { allocator: rec::allocator(m, w, h, fps, input)?, converter: Some(Converter::new(&gpu, &current, w, h, fps)?) }),
        None => None,
    };
    let base = testwin::blocks(w as i32, h as i32, 23);
    let mut px = base.clone();
    let frames = (secs * FPS as f64).round() as i64;
    let mut audio_at = 0i64;
    for n in 0..frames {
        draw(&mut px, &base, w as i32, h as i32, n);
        let sample = match &g {
            Some(g) => unsafe {
                gpu.ctx.UpdateSubresource(&current, 0, None, px.as_ptr() as *const _, w * 4, 0);
                // 置き場が空くまで待つ（エンコーダーが追いつくまで）
                let mut tries = 0;
                loop {
                    match rec::gpu_sample(&gpu, g, &current) {
                        Ok(s) => break s,
                        Err(e) if tries < 2000 => {
                            let _ = e;
                            tries += 1;
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
            },
            None => mp4::memory_sample(&px)?,
        };
        writer.write_video(&sample, frame_time(n), frame_time(n + 1) - frame_time(n))?;
        let until = mp4::hns_to_frames(frame_time(n + 1));
        writer.write_audio(&tone(audio_at, until), audio_at)?;
        audio_at = until;
    }
    writer.finish()?;
    Ok(name)
}

#[derive(Clone, Copy, Debug)]
pub struct CutOptions {
    /// 開始と終了（100 ナノ秒の単位）。この時刻を含むコマから、この時刻を含むコマまでを残す
    pub start: i64,
    pub end: i64,
    /// 絵を圧縮し直す（false なら、そのまま写す）
    pub reencode: bool,
    /// 復号と圧縮を GPU の上でつなぐ
    pub on_gpu: bool,
    pub keep_audio: bool,
    /// 読む方に、絵の大きさと形を直してもらう（MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING）
    pub processing: bool,
    /// ビット レートを、元の何倍にするか
    pub bitrate_scale: f64,
}

#[derive(Debug, Default)]
pub struct CutStats {
    pub frames: u32,
    pub audio: u32,
    pub encoder: String,
    /// 残した最初のコマの、元の動画での時刻
    pub t0: i64,
    /// 残した最後のコマの終わりの、元の動画での時刻
    pub vend: i64,
    /// 復号した絵の大きさ（圧縮し直すとき）
    pub decoded: (u32, u32),
    pub bitrate: u32,
    pub secs: f64,
}

fn copy_attr_u32(from: &IMFMediaType, to: &IMFMediaType, key: &GUID) {
    unsafe {
        if let Ok(v) = from.GetUINT32(key) {
            let _ = to.SetUINT32(key, v);
        }
    }
}

/// src の start〜end を、dst に書く
pub fn cut(src: &Path, dst: &Path, o: &CutOptions) -> Res<CutStats> {
    let began = Instant::now();
    let mut st = CutStats::default();
    unsafe {
        let gpu = if o.reencode && o.on_gpu { Some(Gpu::new()?) } else { None };
        let manager = match &gpu {
            Some(g) => Some(manager_for(g)?),
            None => None,
        };
        // 読む方
        let ra = mp4::attributes()?;
        if o.reencode {
            // メモリーを通すときは、復号もソフトウェアでする。GPU で復号してメモリーに写すと、
            // 色の面の場所が合わない絵になった（高さが 16 の倍数に切り上げられたまま渡る）
            ra.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, (manager.is_some() || std::env::var_os("PROTO_HWDEC").is_some()) as u32)?;
            if o.processing {
                ra.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            }
            if let Some(m) = &manager {
                ra.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m)?;
            }
        }
        let p = wide_path(src);
        let reader = MFCreateSourceReaderFromURL(PCWSTR(p.as_ptr()), &ra)?;
        let list = mp4::streams(&reader);
        let (vs, vnative, _) = list.iter().find(|s| s.2).cloned().ok_or("絵のトラックが無い")?;
        let audio = if o.keep_audio { list.iter().find(|s| !s.2).cloned() } else { None };
        let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
        reader.SetStreamSelection(all, false)?;
        reader.SetStreamSelection(vs, true)?;
        if let Some((a, _, _)) = &audio {
            reader.SetStreamSelection(*a, true)?;
        }
        let size = vnative.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        let rate = vnative.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(mp4::pack(30, 1));
        let frame_dur = 10_000_000 * (rate as u32 as i64).max(1) / ((rate >> 32) as i64).max(1);

        // 書く方
        let wa = mp4::attributes()?;
        wa.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let (vin, vout_type) = if o.reencode {
            // メモリーを通すときは、エンコーダーもソフトウェアにする。GPU のエンコーダーにメモリーの NV12 を渡すと、
            // 高さが 16 の倍数でない動画で、色の面の場所を取り違えた（322x242 で色がずれ、320x240 では合った）
            wa.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, (manager.is_some() || std::env::var_os("PROTO_HWENC").is_some()) as u32)?;
            wa.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if let Some(m) = &manager {
                wa.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m)?;
            }
            // 復号した絵は NV12 で受け取る（色は変えない）
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(vs, None, &t)?;
            let cur = reader.GetCurrentMediaType(vs)?;
            let ds = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
            st.decoded = ((ds >> 32) as u32, ds as u32);
            if std::env::var_os("PROTO_DEBUG").is_some() {
                let g = |t: &IMFMediaType, k: &GUID| t.GetUINT32(k).map(|v| v as i32).ok();
                for (name, t) in [("元", &vnative), ("復号", &cur)] {
                    eprintln!(
                        "    {}: 行の幅 {:?}、色の幅 {:?}、行列 {:?}、原色 {:?}、変え方 {:?}、ビット レート {:?}",
                        name,
                        g(t, &MF_MT_DEFAULT_STRIDE),
                        g(t, &MF_MT_VIDEO_NOMINAL_RANGE),
                        g(t, &MF_MT_YUV_MATRIX),
                        g(t, &MF_MT_VIDEO_PRIMARIES),
                        g(t, &MF_MT_TRANSFER_FUNCTION),
                        g(t, &MF_MT_AVG_BITRATE)
                    );
                }
            }
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            let native_rate = vnative.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(0);
            st.bitrate = ((if native_rate > 0 { native_rate } else { rec::bitrate_for(w, h) }) as f64 * o.bitrate_scale) as u32;
            out.SetUINT32(&MF_MT_AVG_BITRATE, st.bitrate)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, mp4::pack(st.decoded.0, st.decoded.1))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, mp4::pack(1, 1))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            // 色の決まりは、元の動画に書いてあるものを写す
            // 入力の形は、録画と同じ作り方にする（復号した形をそのまま渡すと、色の決まりがファイルに書かれなかった）
            let fps = ((rate >> 32) as u32 / (rate as u32).max(1)).max(1);
            let inp = if std::env::var_os("PROTO_CURTYPE").is_some() { cur.clone() } else { mp4::video_input_type(st.decoded.0, st.decoded.1, fps, Input::Nv12)? };
            inp.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            for key in [&MF_MT_VIDEO_NOMINAL_RANGE, &MF_MT_YUV_MATRIX, &MF_MT_VIDEO_PRIMARIES, &MF_MT_TRANSFER_FUNCTION] {
                let _ = out.DeleteItem(key);
                let _ = inp.DeleteItem(key);
                copy_attr_u32(&vnative, &out, key);
                copy_attr_u32(&vnative, &inp, key);
            }
            (inp, out)
        } else {
            (vnative.clone(), vnative.clone())
        };
        let pd = wide_path(dst);
        let sw = MFCreateSinkWriterFromURL(PCWSTR(pd.as_ptr()), None::<&IMFByteStream>, &wa)?;
        let vout = sw.AddStream(&vout_type)?;
        sw.SetInputMediaType(vout, &vin, None::<&IMFAttributes>)?;
        let aout = match &audio {
            Some((_, t, _)) => {
                let i = sw.AddStream(t)?;
                sw.SetInputMediaType(i, t, None::<&IMFAttributes>)?;
                Some(i)
            }
            None => None,
        };
        sw.BeginWriting()?;
        st.encoder = if o.reencode { Writer { sw: sw.clone(), video: vout, audio: None }.encoder_name() } else { "写すだけ".into() };

        if o.start > 0 {
            // 開始より前のキー フレームへ行く
            let mut pv = PROPVARIANT::default();
            (*pv.Anonymous.Anonymous).vt = VT_I8;
            (*pv.Anonymous.Anonymous).Anonymous.hVal = o.start;
            reader.SetCurrentPosition(&GUID::zeroed(), &pv)?;
        }
        let any = MF_SOURCE_READER_ANY_STREAM.0 as u32;
        let astream = audio.as_ref().map(|a| a.0);
        let mut t0: Option<i64> = None;
        let mut vend: Option<i64> = None;
        let mut last_end = 0i64;
        // 絵: 1 つ先のコマが届くまで待たせる。コマが出ている間は「このコマの時刻から、次のコマの時刻まで」。
        // コマに付いている長さは、100 ナノ秒の単位に切り捨ててあるので、足すと 1 目盛り足りないことがある
        let mut pending: Option<(i64, i64, IMFSample)> = None;
        // 音: 絵の頭と終わりが決まるまで待たせる
        let mut held: Vec<(i64, IMFSample)> = Vec::new();
        let mut audio_past_end = false;
        let mut eof = false;
        loop {
            // 終わりまで読んだら、待たせていた最後のコマを出す
            let got = if eof { None } else { mp4::read(&reader, any)? };
            let (time, sample, i) = match got {
                Some(g) => g,
                None if !eof => {
                    eof = true;
                    (i64::MAX, None, vs)
                }
                None => break,
            };
            if i == vs && vend.is_none() && (sample.is_some() || eof) {
                if let Some((pt, pd, ps)) = pending.take() {
                    // 待たせていたコマは、pt から next まで出ている
                    let next = if eof { pt + pd } else { time };
                    if next > o.start && pt <= o.end {
                        let base = *t0.get_or_insert(pt);
                        let ps = if o.reencode && manager.is_none() { repack(&ps, st.decoded.0, st.decoded.1, pd)? } else { ps };
                        ps.SetSampleTime(pt - base)?;
                        if let Ok(dts) = ps.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                            ps.SetUINT64(&MFSampleExtension_DecodeTimestamp, (dts as i64 - base) as u64)?;
                        }
                        sw.WriteSample(vout, &ps)?;
                        last_end = next;
                        st.frames += 1;
                    }
                }
                if eof || (time > o.end && t0.is_some()) {
                    // 終了を含むコマは、もう書いた
                    vend = Some(last_end);
                    if !eof {
                        reader.SetStreamSelection(vs, false)?;
                    }
                } else if let Some(sample) = sample {
                    let d = sample.GetSampleDuration().ok().filter(|d| *d > 0).unwrap_or(frame_dur);
                    pending = Some((time, d, sample));
                }
            } else if Some(i) == astream {
                if let Some(sample) = sample {
                    held.push((time, sample));
                }
            }
            if let (Some(base), Some(ao)) = (t0, aout) {
                let known_end = vend.unwrap_or(last_end);
                let mut rest = Vec::new();
                for (t, s) in held.drain(..) {
                    if t < base {
                        continue;
                    }
                    if t < known_end {
                        s.SetSampleTime(t - base)?;
                        sw.WriteSample(ao, &s)?;
                        st.audio += 1;
                    } else if vend.is_none() {
                        rest.push((t, s));
                    } else {
                        audio_past_end = true;
                    }
                }
                held = rest;
            }
            if eof || (vend.is_some() && (aout.is_none() || audio_past_end)) {
                break;
            }
        }
        // 動画の終わりまで読んだとき
        if let (Some(base), Some(ao)) = (t0, aout) {
            for (t, s) in held.drain(..) {
                if t >= base && t < vend.unwrap_or(last_end) {
                    s.SetSampleTime(t - base)?;
                    sw.WriteSample(ao, &s)?;
                    st.audio += 1;
                }
            }
        }
        sw.Finalize()?;
        st.t0 = t0.ok_or("残るコマが無い")?;
        st.vend = vend.unwrap_or(last_end);
    }
    st.secs = began.elapsed().as_secs_f64();
    Ok(st)
}

/// メモリーの上の NV12 を、すき間の無い並び（幅 w、明るさ h 行、色 h/2 行）に詰め直す。
/// 復号した絵は、高さが 16 の倍数に切り上げられた並びで届く（242 行の絵が 256 行）。そのまま渡すと、色の面の場所がずれる
fn repack(sample: &IMFSample, w: u32, h: u32, duration: i64) -> Res<IMFSample> {
    unsafe {
        let buf = sample.GetBufferByIndex(0)?;
        let b2: IMF2DBuffer2 = buf.cast()?;
        let (mut line0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
        b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut line0, &mut pitch, &mut start, &mut len)?;
        let r = (|| -> Res<IMFSample> {
            if pitch <= 0 {
                return Err("行の並びが下から".into());
            }
            let pitch = pitch as usize;
            let (w, h) = (w as usize, h as usize);
            // 明るさの面の行の数（切り上げられた高さ）
            let rows = (len as usize / pitch) * 2 / 3;
            if rows < h || pitch < w {
                return Err(format!("絵の並びが読めない（行の幅 {}、長さ {}、{}x{}）", pitch, len, w, h).into());
            }
            if std::env::var_os("PROTO_DEBUG").is_some() {
                eprintln!("    詰め直す: 行の幅 {}、行 {}（絵は {}x{}）、長さ {}", pitch, rows, w, h, len);
            }
            let mut out = vec![0u8; w * h * 3 / 2];
            for y in 0..h {
                out[y * w..(y + 1) * w].copy_from_slice(std::slice::from_raw_parts(line0.add(y * pitch), w));
            }
            let uv = line0.add(rows * pitch);
            for y in 0..h / 2 {
                out[(h + y) * w..(h + y + 1) * w].copy_from_slice(std::slice::from_raw_parts(uv.add(y * pitch), w));
            }
            let s = mp4::memory_sample(&out)?;
            s.SetSampleDuration(duration)?;
            Ok(s)
        })();
        b2.Unlock2D()?;
        r
    }
}

/// 動画に書いてある色の決まり（色の幅、行列、原色、変え方）
pub fn color_info(path: &Path) -> Res<String> {
    unsafe {
        let p = wide_path(path);
        let reader = MFCreateSourceReaderFromURL(PCWSTR(p.as_ptr()), None)?;
        let (_, t, _) = mp4::streams(&reader).into_iter().find(|s| s.2).ok_or("絵のトラックが無い")?;
        let g = |k: &GUID| t.GetUINT32(k).map(|v| v.to_string()).unwrap_or("無い".into());
        Ok(format!("色の幅 {}、行列 {}、原色 {}、変え方 {}", g(&MF_MT_VIDEO_NOMINAL_RANGE), g(&MF_MT_YUV_MATRIX), g(&MF_MT_VIDEO_PRIMARIES), g(&MF_MT_TRANSFER_FUNCTION)))
    }
}

/// 動画の作り: キー フレームの時刻、後のコマを見るコマ（B フレーム）があるか
pub fn structure(path: &Path) -> Res<String> {
    let i = mp4::inspect(path)?;
    let keys: Vec<i64> = i.video_samples.iter().filter(|s| s.key).map(|s| s.time).collect();
    let gaps: Vec<f64> = keys.windows(2).map(|p| (p[1] - p[0]) as f64 / 1e7).collect();
    let reordered = i.video_samples.windows(2).filter(|p| p[1].time < p[0].time).count();
    let bytes: u64 = i.video_samples.iter().map(|s| s.len as u64).sum();
    let dur = i.video_end() as f64 / 1e7;
    Ok(format!(
        "コマ {}、キー フレーム {}（間隔 {}）、時刻が前後するコマ {}（0 なら B フレームは無い）、絵 {:.0} kbps、音のかたまり {}",
        i.video_samples.len(),
        keys.len(),
        if gaps.is_empty() { "—".to_string() } else { format!("{:.2}〜{:.2} 秒", gaps.iter().cloned().fold(f64::MAX, f64::min), gaps.iter().cloned().fold(0.0, f64::max)) },
        reordered,
        if dur > 0.0 { bytes as f64 * 8.0 / dur / 1000.0 } else { 0.0 },
        i.audio_samples.len()
    ))
}

struct Seen {
    /// （時刻、コマの番号）
    frames: Vec<(i64, Option<i64>)>,
    /// 取っておく絵（コマの番号 → 絵）
    kept: Vec<(i64, Vec<u8>)>,
    /// まん中が白くなった時刻
    flashes: Vec<i64>,
    w: i32,
    h: i32,
}

/// 動画を復号して、コマの番号を読む。keep に入っている番号（None なら、最初・まん中あたり・最後を、あとで選べるよう全部は取らない）の絵を取っておく
fn scan(path: &Path, keep: &dyn Fn(usize, i64) -> bool) -> Res<Seen> {
    let mut s = Seen { frames: Vec::new(), kept: Vec::new(), flashes: Vec::new(), w: 0, h: 0 };
    let mut was = false;
    mp4::decode_video(path, |time, w, h, px| {
        let (w, h) = (w as i32, h as i32);
        (s.w, s.h) = (w, h);
        let n = frame_number(px, w);
        if let Some(n) = n {
            if keep(s.frames.len(), n) {
                s.kept.push((n, px.to_vec()));
            }
        }
        let white = bright(px, w, w / 2, h / 2);
        if white && !was {
            s.flashes.push(time);
        }
        was = white;
        s.frames.push((time, n));
        true
    })?;
    Ok(s)
}

/// 2 つの絵の違い: ずらさないときの平均の差と、いちばん合うずれ
fn compare(a: &[u8], b: &[u8], w: i32, h: i32) -> (f64, (i32, i32), [f64; 3]) {
    let mut best = (f64::MAX, (0, 0));
    let mut at0 = 0.0;
    // 色ごとの偏り（a − b の平均）。色の決まりがずれると、ここに出る
    let mut bias = [0f64; 3];
    let n = (w * h) as f64;
    for i in 0..(w * h) as usize {
        for c in 0..3 {
            bias[c] += (a[i * 4 + c] as f64 - b[i * 4 + c] as f64) / n;
        }
    }
    // 全部を見ると遅いので、4 ピクセルおきに見る
    for dy in -2i32..=2 {
        for dx in -2i32..=2 {
            let (mut sum, mut cnt) = (0u64, 0u64);
            let mut y = 2;
            while y < h - 2 {
                let mut x = 2;
                while x < w - 2 {
                    let p = (((y + dy) * w + x + dx) * 4) as usize;
                    let q = ((y * w + x) * 4) as usize;
                    for c in 0..3 {
                        sum += (a[p + c] as i32 - b[q + c] as i32).unsigned_abs() as u64;
                    }
                    cnt += 3;
                    x += 3;
                }
                y += 3;
            }
            let d = sum as f64 / cnt.max(1) as f64;
            if (dx, dy) == (0, 0) {
                at0 = d;
            }
            if d < best.0 {
                best = (d, (dx, dy));
            }
        }
    }
    (at0, best.1, bias)
}

pub struct CheckOptions {
    pub start: i64,
    pub end: i64,
    /// 圧縮し直していないはず（コマの中身が元と同じか見る）
    pub copied: bool,
    pub expect_audio: bool,
}

/// 切り抜いた動画が、元の動画の start〜end になっているかを見る
pub fn check(orig: &Path, cutp: &Path, o: &CheckOptions) -> Res<bool> {
    let mut ok = true;
    let mut note = |good: bool, text: String| {
        println!("    {} {}", if good { "OK" } else { "NG" }, text);
        ok &= good;
    };
    // 切り抜いた方: 最初、まん中、最後の絵を取っておく
    let total = mp4::inspect(cutp)?;
    let n_cut = total.video_samples.len();
    let c = scan(cutp, &|i, _| i == 0 || i == n_cut / 2 || i + 1 == n_cut)?;
    let numbers: Vec<i64> = c.frames.iter().filter_map(|f| f.1).collect();
    if numbers.len() != c.frames.len() || numbers.is_empty() {
        note(false, format!("コマの番号を読めない（{} コマのうち {}）", c.frames.len(), numbers.len()));
        return Ok(false);
    }
    let want_first = o.start * FPS / 10_000_000;
    let (first, last) = (numbers[0], *numbers.last().unwrap());
    note(first == want_first, format!("最初のコマ: {} 番（指したのは {} 番）", first, want_first));
    // 元の動画: 同じ番号の絵を取っておく
    let wanted: Vec<i64> = c.kept.iter().map(|k| k.0).collect();
    let src = scan(orig, &|_, n| wanted.contains(&n))?;
    let src_last = src.frames.iter().filter_map(|f| f.1).max().unwrap_or(0);
    let want_last = (o.end * FPS / 10_000_000).min(src_last);
    note(last == want_last, format!("最後のコマ: {} 番（指したのは {} 番）", last, want_last));
    let in_order = numbers.windows(2).all(|p| p[1] == p[0] + 1);
    note(in_order && numbers.len() as i64 == want_last - want_first + 1, format!("コマの数: {}（{} のはず）、番号が 1 つずつ進む: {}", numbers.len(), want_last - want_first + 1, in_order));
    // 時刻: 頭が 0 で、元と同じ間隔
    let worst = c.frames.iter().zip(&numbers).map(|(f, n)| (f.0 - (frame_time(*n) - frame_time(first))).abs()).max().unwrap_or(0);
    note(worst <= 10_000, format!("コマの時刻: 頭 {:.4} 秒、元とのずれは最大 {:.2} ミリ秒", c.frames[0].0 as f64 / 1e7, worst as f64 / 1e4));
    // 絵: 同じ番号のコマと比べる
    note((c.w, c.h) == (src.w, src.h), format!("大きさ: {}x{}（元は {}x{}）", c.w, c.h, src.w, src.h));
    if (c.w, c.h) == (src.w, src.h) {
        for (n, px) in &c.kept {
            if let Some((_, spx)) = src.kept.iter().find(|k| k.0 == *n) {
                let (d, shift, bias) = compare(px, spx, c.w, c.h);
                let good = shift == (0, 0) && if o.copied { d == 0.0 } else { d < 10.0 && bias.iter().all(|v| v.abs() < 1.5) };
                note(good, format!("{} 番の絵: 元との色の差 平均 {:.2}（0〜255）、色ごとの偏り B {:+.2} G {:+.2} R {:+.2}、いちばん合うずれ {:?}", n, d, bias[0], bias[1], bias[2], shift));
            } else {
                note(false, format!("{} 番の絵が、元の動画に無い", n));
            }
        }
    }
    // 比べるもの: 元の動画そのものの粗さ（描いた絵との差）
    if let Some((n, spx)) = src.kept.first() {
        let base = testwin::blocks(src.w, src.h, 23);
        let mut drawn = base.clone();
        draw(&mut drawn, &base, src.w, src.h, *n);
        let (d, _, bias) = compare(spx, &drawn, src.w, src.h);
        println!("    （元の動画の {} 番と、描いた絵との色の差: 平均 {:.2}、偏り B {:+.2} G {:+.2} R {:+.2}）", n, d, bias[0], bias[1], bias[2]);
        if let Some((_, px)) = c.kept.iter().find(|k| k.0 == *n) {
            let (d, _, bias) = compare(px, &drawn, src.w, src.h);
            println!("    （切り抜いた動画の {} 番と、描いた絵との色の差: 平均 {:.2}、偏り B {:+.2} G {:+.2} R {:+.2}）", n, d, bias[0], bias[1], bias[2]);
        }
    }
    // 圧縮し直していないなら、コマの中身が元と同じ
    if o.copied {
        let a = mp4::inspect(orig)?;
        let from = a.video_samples.iter().position(|s| s.time == frame_time(first));
        let same = from.is_some_and(|from| total.video_samples.iter().enumerate().all(|(k, s)| a.video_samples.get(from + k).is_some_and(|q| q.hash == s.hash && q.len == s.len)));
        note(same, format!("絵のコマの中身が元と同じ（圧縮し直していない）: {}", same));
    }
    // 音
    note(total.audio.is_some() == o.expect_audio, format!("音のトラック: {}", if total.audio.is_some() { "ある" } else { "無い" }));
    if total.audio.is_some() && o.expect_audio {
        let (afirst, pcm) = mp4::decode_audio(cutp)?;
        let tones: Vec<i64> = crate::audio::find_tones(&pcm, TONE_HZ).into_iter().map(|f| afirst + mp4::frames_to_hns(f)).collect();
        // 元の動画では、k 秒ちょうどに鳴る。切ったあとは、頭の分だけ前に動く
        let t0 = frame_time(first);
        let vend = frame_time(last + 1);
        // 切る場所が音の途中なら、残った分（30 ミリ秒より長ければ）が、頭から鳴る
        let want: Vec<i64> = (1..).map(|k| k * 10_000_000).take_while(|t| *t < vend).filter(|t| (*t + 1_500_000).min(vend) - (*t).max(t0) >= 300_000).map(|t| t.max(t0) - t0).collect();
        let ms = |v: &[i64]| v.iter().map(|t| (*t as f64 / 1e4).round() / 1e3).collect::<Vec<_>>();
        if tones.len() == want.len() && !want.is_empty() {
            let worst = tones.iter().zip(&want).map(|(a, b)| (a - b).abs()).max().unwrap_or(0);
            note(worst <= 250_000, format!("音の鳴り始め: {} 回、あるはずの時刻とのずれは最大 {:.1} ミリ秒", tones.len(), worst as f64 / 1e4));
            let av: Vec<f64> = c.flashes.iter().zip(&tones).map(|(v, a)| (a - v) as f64 / 1e4).collect();
            if c.flashes.len() == tones.len() {
                let worst = av.iter().fold(0f64, |m, v| m.max(v.abs()));
                note(worst <= 40.0, format!("音と絵のずれ（音 − 絵）: {:?} ミリ秒", av.iter().map(|v| v.round()).collect::<Vec<_>>()));
            } else {
                note(false, format!("絵が白くなった回数 {} と、音の回数 {} が合わない", c.flashes.len(), tones.len()));
            }
        } else {
            note(false, format!("音の鳴り始めが合わない: あった {:?}、あるはず {:?}（秒）", ms(&tones), ms(&want)));
        }
        // 切った頭と、音が鳴っていないはずの所に、雑音が無いか（いちばん大きい振れ。32768 が最大）
        let quiet = |from: i64, to: i64| -> i32 {
            let (a, b) = (((from - afirst).max(0) * 48 / 10_000) as usize * 2, ((to - afirst).max(0) * 48 / 10_000) as usize * 2);
            pcm.get(a..b.min(pcm.len())).map_or(0, |p| p.iter().map(|v| (*v as i32).abs()).max().unwrap_or(0))
        };
        let head_in_tone = want.first() == Some(&0);
        if !head_in_tone {
            let peak = quiet(0, 500_000);
            note(peak < 330, format!("切った頭の 50 ミリ秒の音: いちばん大きい振れ {}（32768 が最大。鳴っていないはずの所）", peak));
        }
        if let Some(first_tone) = want.iter().find(|t| **t > 3_000_000) {
            let peak = quiet(1_000_000, first_tone - 500_000);
            note(peak < 330, format!("最初の音の前の、鳴っていないはずの所: いちばん大きい振れ {}", peak));
        }
        let aend = total.audio_end();
        let vlen = total.video_end();
        note((aend - vlen).abs() <= 500_000, format!("長さ: 絵 {:.3} 秒、音 {:.3} 秒（音の頭 {:.3} 秒）", vlen as f64 / 1e7, aend as f64 / 1e7, total.audio_samples.first().map(|s| s.time).unwrap_or(0) as f64 / 1e7));
    }
    Ok(ok)
}
