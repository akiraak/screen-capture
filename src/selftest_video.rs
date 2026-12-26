//! 自動の試験のうち、動画の分（`screen-capture.exe --selftest` から呼ばれる）。
//! 試験用の画面だけを録る。動画は一時フォルダーに作り、終わったら消す。
//!
//! - 取り込みのずれ: 動画にする前の 1 コマが、試験用の画面と 1 ピクセルずつ一致するか
//! - 範囲選択: ドラッグ、ウィンドウの縁、モニターの端で、録る四角が合うか。小さすぎる範囲を選べないか
//! - 録画: MP4 の大きさ・長さ・コマの数、絵の位置がずれていないか、赤い枠が写っていないか。いちばん小さい範囲を録れるか
//! - 音: 試験の音が入っているか、絵と合っているか（音と同時に、試験用の画面を白くする）
//! - 動画の編集画面: 再生、位置のバー、音を消して別のファイルに保存、ドラッグで渡す
//! - 切り抜き: `selftest_cut.rs`（作った動画を切り抜いて確かめる。画面も PC の音も使わない）
//! - 切り抜きの画面: 作った動画を編集画面で開いて、つまみ、キー、範囲の中の再生、保存、やめる、ドラッグの写しを見る
//!   （マウスとキーを動かす。再生の音は出さない）
//!
//! 試験の音は、既定の再生デバイスから鳴る。`--audio-device <番号>` を付けると、その再生デバイスを消音にして鳴らす
//! （使っていないデバイスを選べば、聞いている音をじゃましない）。
//! `--no-input` を付けると、マウスとキーを動かす試験（範囲選択、編集画面）を飛ばす。
//! `--no-record` を付けると、録画の試験を飛ばす（試験の音が鳴らない。切り抜きだけを見る）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::audio::{self, Tone};
use crate::mp4::{self, AUDIO_RATE};
use crate::recorder::{self, Outcome, Recording, Request};
use crate::selftest::{dpi_at, frame_thickness, key, monitors, mouse, pattern_px, pump, run_steps, set_flash, show_pattern, Step, PAT_H, PAT_W, VIDEO_FRAME_BGR};
use crate::{capture, overlay, rec_ui, selftest_cut, video_editor, win};

pub struct Options {
    /// 動画の試験をするか
    pub video: bool,
    /// 試験の音を鳴らす再生デバイスの番号（消音にして鳴らす）。None なら、既定のデバイスで、消音にしない
    pub audio_device: Option<usize>,
    /// マウスとキーを動かす試験もするか。false なら、取り込みと録画と音だけを見る（PC を使っている最中でも流せる）
    pub input: bool,
    /// 録画の試験（試験用の画面を録る。試験の音が鳴る）もするか。false なら、動画は、切り抜きだけを見る
    pub record: bool,
}

/// 試験の音の高さ
const TONE_HZ: f32 = 3000.0;

fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT { left: l, top: t, right: r, bottom: b }
}

fn size(r: &RECT) -> (i32, i32) {
    (r.right - r.left, r.bottom - r.top)
}

fn ms(hns: i64) -> f64 {
    hns as f64 / 10_000.0
}

/// cond が成り立つまで、メッセージを流しながら待つ。成り立たなければ false
fn wait(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let from = Instant::now();
    while from.elapsed() < limit {
        if cond() {
            return true;
        }
        pump(Duration::from_millis(30));
    }
    cond()
}

fn click(p: (i32, i32)) {
    unsafe {
        let _ = SetCursorPos(p.0, p.1);
    }
    pump(Duration::from_millis(80));
    mouse(MOUSEEVENTF_LEFTDOWN);
    pump(Duration::from_millis(40));
    mouse(MOUSEEVENTF_LEFTUP);
    pump(Duration::from_millis(250));
}

/// 絵（BGRX、fw x fh）の (ox, oy) に試験用の画面があるとして、(dx, dy) だけずらしたときの色の差の平均。
/// 左上の市松（圧縮でつぶれる）は見ない
fn pattern_diff(px: &[u8], fw: i32, fh: i32, ox: i32, oy: i32, dx: i32, dy: i32) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for y in 3..PAT_H - 4 {
        for x in 3..PAT_W - 4 {
            if x < 24 && y < 24 {
                continue;
            }
            let (fx, fy) = (ox + x + dx, oy + y + dy);
            if fx < 0 || fy < 0 || fx >= fw || fy >= fh {
                continue;
            }
            let i = ((fy * fw + fx) * 4) as usize;
            let want = pattern_px(x, y);
            for c in 0..3 {
                sum += (px[i + c] as i32 - want[c] as i32).unsigned_abs() as u64;
            }
            n += 3;
        }
    }
    sum as f64 / n.max(1) as f64
}

/// 上下左右に 2 ピクセルまでずらして、いちばん合うずれと、ずらさないときの差を返す
fn best_shift(px: &[u8], fw: i32, fh: i32, ox: i32, oy: i32) -> ((i32, i32), f64) {
    let mut best = ((0, 0), f64::MAX);
    for dy in -2..=2 {
        for dx in -2..=2 {
            let d = pattern_diff(px, fw, fh, ox, oy, dx, dy);
            if d < best.1 {
                best = ((dx, dy), d);
            }
        }
    }
    (best.0, pattern_diff(px, fw, fh, ox, oy, 0, 0))
}

/// 試験用の画面と合わなかった絵に、何が写っていたかの手がかり（色の平均と、色の種類の数）。
/// 真っ黒なら取り込みの失敗、ほかの窓の色なら、試験用の画面に何かが重なっていた
fn describe(px: &[u8]) -> String {
    let n = (px.len() / 4).max(1) as u64;
    let mut sum = [0u64; 3];
    let mut colors = std::collections::HashSet::new();
    for p in px.chunks_exact(4) {
        for c in 0..3 {
            sum[c] += p[c] as u64;
        }
        colors.insert((p[0] >> 3, p[1] >> 3, p[2] >> 3));
    }
    format!("色の平均 R{} G{} B{}、色の種類 {}", sum[2] / n, sum[1] / n, sum[0] / n, colors.len())
}

/// 録画して、during の間つづける。during には、動いている録画を渡す
fn record(req: Request, during: impl FnOnce(&Recording)) -> Result<Outcome, String> {
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let rec = recorder::start(req, move || d.store(true, Ordering::SeqCst));
    if !wait(Duration::from_secs(15), || rec.elapsed().is_some() || done.load(Ordering::SeqCst)) || rec.elapsed().is_none() {
        rec.stop();
        return rec.join().and_then(|_| Err("録画が始まらない".into()));
    }
    during(&rec);
    rec.stop();
    rec.join()
}

/// 動画を読み戻したもの
struct Video {
    w: i32,
    h: i32,
    /// コマの時刻と、試験用の画面が白いか
    frames: Vec<(i64, bool)>,
    /// 最初のコマ
    first: Vec<u8>,
    /// いちばん後のコマ
    last: Vec<u8>,
}

