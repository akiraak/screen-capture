//! MP4 の読み書き（Media Foundation）。書く（H.264 + AAC）、中を調べる、絵と音を戻す、音を取り除く。

use std::path::Path;

use windows::core::{Interface, Result, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;

use crate::common::wide_path;

pub const AUDIO_RATE: u32 = 48000;
pub const AUDIO_CH: u32 = 2;

pub fn startup() -> Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
}

pub fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

pub fn attributes() -> Result<IMFAttributes> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 4)?;
        Ok(a.unwrap())
    }
}

/// 絵の渡し方
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Input {
    /// GPU の上で、自分で色を変えたもの（NV12、BT.709、16〜235）。色の決まりを自分で決められる
    Nv12,
    /// GPU のテクスチャ（BGRA）のまま。色を変えるのは Media Foundation に任せる
    Bgra,
    /// メモリー（BGRX、上の行から）。色を変えるのは Media Foundation に任せる
    Memory,
}

/// 色の決まり（BT.709、16〜235）を書く
fn set_bt709(t: &IMFMediaType) -> Result<()> {
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
    }
}

/// 絵の入力の形（圧縮の前）
pub fn video_input_type(w: u32, h: u32, fps: u32, input: Input) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(
            &MF_MT_SUBTYPE,
            match input {
                Input::Nv12 => &MFVideoFormat_NV12,
                Input::Bgra => &MFVideoFormat_ARGB32,
                Input::Memory => &MFVideoFormat_RGB32,
            },
        )?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        if input == Input::Nv12 {
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
            set_bt709(&t)?;
        } else {
            // 上の行から（指定しないと、RGB は下の行からと見なされて、上下が逆になる）
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)?;
            // 画面の色は 0〜255 をすべて使う
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
        }
        Ok(t)
    }
}

pub struct Writer {
    pub sw: IMFSinkWriter,
    pub video: u32,
    pub audio: Option<u32>,
}

// IMFSinkWriter は、どのスレッドから呼んでもよい（絵と音を別のスレッドから書く）
unsafe impl Send for Writer {}
unsafe impl Sync for Writer {}

pub struct WriterOptions<'a> {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub audio: bool,
    pub input: Input,
    /// GPU のテクスチャを渡すとき
    pub manager: Option<&'a IMFDXGIDeviceManager>,
    /// GPU のエンコーダーを使ってよいか
    pub hw: bool,
    /// 断片化した MP4 にするか（落ちても、そこまでが読める形）
    pub fragmented: bool,
}

