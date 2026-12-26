//! MP4 の読み書き（Media Foundation）。書く（H.264 + AAC）、中を調べる、切り抜く（音を取り除くのも）。
//!
//! Media Foundation の DLL（mfplat.dll、mfreadwrite.dll）は、遅れて読む（build.rs）。
//! Windows の N エディションには入っていないので、使う前に available() で確かめること。

use std::path::Path;
use std::sync::OnceLock;

use windows::core::{w, Interface, Result, GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::System::Variant::VT_I8;

use crate::gpu::Gpu;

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
        encoder_name_of(&self.sw, self.video)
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

/// 絵を圧縮している部品の名前（GPU か、ソフトウェアか）
fn encoder_name_of(sw: &IMFSinkWriter, stream: u32) -> String {
    unsafe {
        let mut p = std::ptr::null_mut();
        if sw.GetServiceForStream(stream, &GUID::zeroed(), &IMFTransform::IID, &mut p).is_err() || p.is_null() {
            return "?".into();
        }
        let t = IMFTransform::from_raw(p);
        let gpu = t.GetAttributes().map(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0).unwrap_or(false);
        if gpu { "GPU" } else { "ソフトウェア" }.into()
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
    /// 1 コマの長さ（100 ナノ秒の単位）。動画に書いてなければ、1/30 秒
    pub frame_dur: i64,
}

/// 1 コマの長さ（100 ナノ秒の単位）。rate は、上の 32 ビットが分子、下が分母（コマ毎秒）
fn frame_dur_of(rate: u64) -> i64 {
    let (num, den) = ((rate >> 32) as i64, rate as u32 as i64);
    if num <= 0 || den <= 0 {
        return 10_000_000 / 30;
    }
    10_000_000 * den / num
}

/// 動画を開いて、大きさと、音があるかを見る
pub fn probe(path: &Path) -> Result<Probe> {
    let reader = open_reader(path, false)?;
    let list = streams(&reader);
    let Some((_, t, _)) = list.iter().find(|s| s.2) else {
        return Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "絵のトラックが無い"));
    };
    let size = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let frame_dur = frame_dur_of(unsafe { t.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0));
    Ok(Probe { w: (size >> 32) as i32, h: size as u32 as i32, has_audio: list.iter().any(|s| !s.2), frame_dur })
}

// ---- 切り抜く ----

/// 切り抜きの頼み。時刻は、100 ナノ秒の単位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// この時刻を含むコマから残す。0 なら、頭から
    pub start: i64,
    /// この時刻を含むコマまで残す。i64::MAX なら、終わりまで
    pub end: i64,
    /// 音を残すか
    pub keep_audio: bool,
}

impl Cut {
    /// 切らない（音を消すだけ）
    pub fn whole(keep_audio: bool) -> Cut {
        Cut { start: 0, end: i64::MAX, keep_audio }
    }

    /// 絵を圧縮し直すか。開始を動かしたときだけ。
    /// 圧縮し直さずに切れるのは、キー フレーム（数秒に 1 つ）の所だけなので、開始を動かすと、圧縮し直さないと正確に切れない。
    /// 終わりを切るだけなら、そのまま写せる（後ろのコマを書かないだけ）
    pub fn reencodes(&self) -> bool {
        self.start > 0
    }

    /// 範囲を切らないか
    fn is_whole(&self) -> bool {
        self.start <= 0 && self.end == i64::MAX
    }
}

/// コマ（time から next まで出ている）を残すか。開始の時刻を含むコマから、終了の時刻を含むコマまで。
/// 「出ている間」は、次のコマの時刻までで決める。コマに付いている長さは 100 ナノ秒の単位に切り捨ててあるので、
/// 足して決めると、境目ちょうどの開始で 1 コマずれる
fn frame_kept(time: i64, next: i64, c: &Cut) -> bool {
    next > c.start && time <= c.end
}

/// 進み具合（0〜1）。t は、いま書いたコマの時刻。duration は動画の長さ（わからなければ 0）
fn cut_progress(t: i64, c: &Cut, duration: i64) -> f64 {
    let to = if duration > 0 { c.end.min(duration) } else { c.end };
    if to == i64::MAX || to <= c.start {
        return 0.0;
    }
    ((t - c.start) as f64 / (to - c.start) as f64).clamp(0.0, 1.0)
}