/// 動画を絵に戻す。(px, py) は、白くなったかを見る点（試験用の画面の中）
fn decode(path: &Path, px: i32, py: i32) -> Result<Video, String> {
    let mut v = Video { w: 0, h: 0, frames: Vec::new(), first: Vec::new(), last: Vec::new() };
    mp4::decode_video(path, |time, w, h, data| {
        (v.w, v.h) = (w, h);
        let i = ((py.clamp(0, h - 1) * w + px.clamp(0, w - 1)) * 4) as usize;
        v.frames.push((time, data[i] > 200 && data[i + 1] > 200 && data[i + 2] > 200));
        if v.first.is_empty() {
            v.first = data.to_vec();
        }
        v.last.clear();
        v.last.extend_from_slice(data);
        true
    })
    .map_err(|e| format!("動画を絵に戻せない: {}", e.message()))?;
    if v.frames.is_empty() {
        return Err("動画にコマが無い".into());
    }
    Ok(v)
}

/// 動画の範囲選択を出し、steps のとおりに動かして、選ばれた四角を返す
fn select_with(name: &str, what: &str, steps: Vec<Step>, ok: &mut bool) -> Option<RECT> {
    let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let fe = errors.clone();
    let got = overlay::select_video(|_| run_steps(steps, fe, VIDEO_FRAME_BGR));
    let errs = errors.lock().unwrap();
    if !errs.is_empty() {
        println!("[{}] {}: !! 枠: {}", name, what, errs.join("、"));
        *ok = false;
    }
    match got {
        Ok(r) => r,
        Err(e) => {
            println!("[{}] {}: !! 範囲選択を出せない: {}", name, what, e);
            *ok = false;
            None
        }
    }
}

fn expect_rect(name: &str, what: &str, got: Option<RECT>, want: RECT) -> bool {
    match got {
        Some(r) if r == want => {
            println!("[{}] {}: {}x{}（OK）", name, what, r.right - r.left, r.bottom - r.top);
            true
        }
        Some(r) => {
            println!("[{}] {}: !! {:?} になった（{:?} のはず）", name, what, r, want);
            false
        }
        None => {
            println!("[{}] {}: !! 何も選ばれなかった", name, what);
            false
        }
    }
}

struct Ctx {
    dir: PathBuf,
    /// 試験の音を鳴らすデバイス（None なら既定）
    device: Option<String>,
    /// 編集画面の試験に使う動画（音が入っているもの）
    sample: Option<PathBuf>,
}

/// 範囲を録って、絵と音を確かめる。sync なら、音と絵のずれも見る
fn range_test(name: &str, ctx: &mut Ctx, pattern: HWND, req: &Request, sync: bool) -> bool {
    let mut ok = true;
    let (w, h) = size(&req.rect);
    // 音と同時に、試験用の画面を白くする。2 回。
    // 間は、音を鳴らす口を閉じておく（何も鳴っていないと、音は届かない。その間を無音で埋められるかを見る）
    let device = ctx.device.clone();
    let mut tone_error = None;
    let mut beep = |pattern: HWND| {
        match Tone::open(device.as_deref()) {
            Ok(t) => {
                pump(Duration::from_millis(300));
                let _ = t.beep(TONE_HZ, 150, 0.25);
                set_flash(pattern, true);
                pump(Duration::from_millis(200));
                set_flash(pattern, false);
                pump(Duration::from_millis(100));
            }
            Err(e) => tone_error = Some(e.message()),
        }
    };
    let from = Instant::now();
    let result = record(req.clone(), |_| {
        pump(Duration::from_millis(300));
        if sync {
            beep(pattern);
            pump(Duration::from_millis(1200));
            beep(pattern);
        }
        pump(Duration::from_millis(600));
    });
    if let Some(e) = tone_error {
        println!("[{}] 録画: !! 試験の音を鳴らせない: {}", name, e);
        ok = false;
    }
    let o = match result {
        Ok(o) => o,
        Err(e) => {
            println!("[{}] 録画: !! {}", name, e);
            return false;
        }
    };
    let took = from.elapsed().as_secs_f64();
    println!(
        "[{}] 録画: {}x{}、{:.2} 秒、{} コマ（飛ばした {}）、エンコーダー {}、色を変えるのは {}、黄色い枠は {}",
        name,
        w,
        h,
        ms(o.duration) / 1000.0,
        o.frames,
        o.late,
        o.encoder,
        if o.on_gpu { "GPU" } else { "メモリー" },
        if o.borderless { "出ない" } else { "出る" }
    );
    if let Some(s) = &o.stopped {
        println!("[{}] 録画: !! 途中で止まった: {}", name, s);
        ok = false;
    }
    // MP4 の中身
    let info = match mp4::inspect(&req.path) {
        Ok(i) => i,
        Err(e) => {
            println!("[{}] 録画: !! MP4 を読めない: {}", name, e.message());
            return false;
        }
    };
    let expect_frames = o.duration / (10_000_000 / recorder::FPS as i64);
    let checks = [
        ("大きさ", info.video == Some((w, h))),
        ("長さ", (info.video_end() - o.duration).abs() <= 400_000 && ms(o.duration) / 1000.0 > took - 3.0),
        ("コマの数", info.video_samples.len() as i64 >= expect_frames * 9 / 10 && info.video_samples.len() as i64 <= expect_frames),
        ("黄色い枠", o.borderless),
    ];
    for (what, good) in checks {
        if !good {
            println!("[{}] 録画: !! {}が合わない（動画 {:?}、{:.1} ms、{} コマ）", name, what, info.video, ms(info.video_end()), info.video_samples.len());
            ok = false;
        }
    }
    // 絵の位置
    let (mark_x, mark_y) = (PAT_W / 4, PAT_H / 4);
    match decode(&req.path, mark_x, mark_y) {
        Ok(v) => {
            let (shift, diff) = best_shift(&v.first, v.w, v.h, 0, 0);
            let good = shift == (0, 0) && diff < 10.0 && (v.w, v.h) == (w, h);
            println!("[{}] 録画: 最初のコマのずれ {:?}、色の差の平均 {:.2}{}", name, shift, diff, if good { "" } else { " !!" });
            if !good {
                let (_, last) = best_shift(&v.last, v.w, v.h, 0, 0);
                println!("[{}] !! 最初のコマに写っていたもの: {}。最後のコマの色の差は {:.2}", name, describe(&v.first), last);
            }
            ok &= good;
            if sync {
                ok &= sync_test(name, &req.path, &o, &info, &v);
            }
        }
        Err(e) => {
            println!("[{}] 録画: !! {}", name, e);
            ok = false;
        }
    }
    if sync && ok && o.has_audio {
        ctx.sample = Some(req.path.clone());
    }
    ok
}