impl Writer {
    pub fn create(path: &Path, o: &WriterOptions) -> Result<Writer> {
        unsafe {
            let attrs = attributes()?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, o.hw as u32)?;
            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
            attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, if o.fragmented { &MFTranscodeContainerType_FMPEG4 } else { &MFTranscodeContainerType_MPEG4 })?;
            if let Some(m) = o.manager {
                attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m)?;
            }
            let p = wide_path(path);
            let sw = MFCreateSinkWriterFromURL(PCWSTR(p.as_ptr()), None::<&IMFByteStream>, &attrs)?;

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, o.bitrate)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(o.w, o.h))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(o.fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            // 色の決まり（BT.709、16〜235）を書いておく。再生する側が同じ決まりで戻せるように
            // 色の決まりをファイルに書くのは、自分で色を変えたときだけ。
            // Media Foundation に任せると、小さい動画は BT.601、大きい動画は BT.709 で変えるので、決めて書くと食い違う
            if o.input == Input::Nv12 {
                set_bt709(&out)?;
            }
            let video = sw.AddStream(&out)?;
            let inp = video_input_type(o.w, o.h, o.fps, o.input)?;
            sw.SetInputMediaType(video, &inp, None::<&IMFAttributes>)?;

            let audio = if o.audio {
                let out = MFCreateMediaType()?;
                out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CH)?;
                out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24000)?; // 192 kbps
                let audio = sw.AddStream(&out)?;
                sw.SetInputMediaType(audio, &pcm_type()?, None::<&IMFAttributes>)?;
                Some(audio)
            } else {
                None
            };
            sw.BeginWriting()?;
            Ok(Writer { sw, video, audio })
        }
    }

    /// 絵を圧縮している部品（GPU のエンコーダーか、Windows のソフトウェアのものか）
    pub fn encoder_name(&self) -> String {
        unsafe {
            let mut p = std::ptr::null_mut();
            if self.sw.GetServiceForStream(self.video, &GUID::zeroed(), &IMFTransform::IID, &mut p).is_err() || p.is_null() {
                return "?".into();
            }
            let t = IMFTransform::from_raw(p);
            let Ok(a) = t.GetAttributes() else { return "ソフトウェア（属性なし）".into() };
            let mut buf = [0u16; 256];
            let mut len = 0;
            let name = match a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len)) {
                Ok(()) => String::from_utf16_lossy(&buf[..len as usize]),
                Err(_) => String::new(),
            };
            let hw = a.GetString(&MFT_ENUM_HARDWARE_URL_Attribute, &mut buf, Some(&mut len)).is_ok();
            let is_async = a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            let d3d = a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0;
            format!("{}{}{}{}", if hw || is_async { "GPU" } else { "ソフトウェア" }, if name.is_empty() { String::new() } else { format!("「{}」", name) }, if is_async { "・非同期" } else { "" }, if d3d { "・テクスチャ可" } else { "" })
        }
    }

    pub fn write_video(&self, sample: &IMFSample, time: i64, duration: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.sw.WriteSample(self.video, sample)
        }
    }

    /// 音（16 ビット、2 チャンネル、48 kHz）を書く。start は、何サンプル目から始まるか
    pub fn write_audio(&self, pcm: &[i16], start: i64) -> Result<()> {
        let Some(stream) = self.audio else { return Ok(()) };
        let frames = pcm.len() as i64 / AUDIO_CH as i64;
        unsafe {
            let bytes = std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2);
            let sample = memory_sample(bytes)?;
            sample.SetSampleTime(frames_to_hns(start))?;
            sample.SetSampleDuration(frames_to_hns(start + frames) - frames_to_hns(start))?;
            self.sw.WriteSample(stream, &sample)
        }
    }

    pub fn finish(&self) -> Result<()> {
        unsafe { self.sw.Finalize() }
    }
}

pub fn frames_to_hns(frames: i64) -> i64 {
    (frames as i128 * 10_000_000 / AUDIO_RATE as i128) as i64
}

pub fn hns_to_frames(hns: i64) -> i64 {
    (hns as i128 * AUDIO_RATE as i128).div_euclid(10_000_000) as i64
}

pub fn pcm_type() -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CH)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, AUDIO_CH * 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_RATE * AUDIO_CH * 2)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(t)
    }
}

/// メモリーの中身を写したサンプルを作る
pub fn memory_sample(data: &[u8]) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        Ok(sample)
    }
}

// ---- 読む ----

#[derive(Debug, Clone, PartialEq)]
pub struct SampleInfo {
    pub time: i64,
    pub duration: i64,
    pub len: u32,
    /// 中身の指紋（圧縮し直していないことを確かめるため）
    pub hash: u64,
    pub key: bool,
}

#[derive(Debug, Default)]
pub struct Info {
    /// 幅、高さ、形（H264 など）
    pub video: Option<(u32, u32, String)>,
    /// 1 秒あたりのサンプル数、チャンネルの数、形
    pub audio: Option<(u32, u32, String)>,
    pub video_samples: Vec<SampleInfo>,
    pub audio_samples: Vec<SampleInfo>,
}

impl Info {
    pub fn video_end(&self) -> i64 {
        self.video_samples.iter().map(|s| s.time + s.duration).max().unwrap_or(0)
    }
    pub fn audio_end(&self) -> i64 {
        self.audio_samples.iter().map(|s| s.time + s.duration).max().unwrap_or(0)
    }
}

