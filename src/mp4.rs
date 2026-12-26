//! MP4 の読み書き（Media Foundation）。書く（H.264 + AAC）、中を調べる、音を取り除く。
//!
//! Media Foundation の DLL（mfplat.dll、mfreadwrite.dll）は、遅れて読む（build.rs）。
//! Windows の N エディションには入っていないので、使う前に available() で確かめること。

use std::path::Path;
use std::sync::OnceLock;

use windows::core::{w, Interface, Result, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::LibraryLoader::LoadLibraryW;

pub const AUDIO_RATE: u32 = 48000;
pub const AUDIO_CH: u32 = 2;

/// Media Foundation が、この Windows にあるか
pub fn available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| unsafe { LoadLibraryW(w!("mfplat.dll")).is_ok() && LoadLibraryW(w!("mfreadwrite.dll")).is_ok() })
}

/// Media Foundation を使っている間、持っておく。Media Foundation のものをすべて放してから、最後に放すこと
pub struct Session(());

impl Session {
    pub fn start() -> Result<Session> {
        if !available() {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_NOTIMPL, "この Windows には Media Foundation が無い"));
        }
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Session(()))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn pack(a: u32, b: u32) -> u64 {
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    /// GPU の上で、自分で色を変えたもの（NV12、BT.709、16〜235）
    Nv12,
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
        t.SetGUID(&MF_MT_SUBTYPE, if input == Input::Nv12 { &MFVideoFormat_NV12 } else { &MFVideoFormat_RGB32 })?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        if input == Input::Nv12 {
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
            set_bt709(&t)?;
        } else {
            // 上の行から（書かないと、RGB は下の行からと見なされて、上下が逆になる）
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)?;
            // 画面の色は 0〜255 をすべて使う
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
        }
        Ok(t)
    }
}

pub struct Writer {
    sw: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
}

// IMFSinkWriter は、どのスレッドから呼んでもよい（絵と音を別のスレッドから書く）
unsafe impl Send for Writer {}
unsafe impl Sync for Writer {}

pub struct WriterOptions<'a> {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// 音のトラックを作るか
    pub audio: bool,
    pub input: Input,
    /// GPU のテクスチャを渡すとき
    pub manager: Option<&'a IMFDXGIDeviceManager>,
}

impl Writer {
    pub fn create(path: &Path, o: &WriterOptions) -> Result<Writer> {
        unsafe {
            let attrs = attributes()?;
            // GPU のエンコーダーがあれば使う
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            // 録りながら書くので、ためこまない
            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
            attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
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
            // 色の決まりをファイルに書くのは、自分で色を変えたときだけ。
            // Media Foundation に任せると、小さい動画は BT.601 で変えるので、BT.709 と書くと食い違う
            if o.input == Input::Nv12 {
                set_bt709(&out)?;
            }
            let video = sw.AddStream(&out)?;
            sw.SetInputMediaType(video, &video_input_type(o.w, o.h, o.fps, o.input)?, None::<&IMFAttributes>)?;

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

    /// 絵を圧縮している部品（試験で出す）
    pub fn encoder_name(&self) -> String {
        unsafe {
            let mut p = std::ptr::null_mut();
            if self.sw.GetServiceForStream(self.video, &GUID::zeroed(), &IMFTransform::IID, &mut p).is_err() || p.is_null() {
                return "?".into();
            }
            let t = IMFTransform::from_raw(p);
            let gpu = t.GetAttributes().map(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0).unwrap_or(false);
            if gpu { "GPU" } else { "ソフトウェア" }.into()
        }
    }

    pub fn write_video(&self, sample: &IMFSample, time: i64, duration: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.sw.WriteSample(self.video, sample)
        }
    }

    /// 音（16 ビット、2 チャンネル、48 kHz）を書く。start は、動画の頭から何サンプル目か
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

    /// ファイルを閉じる。これを呼ばないと、MP4 は読めない
    pub fn finish(&self) -> Result<()> {
        unsafe { self.sw.Finalize() }
    }
}

/// 音のサンプルの数 → 時間（100 ナノ秒の単位）
pub fn frames_to_hns(frames: i64) -> i64 {
    (frames as i128 * 10_000_000 / AUDIO_RATE as i128) as i64
}

/// 時間（100 ナノ秒の単位）→ 音のサンプルの数（切り捨て）
pub fn hns_to_frames(hns: i64) -> i64 {
    (hns as i128 * AUDIO_RATE as i128).div_euclid(10_000_000) as i64
}

fn pcm_type() -> Result<IMFMediaType> {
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

fn open_reader(path: &Path, processing: bool) -> Result<IMFSourceReader> {
    unsafe {
        let attrs = attributes()?;
        if processing {
            // 絵を RGB に戻すとき、大きさと色を正しく直してもらう
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        }
        let p = wide_path(path);
        MFCreateSourceReaderFromURL(PCWSTR(p.as_ptr()), &attrs)
    }
}

/// ストリームの番号と形、絵か音か
fn streams(reader: &IMFSourceReader) -> Vec<(u32, IMFMediaType, bool)> {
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
fn read(reader: &IMFSourceReader, stream: u32) -> Result<Option<(i64, Option<IMFSample>, u32)>> {
    unsafe {
        let (mut actual, mut flags, mut time, mut sample) = (0u32, 0u32, 0i64, None);
        reader.ReadSample(stream, 0, Some(&mut actual), Some(&mut flags), Some(&mut time), Some(&mut sample))?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        Ok(Some((time, sample, actual)))
    }
}

/// 動画の大きさと、音があるか
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub w: i32,
    pub h: i32,
    pub has_audio: bool,
}

/// 動画を開いて、大きさと、音があるかを見る
pub fn probe(path: &Path) -> Result<Probe> {
    let reader = open_reader(path, false)?;
    let list = streams(&reader);
    let Some((_, t, _)) = list.iter().find(|s| s.2) else {
        return Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "絵のトラックが無い"));
    };
    let size = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE)? };
    Ok(Probe { w: (size >> 32) as i32, h: size as u32 as i32, has_audio: list.iter().any(|s| !s.2) })
}