/// 音が入っているか、長さが絵と合うか、音の始まりと、試験用の画面が白くなった時が合うか
fn sync_test(name: &str, path: &Path, o: &Outcome, info: &mp4::Info, v: &Video) -> bool {
    if let Some(e) = &o.audio_error {
        println!("[{}] 音: !! 取り込めない: {}", name, e);
        return false;
    }
    if !info.has_audio {
        println!("[{}] 音: !! 音のトラックが無い", name);
        return false;
    }
    let mut ok = true;
    let gap = ms(info.audio_end() - info.video_end());
    if gap.abs() > 60.0 {
        println!("[{}] 音: !! 長さが絵と合わない（音のほうが {:.1} ms 長い）", name, gap);
        ok = false;
    }
    let (first, pcm) = match mp4::decode_audio(path) {
        Ok(a) => a,
        Err(e) => {
            println!("[{}] 音: !! 音を戻せない: {}", name, e.message());
            return false;
        }
    };
    let tones: Vec<f64> = audio::find_tones(&pcm, TONE_HZ).into_iter().map(|i| ms(first) + i as f64 * 1000.0 / AUDIO_RATE as f64).collect();
    let flashes: Vec<f64> = v.frames.windows(2).filter(|p| !p[0].1 && p[1].1).map(|p| ms(p[1].0)).collect();
    // 音に付いた時刻は、デバイスによって、届いた時刻より先のことがある（スピーカーから出るまでの遅れ）。その分は、ずれではない
    let stats = o.audio.clone().unwrap_or_default();
    let lead = stats.lead as f64 * 1000.0 / AUDIO_RATE as f64;
    if tones.len() != 2 || flashes.len() != 2 {
        println!("[{}] 音: !! 試験の音が {} 回、白い画面が {} 回（どちらも 2 回のはず）", name, tones.len(), flashes.len());
        return false;
    }
    let offsets: Vec<f64> = tones.iter().zip(&flashes).map(|(t, f)| t - f).collect();
    let good = offsets.iter().all(|d| (d - lead).abs() <= 100.0) && (offsets[0] - offsets[1]).abs() <= 60.0;
    println!(
        "[{}] 音: 音と絵のずれ {:+.0} ms、{:+.0} ms（デバイスの遅れ {:+.0} ms）、無音で埋めたのは {} 回{}",
        name,
        offsets[0],
        offsets[1],
        lead,
        stats.gaps,
        if good { "" } else { " !!" }
    );
    ok & good
}

/// 選べるいちばん小さい範囲（MIN_SIZE x MIN_SIZE）を録れるか。エンコーダーによって、受ける大きさの下限が違う。
/// 常駐のときと同じに、先に名前を取っておいた空のファイルへ録る
fn min_size_test(name: &str, ctx: &Ctx, wr: RECT) -> bool {
    let path = match capture::reserve_video(&ctx.dir) {
        Ok(p) => p,
        Err(e) => {
            println!("[{}] いちばん小さい範囲: !! ファイルの名前を取れない: {}", name, e);
            return false;
        }
    };
    let n = recorder::MIN_SIZE;
    let Some(req) = Request::new(rc(wr.left + 30, wr.top + 30, wr.left + 30 + n, wr.top + 30 + n), &path) else {
        println!("[{}] いちばん小さい範囲: !! 録る範囲を決められない", name);
        return false;
    };
    let result = record(req, |_| pump(Duration::from_millis(500)));
    let info = mp4::inspect(&path);
    let _ = std::fs::remove_file(&path);
    match (result, info) {
        (Ok(o), Ok(i)) if i.video == Some((n, n)) && !i.video_samples.is_empty() => {
            println!("[{}] いちばん小さい範囲: {}x{}、{} コマ、エンコーダー {}", name, n, n, o.frames, o.encoder);
            true
        }
        (Ok(_), Ok(i)) => {
            println!("[{}] いちばん小さい範囲: !! 動画が合わない（{:?}、{} コマ）", name, i.video, i.video_samples.len());
            false
        }
        (Err(e), _) => {
            println!("[{}] いちばん小さい範囲: !! {}", name, e);
            false
        }
        (_, Err(e)) => {
            println!("[{}] いちばん小さい範囲: !! MP4 を読めない: {}", name, e.message());
            false
        }
    }
}

/// モニター全体を、赤い枠を出して録る。試験用の画面の位置が合うか、赤い枠が写っていないか
fn monitor_test(name: &str, ctx: &Ctx, mr: RECT, wr: RECT) -> bool {
    let path = ctx.dir.join(format!("monitor-{}.mp4", name.replace(' ', "-")));
    let Some(req) = Request::new(mr, &path) else {
        println!("[{}] モニター全体: !! 録る範囲を決められない", name);
        return false;
    };
    let frame = rec_ui::show_frame(req.rect, req.mon_rect);
    pump(Duration::from_millis(200));
    // 枠の窓は、画面を撮っても写らない。見えているはずの場所と大きさだけ確かめる
    let mut fr = RECT::default();
    if let Some(f) = frame {
        unsafe {
            let _ = GetWindowRect(f, &mut fr);
        }
    }
    let result = record(req.clone(), |_| pump(Duration::from_millis(1000)));
    // 録り終わる前に、同じ画面を GDI でも撮っておく（枠の窓は、こちらにも写らない）
    let shot = capture::capture(req.rect);
    rec_ui::close_frame(frame);
    let mut ok = true;
    if frame.is_none() || fr != req.rect {
        println!("[{}] モニター全体: !! 赤い枠の窓が合わない（{:?}）", name, fr);
        ok = false;
    }
    let o = match result {
        Ok(o) => o,
        Err(e) => {
            println!("[{}] モニター全体: !! {}", name, e);
            return false;
        }
    };
    let (w, h) = size(&req.rect);
    let v = match decode(&path, 0, 0) {
        Ok(v) => v,
        Err(e) => {
            println!("[{}] モニター全体: !! {}", name, e);
            return false;
        }
    };
    let (shift, diff) = best_shift(&v.last, v.w, v.h, wr.left - mr.left, wr.top - mr.top);
    // 赤い枠は、モニターの端の内側に出る。そこが、動画でも GDI で撮った絵と同じ色か
    let t = frame_thickness(dpi_at((mr.left + mr.right) / 2, (mr.top + mr.bottom) / 2));
    let mut red = 0;
    let mut differs = 0;
    if let Ok(s) = &shot {
        let points = [(w / 2, 0), (w / 2, t - 1), (0, h / 2), (t - 1, h / 3), (w - 1, h / 2), (w / 3, h - 1), (w - t, h * 2 / 3)];
        for (x, y) in points {
            let i = ((y * v.w + x) * 4) as usize;
            let j = ((y * s.w + x) * 4) as usize;
            let d = (0..3).map(|c| (v.last[i + c] as i32 - s.px[j + c] as i32).abs()).max().unwrap_or(0);
            let is_red = (0..3).all(|c| (v.last[i + c] as i32 - VIDEO_FRAME_BGR[c] as i32).abs() < 48);
            red += is_red as i32;
            differs += (d > 48) as i32;
        }
    }
    let good = (v.w, v.h) == (w, h) && shift == (0, 0) && diff < 10.0 && (red == 0 || differs == 0) && o.frames > 0;
    println!(
        "[{}] モニター全体: {}x{}、{} コマ、試験用の画面のずれ {:?}（色の差 {:.2}）、赤い枠は{}{}",
        name,
        v.w,
        v.h,
        o.frames,
        shift,
        diff,
        if red == 0 || differs == 0 { "写っていない" } else { "写っている" },
        if good { "" } else { " !!" }
    );
    let _ = std::fs::remove_file(&path);
    ok & good
}