fn fourcc(g: &GUID) -> String {
    let b = g.data1.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic()) {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("{:#x}", g.data1)
    }
}

fn fnv(data: &[u8], mut h: u64) -> u64 {
    for b in data {
        h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

fn open_reader(path: &Path, processing: bool) -> Result<IMFSourceReader> {
    unsafe {
        let attrs = attributes()?;
        if processing {
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        }
        let p = wide_path(path);
        MFCreateSourceReaderFromURL(PCWSTR(p.as_ptr()), &attrs)
    }
}

/// ストリームの番号と種類（絵か音か）を並べる
pub fn streams(reader: &IMFSourceReader) -> Vec<(u32, IMFMediaType, bool)> {
    let mut v = Vec::new();
    unsafe {
        for i in 0.. {
            let Ok(t) = reader.GetNativeMediaType(i, 0) else { break };
            let Ok(major) = t.GetGUID(&MF_MT_MAJOR_TYPE) else { continue };
            if major == MFMediaType_Video {
                v.push((i, t, true));
            } else if major == MFMediaType_Audio {
                v.push((i, t, false));
            }
        }
    }
    v
}

/// サンプルを 1 つ読む。終わりなら None。返すのは（時刻、サンプル、読んだストリームの番号）
pub fn read(reader: &IMFSourceReader, stream: u32) -> Result<Option<(i64, Option<IMFSample>, u32)>> {
    unsafe {
        let (mut actual, mut flags, mut time, mut sample) = (0u32, 0u32, 0i64, None);
        reader.ReadSample(stream, 0, Some(&mut actual), Some(&mut flags), Some(&mut time), Some(&mut sample))?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        Ok(Some((time, sample, actual)))
    }
}

fn sample_info(sample: &IMFSample, time: i64) -> Result<SampleInfo> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        buf.Lock(&mut p, None, Some(&mut len))?;
        let hash = fnv(std::slice::from_raw_parts(p, len as usize), 0xcbf29ce484222325);
        buf.Unlock()?;
        let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        Ok(SampleInfo { time, duration: sample.GetSampleDuration().unwrap_or(0), len, hash, key })
    }
}

/// 圧縮したままのサンプルを数える（復号しない）
pub fn inspect(path: &Path) -> Result<Info> {
    let reader = open_reader(path, false)?;
    let mut info = Info::default();
    let (mut video, mut audio) = (u32::MAX, u32::MAX);
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        for (i, t, is_video) in streams(&reader) {
            let sub = fourcc(&t.GetGUID(&MF_MT_SUBTYPE)?);
            if is_video && info.video.is_none() {
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                info.video = Some(((size >> 32) as u32, size as u32, sub));
                video = i;
            } else if !is_video && info.audio.is_none() {
                info.audio = Some((t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?, t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?, sub));
                audio = i;
            } else {
                continue;
            }
            reader.SetStreamSelection(i, true)?;
        }
        // 絵と音を、ファイルに並んでいる順に 1 回で読む
        while let Some((time, sample, i)) = read(&reader, MF_SOURCE_READER_ANY_STREAM.0 as u32)? {
            let Some(s) = sample else { continue };
            if i == video {
                info.video_samples.push(sample_info(&s, time)?);
            } else if i == audio {
                info.audio_samples.push(sample_info(&s, time)?);
            }
        }
    }
    Ok(info)
}