/// 切り抜いた結果（試験で見る）
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CutStats {
    /// 書いた絵のコマの数
    pub frames: u32,
    /// 書いた音のかたまりの数
    pub audio_samples: u32,
    /// 絵を圧縮し直したか
    pub reencoded: bool,
    /// 圧縮し直した部品（"GPU"、"ソフトウェア"）。そのまま写したときは空
    pub encoder: String,
    /// 残した最初のコマの、元の動画での時刻
    pub first: i64,
    /// 残した最後のコマの終わりの、元の動画での時刻
    pub end: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    /// 圧縮したまま写す
    Copy,
    /// 圧縮し直す。復号から圧縮まで、GPU の上でつなぐ
    Gpu,
    /// 圧縮し直す。メモリーを通す（復号もエンコーダーもソフトウェア）
    Software,
}

enum CutFail {
    Win(windows::core::Error),
    /// コマが時刻の順に並んでいない（B フレームがある）。そのまま写して切ると、切った先を見ているコマが残る
    OutOfOrder,
}

impl From<windows::core::Error> for CutFail {
    fn from(e: windows::core::Error) -> CutFail {
        CutFail::Win(e)
    }
}

/// src の c の範囲を、dst に書く。元のファイルは変えない。
/// progress には進み具合（0〜1）を渡す。false を返したら、やめる。
/// 返すのは、できたら Some、やめたら None。やめたときと失敗したときは、dst を残さない。
/// Media Foundation を始めてあるスレッド（COM も）で呼ぶこと
pub fn cut(src: &Path, dst: &Path, c: &Cut, progress: &mut dyn FnMut(f64) -> bool) -> Result<Option<CutStats>> {
    // そのまま写せるときは写す。圧縮し直すときは、GPU の上でつなぐ。できない PC では、メモリーを通す
    let ways: &[Way] = if c.reencodes() { &[Way::Gpu, Way::Software] } else { &[Way::Copy, Way::Gpu, Way::Software] };
    cut_ways(src, dst, c, ways, progress)
}

/// 試験用: メモリーを通して圧縮し直す（GPU の上でつなげない PC が通る道）
pub fn cut_in_memory(src: &Path, dst: &Path, c: &Cut, progress: &mut dyn FnMut(f64) -> bool) -> Result<Option<CutStats>> {
    cut_ways(src, dst, c, &[Way::Software], progress)
}

fn cut_ways(src: &Path, dst: &Path, c: &Cut, ways: &[Way], progress: &mut dyn FnMut(f64) -> bool) -> Result<Option<CutStats>> {
    let mut last = None;
    for way in ways {
        let r = cut_with(src, dst, c, *way, progress);
        if !matches!(r, Ok(Some(_))) {
            // ここでは、読む方も書く方も閉じてある
            let _ = std::fs::remove_file(dst);
        }
        match r {
            Ok(done) => return Ok(done),
            Err(CutFail::OutOfOrder) => {}
            // そのまま写せないのは、動画を読めないなど、圧縮し直しても同じわけ
            Err(CutFail::Win(e)) if *way == Way::Copy => return Err(e),
            Err(CutFail::Win(e)) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "この動画は切り抜けない")))
}

/// GPU のデバイスを、Media Foundation に渡す形にする
pub fn device_manager(gpu: &Gpu) -> Result<IMFDXGIDeviceManager> {
    unsafe {
        let (mut token, mut m) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut m)?;
        let m = m.unwrap();
        m.ResetDevice(&gpu.device, token)?;
        Ok(m)
    }
}

fn copy_u32(from: &IMFMediaType, to: &IMFMediaType, key: &GUID) {
    unsafe {
        let _ = to.DeleteItem(key);
        if let Ok(v) = from.GetUINT32(key) {
            let _ = to.SetUINT32(key, v);
        }
    }
}