/// 動画の編集画面: 最初のコマが出る、再生、位置のバー、音を消す、ドラッグで渡す、保存
fn editor_test(ctx: &Ctx, sample: &Path, near: POINT) -> Result<String, String> {
    let path = ctx.dir.join("editor.mp4");
    std::fs::copy(sample, &path).map_err(|e| format!("試験用の動画を写せない: {}", e))?;
    let before = mp4::inspect(&path).map_err(|e| e.message())?;
    let before_bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    if !before.has_audio {
        return Err("試験用の動画に音が無い".into());
    }
    let hwnd = video_editor::open(&path, Some(near))?;
    let status = || video_editor::status(hwnd).ok_or("編集画面の様子がわからない".to_string());
    let result = (|| -> Result<String, String> {
        if !wait(Duration::from_secs(10), || status().is_ok_and(|s| s.duration > 0.0 || s.error.is_some())) {
            return Err("動画が読み込まれない".into());
        }
        let s = status()?;
        if let Some(e) = s.error {
            return Err(e);
        }
        if (s.duration - ms(before.video_end()) / 1000.0).abs() > 0.2 || !s.has_audio || s.dirty {
            return Err(format!("開いたときの様子が合わない: {:?}", s));
        }
        // 再生しなくても、最初のコマが出ている（等倍で、ずれていない）
        let (vr, vw, vh) = video_editor::view_on_screen(hwnd).ok_or("表示の位置がわからない")?;
        if size(&vr) != (vw, vh) {
            return Err(format!("等倍で表示されていない（{}x{} を {:?} に表示）", vw, vh, size(&vr)));
        }
        let mut shown = ((9, 9), f64::MAX);
        wait(Duration::from_secs(5), || {
            if let Ok(shot) = capture::capture(vr) {
                shown = best_shift(&shot.px, shot.w, shot.h, 0, 0);
            }
            shown.0 == (0, 0) && shown.1 < 14.0
        });
        if shown.0 != (0, 0) || shown.1 >= 14.0 {
            return Err(format!("最初のコマが出ていない（ずれ {:?}、色の差 {:.1}）", shown.0, shown.1));
        }
        // ウィンドウを広げても、等倍のまま、まん中に出る
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut wr);
            let _ = SetWindowPos(hwnd, None, 0, 0, wr.right - wr.left + 160, wr.bottom - wr.top + 120, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        pump(Duration::from_millis(300));
        let (vr2, _, _) = video_editor::view_on_screen(hwnd).ok_or("表示の位置がわからない")?;
        if size(&vr2) != (vw, vh) || (vr2.left, vr2.top) == (vr.left, vr.top) {
            return Err(format!("ウィンドウを広げたあとの表示がおかしい（{:?} → {:?}）", vr, vr2));
        }
        let mut resized = ((9, 9), f64::MAX);
        wait(Duration::from_secs(3), || {
            if let Ok(shot) = capture::capture(vr2) {
                resized = best_shift(&shot.px, shot.w, shot.h, 0, 0);
            }
            resized.0 == (0, 0) && resized.1 < 14.0
        });
        if resized.0 != (0, 0) || resized.1 >= 14.0 {
            return Err(format!("ウィンドウを広げると、絵がずれる（ずれ {:?}、色の差 {:.1}）", resized.0, resized.1));
        }
        // 音を消す（このあとの再生で、試験の音が鳴らないように、先に入れる）
        click(video_editor::button_on_screen(hwnd, "mute").ok_or("「音を消す」の位置がわからない")?);
        let s = status()?;
        if !s.mute || !s.dirty {
            return Err(format!("「音を消す」が入らない: {:?}", s));
        }
        // 再生と一時停止
        click(video_editor::button_on_screen(hwnd, "play").ok_or("再生のボタンの位置がわからない")?);
        if !wait(Duration::from_secs(5), || status().is_ok_and(|s| s.playing && s.position > 0.3)) {
            return Err(format!("再生が進まない: {:?}", status()?));
        }
        win::bring_to_front(hwnd);
        key(VK_SPACE, false);
        key(VK_SPACE, true);
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| !s.playing)) {
            return Err("Space で一時停止しない".into());
        }
        // 位置のバー: 真ん中を押すと、動画の真ん中へ行く
        click(video_editor::seek_on_screen(hwnd, 0.5).ok_or("位置のバーの位置がわからない")?);
        let half = s.duration / 2.0;
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| (s.position - half).abs() < 0.25 && !s.playing)) {
            return Err(format!("位置のバーで、真ん中（{:.2} 秒）へ行かない: {:?}", half, status()?));
        }
        // 保存する前に「ドラッグ」で渡す: 音の無い写しが渡り、元のファイルは変わらない
        let from = video_editor::button_on_screen(hwnd, "drag").ok_or("「ドラッグ」の位置がわからない")?;
        let sent = crate::selftest::drag_to_pattern(hwnd, from, 2000)?;
        let sent_info = mp4::inspect(&sent).map_err(|e| format!("渡ったファイルを読めない: {}", e.message()));
        crate::selftest::remove_copy(&sent);
        let sent_info = sent_info?;
        if sent_info.has_audio || sent_info.video_samples != before.video_samples {
            return Err("「ドラッグ」で渡した動画が、音を消したものでない（音がある、または絵が変わった）".into());
        }
        if std::fs::read(&path).map_err(|e| e.to_string())? != before_bytes {
            return Err("「ドラッグ」で渡したら、元のファイルが変わった".into());
        }
        // Ctrl+S で保存: 別のファイル（名前に edit が付く）ができて、編集画面はそれに切り替わる。
        // できたファイルは、音のトラックが無く、絵はそのまま。元のファイルは変わらない
        let saved = ctx.dir.join("editor edit.mp4");
        win::bring_to_front(hwnd);
        pump(Duration::from_millis(100));
        key(VK_CONTROL, false);
        key(VIRTUAL_KEY(b'S' as u16), false);
        key(VIRTUAL_KEY(b'S' as u16), true);
        key(VK_CONTROL, true);
        if !wait(Duration::from_secs(15), || status().is_ok_and(|s| s.path == saved && !s.busy && !s.has_audio && !s.dirty && s.duration > 0.0)) {
            return Err(format!("保存しても、別のファイル（{}）に切り替わらない: {:?}", saved.display(), status()?));
        }
        let after = mp4::inspect(&saved).map_err(|e| format!("保存した動画を読めない: {}", e.message()))?;
        if after.has_audio {
            return Err("保存しても、音のトラックが残っている".into());
        }
        if after.video_samples != before.video_samples {
            return Err("保存したら、絵が変わった（圧縮し直している）".into());
        }
        if std::fs::read(&path).map_err(|e| e.to_string())? != before_bytes {
            return Err("保存したら、元のファイルが変わった".into());
        }
        // 音の無い動画では、「音を消す」は押せない
        click(video_editor::button_on_screen(hwnd, "mute").ok_or("「音を消す」の位置がわからない")?);
        if status()?.mute {
            return Err("音の無い動画で、「音を消す」が入った".into());
        }
        let leftovers: Vec<String> = std::fs::read_dir(&ctx.dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect()).unwrap_or_default();
        if !leftovers.is_empty() {
            return Err(format!("書きかけのファイルが残っている: {:?}", leftovers));
        }
        Ok(format!("最初のコマが出る（色の差 {:.1}）、ウィンドウを広げてもずれない、再生、位置のバー、音を消して別のファイルに保存（絵はそのまま、元は変わらない）、ドラッグで渡すのも OK", shown.1))
    })();
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    pump(Duration::from_millis(400));
    if unsafe { IsWindow(Some(hwnd)).as_bool() } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return result.and(Err("編集画面が閉じない（保存していない変更が残っている）".into()));
    }
    result
}