/// 絵を 1 コマずつ戻して f に渡す（時刻、幅、高さ、BGRX の上の行から）。f が false を返したらやめる
pub fn decode_video(path: &Path, mut f: impl FnMut(i64, u32, u32, &[u8]) -> bool) -> Result<()> {
    let reader = open_reader(path, true)?;
    unsafe {
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(stream, None, &t)?;
        let cur = reader.GetCurrentMediaType(stream)?;
        let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        while let Some((time, sample, _)) = read(&reader, stream)? {
            let Some(sample) = sample else { continue };
            let buf = sample.GetBufferByIndex(0)?;
            let row_len = (w * 4) as usize;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
                b2.Lock2D(&mut p, &mut pitch)?;
                for row in 0..h as usize {
                    let src = std::slice::from_raw_parts(p.offset(row as isize * pitch as isize), row_len);
                    px[row * row_len..(row + 1) * row_len].copy_from_slice(src);
                }
                b2.Unlock2D()?;
            } else {
                // 行の並びは、形に書いてある（負なら下の行から）
                let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32).unwrap_or(w as i32 * 4);
                if std::env::var_os("PROTO_DEBUG").is_some() {
                    eprintln!("decode: stride attr {:?}, len {:?}, {}x{}", cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32), buf.GetCurrentLength(), w, h);
                }
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                for row in 0..h as usize {
                    let at = if stride < 0 { h as usize - 1 - row } else { row } * stride.unsigned_abs() as usize;
                    px[row * row_len..(row + 1) * row_len].copy_from_slice(std::slice::from_raw_parts(p.add(at), row_len));
                }
                buf.Unlock()?;
            }
            if !f(time, w, h, &px) {
                break;
            }
        }
    }
    Ok(())
}

/// 音をすべて戻す（16 ビット、2 チャンネル、48 kHz）。返すのは（最初のサンプルの時刻、サンプル）
pub fn decode_audio(path: &Path) -> Result<(i64, Vec<i16>)> {
    let reader = open_reader(path, false)?;
    let mut out = Vec::new();
    let mut first = None;
    unsafe {
        let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        reader.SetCurrentMediaType(stream, None, &pcm_type()?)?;
        while let Some((time, sample, _)) = read(&reader, stream)? {
            let Some(sample) = sample else { continue };
            first.get_or_insert(time);
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            buf.Lock(&mut p, None, Some(&mut len))?;
            let s = std::slice::from_raw_parts(p as *const i16, len as usize / 2);
            out.extend_from_slice(s);
            buf.Unlock()?;
        }
    }
    Ok((first.unwrap_or(0), out))
}

/// 音のトラックを取り除いた MP4 を作る。絵は圧縮し直さず、そのまま写す
pub fn strip_audio(src: &Path, dst: &Path) -> Result<()> {
    let reader = open_reader(src, false)?;
    unsafe {
        let Some((stream, vtype, _)) = streams(&reader).into_iter().find(|s| s.2) else {
            return Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "絵のトラックが無い"));
        };
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(stream, true)?;
        let attrs = attributes()?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let p = wide_path(dst);
        let sw = MFCreateSinkWriterFromURL(PCWSTR(p.as_ptr()), None::<&IMFByteStream>, &attrs)?;
        // 出力と入力を同じ形にすると、圧縮し直さずに通す
        let out = sw.AddStream(&vtype)?;
        sw.SetInputMediaType(out, &vtype, None::<&IMFAttributes>)?;
        sw.BeginWriting()?;
        while let Some((time, sample, _)) = read(&reader, stream)? {
            match sample {
                Some(s) => sw.WriteSample(out, &s)?,
                None => sw.SendStreamTick(out, time)?,
            }
        }
        sw.Finalize()
    }
}

/// この PC にある H.264 のエンコーダーの名前（GPU のものと、ソフトウェアのもの）
pub fn h264_encoders() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        for (flag, label) in [(MFT_ENUM_FLAG_HARDWARE, "GPU"), (MFT_ENUM_FLAG_SYNCMFT, "ソフトウェア")] {
            let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
            if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flag | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&info), &mut list, &mut count).is_err() {
                continue;
            }
            for i in 0..count as usize {
                if let Some(act) = (*list.add(i)).take() {
                    let mut buf = [0u16; 256];
                    let mut len = 0;
                    let _ = act.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len));
                    out.push(format!("{}: {}", label, String::from_utf16_lossy(&buf[..len as usize])));
                }
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as _));
        }
    }
    out
}
