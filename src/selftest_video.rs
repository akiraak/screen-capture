//! 自動の試験のうち、動画の分（`screen-capture.exe --selftest` から呼ばれる）。
//! 試験用の画面だけを録る。動画は一時フォルダーに作り、終わったら消す。
//!
//! - 取り込みのずれ: 動画にする前の 1 コマが、試験用の画面と 1 ピクセルずつ一致するか
//! - 範囲選択: ドラッグ、ウィンドウの縁、モニターの端で、録る四角が合うか。小さすぎる範囲を選べないか
//! - 録画: MP4 の大きさ・長さ・コマの数、絵の位置がずれていないか、赤い枠が写っていないか。いちばん小さい範囲を録れるか
//! - 音: 試験の音が入っているか、絵と合っているか（音と同時に、試験用の画面を白くする）
//! - 動画の編集画面: 再生、位置のバー、音を消して保存、ドラッグで渡す
//!
//! 試験の音は、既定の再生デバイスから鳴る。`--audio-device <番号>` を付けると、その再生デバイスを消音にして鳴らす
//! （使っていないデバイスを選べば、聞いている音をじゃましない）。
//! `--no-input` を付けると、マウスとキーを動かす試験（範囲選択、編集画面）を飛ばす。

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
use crate::{capture, overlay, rec_ui, video_editor, win};

pub struct Options {
    /// 動画の試験をするか
    pub video: bool,
    /// 試験の音を鳴らす再生デバイスの番号（消音にして鳴らす）。None なら、既定のデバイスで、消音にしない
    pub audio_device: Option<usize>,
    /// マウスとキーを動かす試験もするか。false なら、取り込みと録画と音だけを見る（PC を使っている最中でも流せる）
    pub input: bool,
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
        // Ctrl+S で保存: 音のトラックが無くなり、絵はそのまま
        win::bring_to_front(hwnd);
        pump(Duration::from_millis(100));
        key(VK_CONTROL, false);
        key(VIRTUAL_KEY(b'S' as u16), false);
        key(VIRTUAL_KEY(b'S' as u16), true);
        key(VK_CONTROL, true);
        if !wait(Duration::from_secs(10), || status().is_ok_and(|s| !s.has_audio && !s.dirty && s.duration > 0.0)) {
            return Err(format!("保存されない: {:?}", status()?));
        }
        let after = mp4::inspect(&path).map_err(|e| format!("保存した動画を読めない: {}", e.message()))?;
        if after.has_audio {
            return Err("保存しても、音のトラックが残っている".into());
        }
        if after.video_samples != before.video_samples {
            return Err("保存したら、絵が変わった（圧縮し直している）".into());
        }
        // 保存のあとも、同じ位置で再生できる
        if !wait(Duration::from_secs(5), || status().is_ok_and(|s| (s.position - half).abs() < 0.3 && s.error.is_none())) {
            return Err(format!("保存のあと、元の位置に戻らない: {:?}", status()?));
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
        Ok(format!("最初のコマが出る（色の差 {:.1}）、ウィンドウを広げてもずれない、再生、位置のバー、音を消して保存（絵はそのまま）、ドラッグで渡すのも OK", shown.1))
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