/// 矢印のキーを送る（テンキーの矢印と取り違えられて、Shift が外れないように、拡張キーの印を付ける）
fn arrow(vk: VIRTUAL_KEY, up: bool) {
    let flags = KEYEVENTF_EXTENDEDKEY | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    let inp = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, ..Default::default() } } };
    unsafe {
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

/// マウスで、from から to へドラッグする
fn drag(from: (i32, i32), to: (i32, i32)) {
    unsafe {
        let _ = SetCursorPos(from.0, from.1);
    }
    pump(Duration::from_millis(120));
    mouse(MOUSEEVENTF_LEFTDOWN);
    pump(Duration::from_millis(100));
    for k in 1..=12 {
        unsafe {
            let _ = SetCursorPos(from.0 + (to.0 - from.0) * k / 12, from.1 + (to.1 - from.1) * k / 12);
        }
        pump(Duration::from_millis(30));
    }
    pump(Duration::from_millis(150));
    mouse(MOUSEEVENTF_LEFTUP);
    pump(Duration::from_millis(250));
}

/// 見た目を確かめるための絵: 環境変数 SCREEN_CAPTURE_SELFTEST_SHOTS にフォルダーがあれば、編集画面のウィンドウだけを撮って、そこに置く。
/// 写るのは、試験用の動画を開いた編集画面だけ。ふだんは何も保存しない
fn snap(hwnd: HWND, name: &str) {
    let Some(dir) = std::env::var_os("SCREEN_CAPTURE_SELFTEST_SHOTS") else { return };
    pump(Duration::from_millis(250));
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
        let mut p = POINT::default();
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
        r = rc(p.x, p.y, p.x + r.right, p.y + r.bottom);
    }
    if let Ok(shot) = capture::capture(r) {
        if let Ok(f) = std::fs::File::create(Path::new(&dir).join(format!("{}.png", name))) {
            let _ = capture::write_png(&shot, f);
        }
    }
}

/// 編集画面に出ている、試験用の動画のコマの番号
fn shown_frame(hwnd: HWND) -> Option<i64> {
    let (vr, _, _) = video_editor::view_on_screen(hwnd)?;
    let shot = capture::capture(vr).ok()?;
    selftest_cut::frame_number(&shot.px, shot.w)
}