fn cut_with(src: &Path, dst: &Path, c: &Cut, way: Way, progress: &mut dyn FnMut(f64) -> bool) -> std::result::Result<Option<CutStats>, CutFail> {
    let reencode = way != Way::Copy;
    let mut st = CutStats { reencoded: reencode, ..Default::default() };
    unsafe {
        // 先に作ったものが、最後に放される（読む方と書く方を放してから、デバイスを放す）
        let gpu = if way == Way::Gpu { Some(Gpu::new()?) } else { None };
        let manager = match &gpu {
            Some(g) => Some(device_manager(g)?),
            None => None,
        };

        // 読む方
        let ra = attributes()?;
        if reencode {
            // メモリーを通すときは、復号もソフトウェアでする。GPU で復号してメモリーに写すと、
            // 色の面の場所が合わない絵になった（高さが 16 の倍数に切り上げられたまま渡る。試作の結果）
            ra.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, manager.is_some() as u32)?;
            ra.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            if let Some(m) = &manager {
                ra.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m)?;
            }
        }
        let p = wide_path(src);
        let reader = MFCreateSourceReaderFromURL(PCWSTR(p.as_ptr()), &ra)?;
        let list = streams(&reader);
        // 絵と音は、最初のトラック 1 つずつだけを残す
        let Some((vs, vnative, _)) = list.iter().find(|s| s.2).cloned() else {
            return Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "絵のトラックが無い").into());
        };
        let audio = if c.keep_audio { list.iter().find(|s| !s.2).cloned() } else { None };
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(vs, true)?;
        if let Some((a, _, _)) = &audio {
            reader.SetStreamSelection(*a, true)?;
        }
        let rate = vnative.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let frame_dur = frame_dur_of(rate);
        let duration = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).map(|v| v.Anonymous.Anonymous.Anonymous.uhVal as i64).unwrap_or(0);

        // 書く方
        let wa = attributes()?;
        wa.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        // 復号した絵の大きさ（圧縮し直すとき）
        let mut size = (0u32, 0u32);
        let (vin, vout_type) = if reencode {
            // メモリーを通すときは、エンコーダーもソフトウェアにする。GPU のエンコーダーにメモリーの NV12 を渡すと、
            // 高さが 16 の倍数でない動画で、色の面の場所を取り違えた（試作の結果）
            wa.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, manager.is_some() as u32)?;
            wa.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if let Some(m) = &manager {
                wa.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m)?;
            }
            // 復号した絵は NV12 で受け取り、そのままエンコーダーへ渡す（RGB に戻さないので、色は変わらない）
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(vs, None, &t)?;
            let ds = reader.GetCurrentMediaType(vs)?.GetUINT64(&MF_MT_FRAME_SIZE)?;
            size = ((ds >> 32) as u32, ds as u32);

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            // ビット レートは、元の動画に合わせる（試作で、これで絵の傷みは見えなかった）
            let native_rate = vnative.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(0);
            out.SetUINT32(&MF_MT_AVG_BITRATE, if native_rate > 0 { native_rate } else { crate::recorder::bitrate_for(size.0, size.1) })?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            // 入力の形は、録画と同じ作り方にする。読む方が返した形をそのまま渡すと、色がずれた（試作の結果）
            let fps = (10_000_000 / frame_dur.max(1)).max(1) as u32;
            let inp = video_input_type(size.0, size.1, fps, Input::Nv12)?;
            let rate = if rate > 0 { rate } else { pack(fps, 1) };
            out.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            // 色の決まり（BT.709 など）は、元の動画に書いてあるものを写す。書いてなければ、書かない
            for key in [&MF_MT_VIDEO_NOMINAL_RANGE, &MF_MT_YUV_MATRIX, &MF_MT_VIDEO_PRIMARIES, &MF_MT_TRANSFER_FUNCTION] {
                copy_u32(&vnative, &out, key);
                copy_u32(&vnative, &inp, key);
            }
            (inp, out)
        } else {
            // 出力と入力を同じ形にすると、圧縮し直さずに通す
            (vnative.clone(), vnative.clone())
        };
        let pd = wide_path(dst);
        let sw = MFCreateSinkWriterFromURL(PCWSTR(pd.as_ptr()), None::<&IMFByteStream>, &wa)?;
        let vout = sw.AddStream(&vout_type)?;
        sw.SetInputMediaType(vout, &vin, None::<&IMFAttributes>)?;
        // 音は、圧縮したまま写す（AAC は、どのかたまりからでも切れる）
        let aout = match &audio {
            Some((_, t, _)) => {
                let i = sw.AddStream(t)?;
                sw.SetInputMediaType(i, t, None::<&IMFAttributes>)?;
                Some(i)
            }
            None => None,
        };
        sw.BeginWriting()?;
        if reencode {
            st.encoder = encoder_name_of(&sw, vout);
        }

        if c.start > 0 {
            // 開始より前のキー フレームへ行く。そこから復号して、開始のコマより前は捨てる
            let mut pv = PROPVARIANT::default();
            (*pv.Anonymous.Anonymous).vt = VT_I8;
            (*pv.Anonymous.Anonymous).Anonymous.hVal = c.start;
            reader.SetCurrentPosition(&GUID::zeroed(), &pv)?;
        }
        let any = MF_SOURCE_READER_ANY_STREAM.0 as u32;
        let astream = audio.as_ref().map(|a| a.0);
        // 時刻から引く分。圧縮し直すときは、残した最初のコマの時刻。そのまま写すときは、引かない（頭は切らない）
        let mut base: Option<i64> = if reencode { None } else { Some(0) };
        let mut first: Option<i64> = None;
        let mut vend: Option<i64> = None;
        let mut last_end = 0i64;
        // 絵: 1 つ先のコマが届くまで待たせる（このコマが出ているのは、次のコマの時刻まで）
        let mut pending: Option<(i64, i64, IMFSample)> = None;
        // 音: 絵の頭と終わりが決まるまで待たせる
        let mut held: Vec<(i64, IMFSample)> = Vec::new();
        let mut audio_past_end = false;
        let mut eof = false;
        loop {
            // 終わりまで読んだら、待たせていた最後のコマを出す
            let got = if eof { None } else { read(&reader, any)? };
            let (time, sample, i) = match got {
                Some(g) => g,
                None if !eof => {
                    eof = true;
                    (i64::MAX, None, vs)
                }
                None => break,
            };
            if i == vs && vend.is_none() && (sample.is_some() || eof) {
                if let Some((pt, pdur, ps)) = pending.take() {
                    if !eof && time < pt && !reencode && !c.is_whole() {
                        return Err(CutFail::OutOfOrder);
                    }
                    // 待たせていたコマは、pt から next まで出ている
                    let next = if eof { pt + pdur } else { time };
                    if c.is_whole() || frame_kept(pt, next, c) {
                        let b = *base.get_or_insert(pt);
                        first.get_or_insert(pt);
                        let ps = if way == Way::Software { repack(&ps, size.0, size.1, pdur)? } else { ps };
                        ps.SetSampleTime(pt - b)?;
                        sw.WriteSample(vout, &ps)?;
                        last_end = next;
                        st.frames += 1;
                    }
                    if !progress(cut_progress(pt, c, duration)) {
                        return Ok(None);
                    }
                }
                if eof || (time > c.end && st.frames > 0) {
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
            // 音は、残した絵の頭から終わりまでに始まるかたまりだけを書く
            if let (Some(b), Some(ao)) = (base, aout) {
                let known_end = vend.unwrap_or(last_end);
                let mut rest = Vec::new();
                for (t, s) in held.drain(..) {
                    if t < b {
                        continue;
                    }
                    if t < known_end {
                        s.SetSampleTime(t - b)?;
                        sw.WriteSample(ao, &s)?;
                        st.audio_samples += 1;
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
        if st.frames == 0 {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "残るコマが無い").into());
        }
        sw.Finalize()?;
        st.first = first.unwrap_or(0);
        st.end = vend.unwrap_or(last_end);
    }
    Ok(Some(st))
}

/// メモリーの上の NV12 を、すき間の無い並び（幅 w、明るさ h 行、色 h/2 行）に詰め直す。
/// 復号した絵は、高さが 16 の倍数に切り上げられた並びで届く（242 行の絵が 256 行）。そのまま渡すと、色の面の場所がずれる
fn repack(sample: &IMFSample, w: u32, h: u32, duration: i64) -> Result<IMFSample> {
    unsafe {
        let buf = sample.GetBufferByIndex(0)?;
        let b2: IMF2DBuffer2 = buf.cast()?;
        let (mut line0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
        b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut line0, &mut pitch, &mut start, &mut len)?;
        let r = (|| -> Result<IMFSample> {
            let (w, h) = (w as usize, h as usize);
            let rows = if pitch > 0 { nv12_rows(len as usize, pitch as usize) } else { 0 };
            if pitch <= 0 || rows < h || (pitch as usize) < w {
                return Err(windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "復号した絵の並びが読めない"));
            }
            let pitch = pitch as usize;
            let mut out = vec![0u8; w * h * 3 / 2];
            for y in 0..h {
                out[y * w..(y + 1) * w].copy_from_slice(std::slice::from_raw_parts(line0.add(y * pitch), w));
            }
            let uv = line0.add(rows * pitch);
            for y in 0..h / 2 {
                out[(h + y) * w..(h + y + 1) * w].copy_from_slice(std::slice::from_raw_parts(uv.add(y * pitch), w));
            }
            let s = memory_sample(&out)?;
            s.SetSampleDuration(duration)?;
            Ok(s)
        })();
        b2.Unlock2D()?;
        r
    }
}

/// NV12 のバッファー（長さ len、行の幅 pitch）の、明るさの面の行の数。色の面は、その半分の行が続く
fn nv12_rows(len: usize, pitch: usize) -> usize {
    (len / pitch) * 2 / 3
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
    fn cut_reencodes_only_when_the_start_moves() {
        assert!(!Cut::whole(true).reencodes());
        assert!(!Cut::whole(false).reencodes());
        // 終わりだけを切るときは、そのまま写す
        assert!(!Cut { start: 0, end: 50_000_000, keep_audio: true }.reencodes());
        assert!(Cut { start: 1, end: i64::MAX, keep_audio: true }.reencodes());
        assert!(Cut { start: 20_000_000, end: 50_000_000, keep_audio: false }.reencodes());
        assert!(Cut::whole(false).is_whole());
        assert!(!Cut { start: 0, end: 50_000_000, keep_audio: true }.is_whole());
    }

    #[test]
    fn frames_are_kept_from_the_one_holding_start_to_the_one_holding_end() {
        // 30 コマ毎秒。n 番のコマは n/30 秒から (n+1)/30 秒まで出ている
        let t = |n: i64| n * 10_000_000 / 30;
        let kept = |c: &Cut| (0..300).filter(|n| frame_kept(t(*n), t(*n + 1), c)).collect::<Vec<_>>();
        let range = |c: &Cut| {
            let k = kept(c);
            (k[0], *k.last().unwrap(), k.len())
        };
        // 2.35 秒は 70 番のコマ（2.333〜2.367）、7.52 秒は 225 番のコマ（7.5〜7.533）の中
        assert_eq!(range(&Cut { start: 23_500_000, end: 75_200_000, keep_audio: true }), (70, 225, 156));
        // 境目ちょうど（4.7 秒 = 141 番の頭）は、141 番から。1 目盛り手前は、140 番から
        assert_eq!(range(&Cut { start: 47_000_000, end: i64::MAX, keep_audio: true }).0, 141);
        assert_eq!(range(&Cut { start: 46_999_999, end: i64::MAX, keep_audio: true }).0, 140);
        // 終了も同じ: 境目ちょうどは 141 番まで、1 目盛り手前は 140 番まで
        assert_eq!(range(&Cut { start: 0, end: 47_000_000, keep_audio: true }).1, 141);
        assert_eq!(range(&Cut { start: 0, end: 46_999_999, keep_audio: true }).1, 140);
        // 開始と終了が同じコマの中なら、1 コマ
        assert_eq!(range(&Cut { start: 23_400_000, end: 23_500_000, keep_audio: true }), (70, 70, 1));
        // 切らなければ、全部
        assert_eq!(range(&Cut::whole(true)), (0, 299, 300));
        // 終了が動画より後ろでも、最後のコマまで
        assert_eq!(range(&Cut { start: 0, end: 999_000_000, keep_audio: true }), (0, 299, 300));
    }

    #[test]
    fn cut_progress_runs_from_start_to_end() {
        let c = Cut { start: 20_000_000, end: 60_000_000, keep_audio: true };
        assert_eq!(cut_progress(20_000_000, &c, 100_000_000), 0.0);
        assert_eq!(cut_progress(40_000_000, &c, 100_000_000), 0.5);
        assert_eq!(cut_progress(60_000_000, &c, 100_000_000), 1.0);
        // 開始より前のコマ（キー フレームから復号している間）は 0、終了を過ぎても 1
        assert_eq!(cut_progress(10_000_000, &c, 100_000_000), 0.0);
        assert_eq!(cut_progress(70_000_000, &c, 100_000_000), 1.0);
        // 終了を切らないときは、動画の長さまで
        assert_eq!(cut_progress(50_000_000, &Cut::whole(false), 100_000_000), 0.5);
        assert_eq!(cut_progress(60_000_000, &Cut { start: 20_000_000, end: i64::MAX, keep_audio: true }, 100_000_000), 0.5);
        // 終了が動画より後ろなら、動画の長さまで
        assert_eq!(cut_progress(50_000_000, &Cut { start: 0, end: 999_000_000, keep_audio: true }, 100_000_000), 0.5);
        // 長さがわからなければ、0 のまま
        assert_eq!(cut_progress(50_000_000, &Cut::whole(false), 0), 0.0);
    }

    #[test]
    fn frame_duration_from_rate() {
        assert_eq!(frame_dur_of(pack(30, 1)), 333_333);
        assert_eq!(frame_dur_of(pack(60, 1)), 166_666);
        assert_eq!(frame_dur_of(pack(30000, 1001)), 333_666);
        // 書いてなければ、1/30 秒
        assert_eq!(frame_dur_of(0), 333_333);
        assert_eq!(frame_dur_of(pack(30, 0)), 333_333);
    }

    #[test]
    fn nv12_rows_of_a_padded_buffer() {
        // 322x242 の絵が、行の幅 384、256 行で届く（明るさ 256 行 + 色 128 行）
        assert_eq!(nv12_rows(384 * 384, 384), 256);
        // すき間が無ければ、絵の高さ
        assert_eq!(nv12_rows(320 * 360, 320), 240);
    }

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