/// 音のトラックを取り除いた MP4 を、dst に作る。絵は圧縮し直さず、そのまま写す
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

// ---- 試験で使う（--selftest） ----

#[derive(Debug, Clone, PartialEq)]
pub struct SampleInfo {
    pub time: i64,
    pub duration: i64,
    pub len: u32,
    /// 中身の指紋（圧縮し直していないことを確かめるため）
    pub hash: u64,
}

#[derive(Debug, Default)]
pub struct Info {
    /// 幅と高さ
    pub video: Option<(i32, i32)>,
    pub has_audio: bool,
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

fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3))
}

fn sample_info(sample: &IMFSample, time: i64) -> Result<SampleInfo> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        buf.Lock(&mut p, None, Some(&mut len))?;
        let hash = fnv(std::slice::from_raw_parts(p, len as usize));
        buf.Unlock()?;
        Ok(SampleInfo { time, duration: sample.GetSampleDuration().unwrap_or(0), len, hash })
    }
}

/// 圧縮したままのサンプルを並べる（復号しない）
pub fn inspect(path: &Path) -> Result<Info> {
    let reader = open_reader(path, false)?;
    let mut info = Info::default();
    let (mut video, mut audio) = (u32::MAX, u32::MAX);
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        for (i, t, is_video) in streams(&reader) {
            if is_video && info.video.is_none() {
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                info.video = Some(((size >> 32) as i32, size as u32 as i32));
                video = i;
            } else if !is_video && !info.has_audio {
                info.has_audio = true;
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
pub fn decode_video(path: &Path, mut f: impl FnMut(i64, i32, i32, &[u8]) -> bool) -> Result<()> {
    let reader = open_reader(path, true)?;
    unsafe {
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(stream, None, &t)?;
        let cur = reader.GetCurrentMediaType(stream)?;
        let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        let row_len = w * 4;
        let mut px = vec![0u8; row_len * h];
        while let Some((time, sample, _)) = read(&reader, stream)? {
            let Some(sample) = sample else { continue };
            let buf = sample.GetBufferByIndex(0)?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
                b2.Lock2D(&mut p, &mut pitch)?;
                for row in 0..h {
                    let src = std::slice::from_raw_parts(p.offset(row as isize * pitch as isize), row_len);
                    px[row * row_len..(row + 1) * row_len].copy_from_slice(src);
                }
                b2.Unlock2D()?;
            } else {
                // 行の並びは、形に書いてある（負なら下の行から）
                let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32).unwrap_or(row_len as i32);
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                for row in 0..h {
                    let at = if stride < 0 { h - 1 - row } else { row } * stride.unsigned_abs() as usize;
                    px[row * row_len..(row + 1) * row_len].copy_from_slice(std::slice::from_raw_parts(p.add(at), row_len));
                }
                buf.Unlock()?;
            }
            if !f(time, w as i32, h as i32, &px) {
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
            out.extend_from_slice(std::slice::from_raw_parts(p as *const i16, len as usize / 2));
            buf.Unlock()?;
        }
    }
    Ok((first.unwrap_or(0), out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_time_conversions() {
        assert_eq!(frames_to_hns(48000), 10_000_000);
        assert_eq!(frames_to_hns(480), 100_000);
        assert_eq!(hns_to_frames(10_000_000), 48000);
        assert_eq!(hns_to_frames(-1), -1); // 動画の頭より前は、負のまま（切り捨て）
        // 行って戻っても、サンプルの数がずれない
        for n in [1, 1023, 1024, 44100, 48001, 12_345_678] {
            assert!((hns_to_frames(frames_to_hns(n)) - n).abs() <= 1, "{}", n);
        }
    }
}