/// 動画の編集画面の切り抜き: つまみ、キー、範囲の中の再生、ドラッグで渡す写し、別のファイルへの保存、やめる。
/// コマごとに番号の入った試験用の動画を使う。PC の音は出さない
fn trim_test(dir: &Path, near: POINT) -> Result<String, String> {
    use video_editor::Trim;
    let path = dir.join("trim.mp4");
    let count = selftest_cut::SECS * selftest_cut::FPS;
    selftest_cut::make(&path, selftest_cut::W, selftest_cut::H, count).map_err(|e| format!("試験用の動画を作れない: {}", e))?;
    let before = std::fs::read(&path).map_err(|e| e.to_string())?;
    video_editor::set_silent(true);
    let hwnd = video_editor::open(&path, Some(near))?;
    let status = || video_editor::status(hwnd).ok_or("編集画面の様子がわからない".to_string());
    // n 番のコマが出るまで待つ
    let shown = |want: i64, what: &str| -> Result<(), String> {
        let mut got = None;
        if wait(Duration::from_secs(4), || {
            got = shown_frame(hwnd);
            got == Some(want)
        }) {
            Ok(())
        } else {
            Err(format!("{}: {} 番のコマが出ていない（出ているのは {:?}）", what, want, got))
        }
    };
    // 出ているコマが、変わらなくなるまで待って、その番号を返す
    let settled = |what: &str| -> Result<i64, String> {
        let (mut last, mut since) = (None, Instant::now());
        let from = Instant::now();
        while from.elapsed() < Duration::from_secs(4) {
            let now = shown_frame(hwnd);
            if now != last {
                (last, since) = (now, Instant::now());
            } else if now.is_some() && since.elapsed() > Duration::from_millis(350) {
                break;
            }
            pump(Duration::from_millis(20));
        }
        last.ok_or(format!("{}: コマの番号を読めない", what))
    };
    let front = || {
        win::bring_to_front(hwnd);
        pump(Duration::from_millis(120));
    };
    let press = |vk: VIRTUAL_KEY| {
        key(vk, false);
        key(vk, true);
        pump(Duration::from_millis(200));
    };
    let step = |vk: VIRTUAL_KEY, shift: bool| {
        if shift {
            key(VK_SHIFT, false);
        }
        arrow(vk, false);
        arrow(vk, true);
        if shift {
            key(VK_SHIFT, true);
        }
        pump(Duration::from_millis(200));
    };
    let ctrl_s = || {
        key(VK_CONTROL, false);
        key(VIRTUAL_KEY(b'S' as u16), false);
        key(VIRTUAL_KEY(b'S' as u16), true);
        key(VK_CONTROL, true);
        pump(Duration::from_millis(50));
    };
    let handle = |name: &str| video_editor::handle_on_screen(hwnd, name).ok_or(format!("つまみ（{}）の位置がわからない", name));
    let at = |f: f64| video_editor::seek_on_screen(hwnd, f).ok_or("位置のバーの位置がわからない".to_string());
    let button = |name: &str| video_editor::button_on_screen(hwnd, name).ok_or(format!("ボタン（{}）の位置がわからない", name));
    let unchanged = |what: &str| -> Result<(), String> {
        if std::fs::read(&path).map_err(|e| e.to_string())? != before {
            return Err(format!("{}、元のファイルが変わった", what));
        }
        Ok(())
    };
    let tmp_files = || -> Vec<String> { std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect()).unwrap_or_default() };

    let mut notes: Vec<String> = Vec::new();
    let result = (|| -> Result<(), String> {
        if !wait(Duration::from_secs(10), || status().is_ok_and(|s| s.duration > 0.0 || s.error.is_some())) {
            return Err("動画が読み込まれない".into());
        }
        let s = status()?;
        if let Some(e) = s.error {
            return Err(e);
        }
        if s.trim != Trim::whole(count) || (s.frame * selftest_cut::FPS as f64 - 1.0).abs() > 1e-3 || s.dirty {
            return Err(format!("開いたときの範囲が「切らない」でない: {:?}", s));
        }
        let (vr, vw, vh) = video_editor::view_on_screen(hwnd).ok_or("表示の位置がわからない")?;
        if size(&vr) != (vw, vh) {
            return Err(format!("等倍で表示されていない（{}x{} を {:?} に表示）", vw, vh, size(&vr)));
        }
        shown(0, "開いたとき")?;
        // 位置のバーの 1 ピクセルが、何コマか。マウスで指した所との差は、つまみの幅の分まで許す
        let px = (at(1.0)?.0 - at(0.0)?.0).max(1) as f64;
        let tol = (count as f64 / px * 5.0).ceil() as i64 + 2;

        // 変更が無いときは、Ctrl+S を押しても、何も作らない
        front();
        ctrl_s();
        pump(Duration::from_millis(600));
        let s = status()?;
        if s.busy || s.path != path || dir.join("trim edit.mp4").exists() {
            return Err(format!("変更が無いのに、保存でファイルができた: {:?}", s));
        }

        // 1. 開始のつまみを 25% へ: 動画は、開始のコマを出す
        drag(handle("start")?, at(0.25)?);
        let s = status()?;
        if (s.trim.first - count / 4).abs() > tol || s.trim.last != count - 1 || !s.dirty || s.playing {
            return Err(format!("開始のつまみが、指した所（{} 番のあたり）に動かない: {:?}", count / 4, s));
        }
        shown(s.trim.first, "開始のつまみを動かしたとき")?;
        // 2. 終了のつまみを 75% へ: 動画は、終了のコマを出す
        drag(handle("end")?, at(0.75)?);
        let s = status()?;
        if (s.trim.last - (count * 3 / 4 - 1)).abs() > tol {
            return Err(format!("終了のつまみが、指した所（{} 番のあたり）に動かない: {:?}", count * 3 / 4 - 1, s));
        }
        shown(s.trim.last, "終了のつまみを動かしたとき")?;
        snap(hwnd, "trim-1-handles");
        // 3. 終了を、開始より左へ: いちばん短い長さ（0.1 秒 = 3 コマ）で止まる
        let first = s.trim.first;
        drag(handle("end")?, (at(0.0)?.0 - 60, at(0.0)?.1));
        let s = status()?;
        if (s.trim.first, s.trim.last) != (first, first + 2) {
            return Err(format!("終了のつまみが、開始を越えた、または止まる所が違う（{} 番で止まるはず）: {:?}", first + 2, s.trim));
        }
        shown(first + 2, "終了を、開始の所まで動かしたとき")?;
        // つまみが重なっていても、終了をつかめる
        drag(handle("end")?, at(0.75)?);
        let s = status()?;
        if s.trim.first != first || (s.trim.last - (count * 3 / 4 - 1)).abs() > tol {
            return Err(format!("重なったつまみから、終了をつかめない: {:?}", s.trim));
        }

        // 4. キー: ← → で 1 コマ、Shift を押しながらで 1 秒。I で開始、O で終了
        click(at(0.3)?);
        front();
        let n0 = settled("位置のバーを押したとき")?;
        if (n0 - count * 3 / 10).abs() > tol {
            return Err(format!("位置のバーの 30% を押して、{} 番が出た", n0));
        }
        step(VK_RIGHT, false);
        shown(n0 + 1, "→ を押したとき")?;
        step(VK_RIGHT, true);
        shown(n0 + 31, "Shift+→ を押したとき")?;
        step(VK_LEFT, false);
        shown(n0 + 30, "← を押したとき")?;
        step(VK_LEFT, true);
        shown(n0, "Shift+← を押したとき")?;
        press(VIRTUAL_KEY(b'I' as u16));
        if status()?.trim.first != n0 {
            return Err(format!("I で、いまの位置（{} 番）が開始にならない: {:?}", n0, status()?.trim));
        }
        click(at(0.6)?);
        front();
        let n1 = settled("位置のバーを押したとき")?;
        press(VIRTUAL_KEY(b'O' as u16));
        if status()?.trim.last != n1 {
            return Err(format!("O で、いまの位置（{} 番）が終了にならない: {:?}", n1, status()?.trim));
        }
        // 終了の所では、開始にできない（いちばん短い長さより近い）
        press(VIRTUAL_KEY(b'I' as u16));
        let s = status()?;
        if (s.trim.first, s.trim.last) != (n0, n1) {
            return Err(format!("終了の所で I を押したら、範囲が変わった: {:?}", s.trim));
        }
        let cut = s.trim.cut(s.frame, true);

        // 5. 範囲の中の再生: 終了の所にいるので、開始から始まり、終了で止まる。範囲の外のコマは出ない
        press(VK_SPACE);
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| s.playing)) {
            return Err(format!("範囲の中の再生が始まらない: {:?}", status()?));
        }
        let (mut lo, mut hi, mut kinds) = (i64::MAX, i64::MIN, std::collections::BTreeSet::new());
        let mut see = || {
            if let Some(n) = shown_frame(hwnd) {
                (lo, hi) = (lo.min(n), hi.max(n));
                kinds.insert(n);
            }
        };
        let from = Instant::now();
        let limit = Duration::from_secs_f64((n1 - n0) as f64 / selftest_cut::FPS as f64 + 5.0);
        while from.elapsed() < limit && status().is_ok_and(|s| s.playing) {
            see();
            pump(Duration::from_millis(1));
        }
        let took = from.elapsed().as_secs_f64();
        let stopped = Instant::now();
        while stopped.elapsed() < Duration::from_millis(500) {
            see();
            pump(Duration::from_millis(1));
        }
        if status()?.playing {
            return Err(format!("範囲の中の再生が、終了で止まらない: {:?}", status()?));
        }
        if lo < n0 || hi > n1 {
            return Err(format!("範囲の中の再生で、範囲（{}〜{} 番）の外のコマが出た（出たのは {}〜{} 番）", n0, n1, lo, hi));
        }
        if (kinds.len() as i64) < (n1 - n0) / 4 || lo > n0 + 15 {
            return Err(format!("範囲の中の再生が、開始から通して進んでいない（{}〜{} 番の {} 種類）", lo, hi, kinds.len()));
        }
        let want = (n1 - n0) as f64 / selftest_cut::FPS as f64;
        if (took - want).abs() > 1.5 {
            return Err(format!("範囲の中の再生が {:.1} 秒かかった（{:.1} 秒のはず）", took, want));
        }
        shown(n1, "範囲の中の再生が止まったあと")?;
        snap(hwnd, "trim-2-range-played");
        notes.push(format!("範囲の中の再生は {}〜{} 番だけ（{} 種類を見た）", lo, hi, kinds.len()));

        // 6. 位置のバーを押せば、範囲の外も見られる。そこから再生すると、開始から
        click(at(0.05)?);
        front();
        let n2 = settled("範囲の外を押したとき")?;
        if n2 >= n0 || status()?.playing {
            return Err(format!("範囲の外（5%）を押して、{} 番が出た: {:?}", n2, status()?));
        }
        press(VK_SPACE);
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| s.playing) && shown_frame(hwnd).is_some_and(|n| n > n0)) {
            return Err(format!("範囲の外から再生して、開始から始まらない（出ているのは {:?}）: {:?}", shown_frame(hwnd), status()?));
        }
        let seen = shown_frame(hwnd).unwrap_or(-1);
        if seen < n0 || seen > n0 + selftest_cut::FPS * 2 {
            return Err(format!("範囲の外から再生して、{} 番が出た（開始は {} 番）", seen, n0));
        }
        press(VK_SPACE);
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| !s.playing)) {
            return Err("Space で一時停止しない".into());
        }

        // 7. ドラッグで渡す: 開始を切ってあるので、先に写しを作る（別のスレッド）。できたら、ドラッグで渡る
        click(button("drag")?);
        if !wait(Duration::from_secs(40), || status().is_ok_and(|s| !s.busy && s.copy_ready)) {
            return Err(format!("ドラッグで渡す写しができない: {:?}", status()?));
        }
        snap(hwnd, "trim-3-copy-ready");
        let sent = crate::selftest::drag_to_pattern(hwnd, button("drag")?, 300)?;
        let mut info = String::new();
        let bad = selftest_cut::check(&path, &sent, &cut, false, &mut info);
        crate::selftest::remove_copy(&sent);
        if !bad.is_empty() {
            return Err(format!("ドラッグで渡した動画が、範囲のとおりでない: {}", bad.join("、")));
        }
        unchanged("ドラッグで渡したら")?;
        notes.push(format!("ドラッグで渡した写しは {}", info));
        // 音を消すを入れたら、前の写しは使わない
        click(button("mute")?);
        let s = status()?;
        if !s.mute || s.copy_ready {
            return Err(format!("音を消すを入れても、前の写しが残っている: {:?}", s));
        }
        click(button("mute")?);
        if status()?.mute {
            return Err("音を消すが、戻らない".into());
        }

        // 8. 保存を途中でやめる（Esc）: 何も残らず、編集画面はそのまま
        video_editor::set_slow_jobs(30);
        front();
        ctrl_s();
        if !wait(Duration::from_secs(3), || status().is_ok_and(|s| s.busy)) {
            return Err(format!("Ctrl+S で、書き出しが始まらない: {:?}", status()?));
        }
        // 書き出している間は、ボタンを受けない
        click(button("mute")?);
        let s = status()?;
        if s.mute || !s.busy {
            return Err(format!("書き出している間に、ボタンが効いた、または書き出しが終わった: {:?}", s));
        }
        snap(hwnd, "trim-4-saving");
        front();
        press(VK_ESCAPE);
        if !wait(Duration::from_secs(10), || status().is_ok_and(|s| !s.busy)) {
            return Err("Esc で、書き出しが止まらない".into());
        }
        video_editor::set_slow_jobs(0);
        pump(Duration::from_millis(200));
        let s = status()?;
        let saved = dir.join("trim edit.mp4");
        if s.path != path || !s.dirty || (s.trim.first, s.trim.last) != (n0, n1) || saved.exists() || !tmp_files().is_empty() {
            return Err(format!("やめたあとに、ファイルが残った、または様子が変わった（書きかけ {:?}、{} がある: {}）: {:?}", tmp_files(), saved.display(), saved.exists(), s));
        }

        // 9. Ctrl+S で保存: 別のファイルができて、編集画面はそれに切り替わる。元のファイルは変わらない
        front();
        ctrl_s();
        if !wait(Duration::from_secs(40), || status().is_ok_and(|s| s.path == saved && !s.busy && s.duration > 0.0)) {
            return Err(format!("保存しても、別のファイル（{}）に切り替わらない: {:?}", saved.display(), status()?));
        }
        let s = status()?;
        let kept = n1 - n0 + 1;
        // 音が、絵より 1 コマ分まで長いことがある
        if s.dirty || !s.trim.is_whole() || (s.trim.count - kept).abs() > 1 || !s.has_audio {
            return Err(format!("保存のあとの様子が合わない（{} コマのはず）: {:?}", kept, s));
        }
        let mut info = String::new();
        let bad = selftest_cut::check(&path, &saved, &cut, false, &mut info);
        if !bad.is_empty() {
            return Err(format!("保存した動画が、範囲のとおりでない: {}", bad.join("、")));
        }
        unchanged("保存したら")?;
        shown(n0, "保存したファイルに切り替わったとき")?;
        notes.push(format!("保存した動画は {}", info));

        // 10. できたファイルを、もう一度編集する: 終わりだけを切って、音も消す（圧縮し直さない）。名前は edit (2)
        let saved_bytes = std::fs::read(&saved).map_err(|e| e.to_string())?;
        let one = mp4::inspect(&saved).map_err(|e| e.message())?;
        drag(handle("end")?, at(0.5)?);
        click(button("mute")?);
        let s = status()?;
        if s.trim.first != 0 || (s.trim.last - (kept / 2 - 1)).abs() > tol || !s.mute {
            return Err(format!("保存したファイルで、終了のつまみと「音を消す」が効かない: {:?}", s));
        }
        let last2 = s.trim.last;
        let saved2 = dir.join("trim edit (2).mp4");
        front();
        ctrl_s();
        if !wait(Duration::from_secs(20), || status().is_ok_and(|s| s.path == saved2 && !s.busy && s.duration > 0.0)) {
            return Err(format!("2 回目の保存で、別のファイル（{}）に切り替わらない: {:?}", saved2.display(), status()?));
        }
        let two = mp4::inspect(&saved2).map_err(|e| format!("2 回目に保存した動画を読めない: {}", e.message()))?;
        if two.has_audio {
            return Err("音を消して保存したのに、音のトラックが残っている".into());
        }
        if two.video_samples.len() as i64 != last2 + 1 || two.video_samples[..] != one.video_samples[..two.video_samples.len().min(one.video_samples.len())] {
            return Err(format!("終わりだけを切った動画のコマが、元の頭の {} コマと同じでない（{} コマ）", last2 + 1, two.video_samples.len()));
        }
        if std::fs::read(&saved).map_err(|e| e.to_string())? != saved_bytes {
            return Err("2 回目の保存で、1 回目のファイルが変わった".into());
        }
        unchanged("2 回目の保存で")?;

        // 11. つまみを端へ戻すと、変更が無いことになる
        drag(handle("start")?, at(0.4)?);
        if !status()?.dirty {
            return Err("開始のつまみを動かしても、変更があることにならない".into());
        }
        drag(handle("start")?, (at(0.0)?.0 - 60, at(0.0)?.1));
        let s = status()?;
        if s.dirty || !s.trim.is_whole() {
            return Err(format!("開始のつまみを端へ戻しても、変更が残る: {:?}", s));
        }

        // 12. 「保存」のボタン: 保存して、閉じる
        drag(handle("end")?, at(0.5)?);
        click(button("save")?);
        let saved3 = dir.join("trim edit (3).mp4");
        if !wait(Duration::from_secs(20), || !unsafe { IsWindow(Some(hwnd)).as_bool() }) {
            return Err(format!("「保存」のボタンで、保存して閉じない: {:?}", status()));
        }
        let three = mp4::inspect(&saved3).map_err(|e| format!("「保存」のボタンで保存した動画（{}）を読めない: {}", saved3.display(), e.message()))?;
        if three.video_samples.is_empty() || three.video_samples.len() >= two.video_samples.len() {
            return Err(format!("「保存」のボタンで保存した動画が、切れていない（{} コマ）", three.video_samples.len()));
        }
        if !tmp_files().is_empty() {
            return Err(format!("書きかけのファイルが残っている: {:?}", tmp_files()));
        }
        Ok(())
    })();
    video_editor::set_slow_jobs(0);
    video_editor::set_silent(false);
    if unsafe { IsWindow(Some(hwnd)).as_bool() } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        pump(Duration::from_millis(300));
    }
    result.map(|_| format!("変更が無ければ何も作らない、つまみ、キー（← → I O）、範囲の中の再生、やめる、別のファイルへの保存、もう一度の編集、「保存」のボタンは OK。{}", notes.join("、")))
}

pub fn run(o: &Options) -> bool {
    if !mp4::available() {
        println!("[動画] この Windows には Media Foundation が無いので、動画は試さない");
        return true;
    }
    let _mf = match mp4::Session::start() {
        Ok(s) => s,
        Err(e) => {
            println!("[動画] !! Media Foundation を使えない: {}", e.message());
            return false;
        }
    };
    let dir = std::env::temp_dir().join(format!("screen-capture-selftest-video-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let mut ok = true;

    // 切り抜き（画面も PC の音も使わない）
    ok &= selftest_cut::run(&dir);
    // 切り抜きの画面（マウスとキーを動かす。PC の音は出さない）
    if o.input {
        let mut p = POINT::default();
        let near = monitors().first().map(|(_, r)| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }).unwrap_or_default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        match trim_test(&dir, near) {
            Ok(m) => println!("[切り抜きの画面] {}", m),
            Err(m) => {
                println!("[切り抜きの画面] !! {}", m);
                ok = false;
            }
        }
        unsafe {
            let _ = SetCursorPos(p.x, p.y);
        }
    } else {
        println!("[切り抜きの画面] 試していない（--no-input）");
    }
    if !o.record {
        println!("[動画] 録画と、録った動画の編集画面は、試していない（--no-record）");
        let _ = std::fs::remove_dir_all(&dir);
        return ok;
    }

    // 試験の音を鳴らすデバイス
    let devices = audio::devices().unwrap_or_default();
    for (i, (_, name, default)) in devices.iter().enumerate() {
        println!("[動画] 再生デバイス {}: {}{}", i, name, if *default { "（既定）" } else { "" });
    }
    let device = match o.audio_device {
        Some(i) if i < devices.len() => Some(devices[i].0.clone()),
        Some(i) => {
            println!("[動画] !! 再生デバイス {} は無い", i);
            return false;
        }
        None => None,
    };
    // 選んだデバイスは、消音にして鳴らす（録画には、消音でも入る）。終わったら戻す
    let was_muted = device.as_deref().map(|id| audio::mute(Some(id), Some(true)));
    match (&device, o.audio_device) {
        (Some(_), Some(i)) => println!("[動画] 試験の音は、再生デバイス {} を消音にして鳴らす", i),
        _ => println!("[動画] 試験の音は、既定の再生デバイスから鳴る"),
    }
    let mut ctx = Ctx { dir: dir.clone(), device, sample: None };

    let mut orig_cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut orig_cursor);
    }
    let mons = monitors();
    for (i, (_, mr)) in mons.iter().enumerate() {
        let name = format!("動画 モニター {}", i);
        let (x, y) = (mr.left + (mr.right - mr.left) / 3 + 7, mr.top + (mr.bottom - mr.top) / 3 + 5);
        let Ok(pattern) = show_pattern(x, y) else {
            println!("[{}] !! 試験用の画面を出せない", name);
            ok = false;
            continue;
        };
        pump(Duration::from_millis(400));
        let wr = rc(x, y, x + PAT_W, y + PAT_H);
        let path = dir.join(format!("range-{}.mp4", i));
        // 試験用の画面は幅も高さも奇数なので、録る四角は右と下が 1 ピクセル小さい
        let want = recorder::fit(wr, *mr);
        let Some(mut req) = Request::new(wr, &path) else {
            println!("[{}] !! 録る範囲を決められない", name);
            ok = false;
            continue;
        };
        req.audio_device = ctx.device.clone();
        if req.rect != want || req.mon_rect != *mr {
            println!("[{}] !! 録る範囲が合わない: {:?}（モニター {:?}）", name, req.rect, req.mon_rect);
            ok = false;
        }

        // 1. 取り込みのずれ: 動画にする前の 1 コマ
        if o.input {
            unsafe {
                let _ = SetCursorPos(wr.left - 40, wr.top - 40);
            }
        }
        match recorder::grab(&req) {
            Ok(px) => {
                let (w, h) = size(&req.rect);
                let n = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| px[((y * w + x) * 4) as usize..][..3] != pattern_px(x, y)[..3]).count();
                println!("[{}] 取り込んだ 1 コマ: {}x{}、違うピクセル {}", name, w, h, n);
                if n != 0 {
                    println!("[{}] !! 取り込んだ 1 コマに写っていたもの: {}", name, describe(&px));
                }
                ok &= n == 0;
            }
            Err(e) => {
                println!("[{}] 取り込んだ 1 コマ: !! {}", name, e);
                ok = false;
            }
        }

        if o.input {
            ok &= select_tests(&name, wr, *mr, want);
            // 録画に、カーソルが写らないようにする
            unsafe {
                let _ = SetCursorPos(wr.left - 40, wr.top - 40);
            }
            pump(Duration::from_millis(300));
        }
        // 6. 範囲を録る。最初のモニターでは、音と絵のずれも見る
        ok &= range_test(&name, &mut ctx, pattern, &req, i == 0);
        if i == 0 {
            ok &= min_size_test(&name, &ctx, wr);
        }
        // 7. モニター全体を録る
        ok &= monitor_test(&name, &ctx, *mr, wr);
        unsafe {
            let _ = DestroyWindow(pattern);
        }
        pump(Duration::from_millis(100));
    }

    // 動画の編集画面
    let center = mons.first().map(|(_, r)| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }).unwrap_or_default();
    match ctx.sample.clone() {
        _ if !o.input => println!("[動画の編集画面] 試していない（--no-input）"),
        Some(sample) => match editor_test(&ctx, &sample, center) {
            Ok(m) => println!("[動画の編集画面] {}", m),
            Err(m) => {
                println!("[動画の編集画面] !! {}", m);
                ok = false;
            }
        },
        None => {
            println!("[動画の編集画面] !! 音の入った試験用の動画が無いので、試せない");
            ok = false;
        }
    }

    if let (Some(id), Some(Ok(old))) = (ctx.device.as_deref(), was_muted) {
        let _ = audio::mute(Some(id), Some(old));
    }
    if o.input {
        unsafe {
            let _ = SetCursorPos(orig_cursor.x, orig_cursor.y);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    ok
}

/// 範囲選択（マウスを動かす）: ドラッグ、ウィンドウの縁、小さすぎる範囲、モニターの端
fn select_tests(name: &str, wr: RECT, mr: RECT, want: RECT) -> bool {
    let mut ok = true;
    let name = name.to_string();
    let mr = &mr;
    {
        // 2. 範囲選択: ドラッグ（枠は赤く、録る四角の外側に出る）
        let (l, t, r, b) = (wr.left, wr.top, wr.right - 1, wr.bottom - 1);
        let mid_y = (wr.top + wr.bottom) / 2;
        let mut drag = vec![Step::Move(l, t), Step::Down];
        drag.extend((1..=10).map(|k| Step::Move(l + (r - l) * k / 10, t + (b - t) * k / 10)));
        drag.push(Step::Frame(vec![(want.left - 1, mid_y, true), (want.left, mid_y, false), (want.right, mid_y, true), (want.right - 1, mid_y, false)]));
        drag.push(Step::Up);
        let got = select_with(&name, "ドラッグで選ぶ", drag, &mut ok);
        ok &= expect_rect(&name, "ドラッグで選ぶ", got, want);
        // 3. ウィンドウの縁をクリック
        let got = select_with(&name, "ウィンドウの縁をクリック", vec![Step::Move(wr.left + 1, mid_y), Step::Down, Step::Up], &mut ok);
        ok &= expect_rect(&name, "ウィンドウの縁をクリック", got, want);
        // 4. 小さすぎる範囲は選べない（枠は赤くならない）。Esc でやめる
        let small = vec![Step::Move(l + 20, t + 20), Step::Down, Step::Move(l + 35, t + 35), Step::Move(l + 50, t + 50), Step::Frame(vec![(l + 19, t + 35, false), (l + 52, t + 35, false)]), Step::Up, Step::Esc];
        match select_with(&name, "小さすぎる範囲", small, &mut ok) {
            None => println!("[{}] 小さすぎる範囲: 選べない（OK）", name),
            Some(r) => {
                println!("[{}] 小さすぎる範囲: !! {:?} を選べてしまった", name, r);
                ok = false;
            }
        }
        // 5. モニターの端をクリック（枠は内側に出る）
        let mx = (mr.left + mr.right) / 2;
        let ft = frame_thickness(dpi_at(mx, mr.top));
        let check = Step::Frame(vec![(mx, mr.top, true), (mx, mr.top + ft - 1, true), (mx, mr.top + ft, false), (mr.right - 1, mr.bottom - 1, true)]);
        let got = select_with(&name, "モニターの端をクリック", vec![Step::Move(mx, mr.top), check, Step::Down, Step::Up], &mut ok);
        ok &= expect_rect(&name, "モニターの端をクリック", got, recorder::fit(*mr, *mr));

    }
    ok
}
