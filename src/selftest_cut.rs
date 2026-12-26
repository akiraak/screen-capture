//! 自動の試験のうち、動画の切り抜きの分（`selftest_video.rs` から呼ばれる）。
//! 画面も PC の音も使わない（PC を使っている最中でも流せる）。
//!
//! コマごとに番号の入った試験用の動画（音は 1 秒ごとに鳴り、同時にまん中が白くなる）を一時フォルダーに作り、
//! 切り抜いて、指したコマのとおりか、絵と音が傷んでいないか、元の動画が変わっていないかを見る。

use std::path::Path;
use std::time::Instant;

use windows::core::Result as WinResult;
use windows::Win32::Media::MediaFoundation::IMFSample;

use crate::gpu::{Converter, Gpu};
use crate::mp4::{self, Cut, CutStats, Input, Writer, WriterOptions};
use crate::recorder;

pub const FPS: i64 = 30;
const CELL: i32 = 16;
const BITS: i32 = 16;
const TONE_HZ: f32 = 3000.0;
/// 試験用の動画の大きさ。高さを 16 の倍数にしない（メモリーを通す道で、絵の並びを詰め直す所を通す）
pub const W: u32 = 322;
pub const H: u32 = 242;
pub const SECS: i64 = 10;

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

/// 下地: 23 ピクセルの色の四角を並べたもの（絵がずれたら、わかるように）
fn base(w: i32, h: i32) -> Vec<u8> {
    let mut px = vec![255u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let k = (x / 23 * 7 + y / 23 * 13) as u32;
            let a = ((y * w + x) * 4) as usize;
            px[a..a + 3].copy_from_slice(&[(k * 37 % 200) as u8 + 30, (k * 59 % 200) as u8 + 30, (k * 83 % 200) as u8 + 30]);
        }
    }
    px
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

/// 試験用の動画を作る。録画と同じ書き方（GPU の上で NV12 に変えて、H.264 と AAC）。できない PC では、メモリーから渡す。
/// 返すのは、作り方の説明
pub fn make(path: &Path, w: u32, h: u32, frames: i64) -> Result<String, String> {
    let mut last = String::new();
    for input in [Input::Nv12, Input::Memory] {
        match make_with(path, w, h, frames, input) {
            Ok(encoder) => return Ok(format!("エンコーダー {}、色を変えるのは {}", encoder, if input == Input::Nv12 { "GPU" } else { "メモリー" })),
            Err(e) => last = e.message(),
        }
        let _ = std::fs::remove_file(path);
    }
    Err(last)
}

fn make_with(path: &Path, w: u32, h: u32, frames: i64, input: Input) -> WinResult<String> {
    let fps = FPS as u32;
    // 先に作ったものが、最後に放される
    let gpu = if input == Input::Nv12 { Some(Gpu::new()?) } else { None };
    let manager = match &gpu {
        Some(g) => Some(mp4::device_manager(g)?),
        None => None,
    };
    let on_gpu = match (&gpu, &manager) {
        (Some(g), Some(m)) => {
            let current = g.texture(w, h, false)?;
            let converter = Converter::new(g, &current, w, h, fps)?;
            Some((g, current, recorder::allocator(m, w, h)?, converter))
        }
        _ => None,
    };
    let writer = Writer::create(path, &WriterOptions { w, h, fps, bitrate: recorder::bitrate_for(w, h), audio: true, input, manager: manager.as_ref() })?;
    let name = writer.encoder_name();
    let base = base(w as i32, h as i32);
    let mut px = base.clone();
    let mut audio_at = 0i64;
    for n in 0..frames {
        draw(&mut px, &base, w as i32, h as i32, n);
        let sample: IMFSample = match &on_gpu {
            Some((g, current, allocator, converter)) => unsafe {
                g.ctx.UpdateSubresource(current, 0, None, px.as_ptr() as *const _, w * 4, 0);
                // 置き場が空くまで待つ（エンコーダーが追いつくまで）
                let from = Instant::now();
                loop {
                    match recorder::gpu_sample(allocator, converter) {
                        Ok(s) => break s,
                        Err(e) if from.elapsed().as_secs() >= 5 => return Err(e),
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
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

struct Seen {
    /// （時刻、コマの番号）
    frames: Vec<(i64, Option<i64>)>,
    /// 取っておいた絵（コマの番号、絵）
    kept: Vec<(i64, Vec<u8>)>,
    /// まん中が白くなった時刻
    flashes: Vec<i64>,
    w: i32,
    h: i32,
}

/// 動画を復号して、コマの番号を読む。keep（何コマ目か、コマの番号）が true の絵を取っておく
fn scan(path: &Path, keep: &dyn Fn(usize, i64) -> bool) -> Result<Seen, String> {
    let mut s = Seen { frames: Vec::new(), kept: Vec::new(), flashes: Vec::new(), w: 0, h: 0 };
    let mut was = false;
    mp4::decode_video(path, |time, w, h, px| {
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
    })
    .map_err(|e| format!("動画を絵に戻せない: {}", e.message()))?;
    Ok(s)
}

/// 2 つの絵の違い: ずらさないときの色の差の平均、いちばん合うずれ、色ごとの偏り（a − b の平均）のいちばん大きいもの
fn compare(a: &[u8], b: &[u8], w: i32, h: i32) -> (f64, (i32, i32), f64) {
    let mut bias = [0f64; 3];
    let n = (w * h) as f64;
    for i in 0..(w * h) as usize {
        for c in 0..3 {
            bias[c] += (a[i * 4 + c] as f64 - b[i * 4 + c] as f64) / n;
        }
    }
    let mut best = (f64::MAX, (0, 0));
    let mut at0 = 0.0;
    for dy in -2i32..=2 {
        for dx in -2i32..=2 {
            let (mut sum, mut cnt) = (0u64, 0u64);
            for y in (2..h - 2).step_by(3) {
                for x in (2..w - 2).step_by(3) {
                    let p = (((y + dy) * w + x + dx) * 4) as usize;
                    let q = ((y * w + x) * 4) as usize;
                    for c in 0..3 {
                        sum += (a[p + c] as i32 - b[q + c] as i32).unsigned_abs() as u64;
                    }
                    cnt += 3;
                }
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
    (at0, best.1, bias.iter().fold(0f64, |m, v| m.max(v.abs())))
}

/// 切り抜いた動画が、元の動画の c の範囲になっているかを見る。copied なら、圧縮し直していないはず。
/// 合わない所を並べて返す（空なら、合っている）。info には、出す数字を入れる
pub fn check(orig: &Path, cutp: &Path, c: &Cut, copied: bool, info: &mut String) -> Vec<String> {
    let mut bad = Vec::new();
    match check_inner(orig, cutp, c, copied, info, &mut bad) {
        Ok(()) => bad,
        Err(e) => {
            bad.push(e);
            bad
        }
    }
}

fn check_inner(orig: &Path, cutp: &Path, c: &Cut, copied: bool, info: &mut String, bad: &mut Vec<String>) -> Result<(), String> {
    let mut note = |good: bool, text: String| {
        if !good {
            bad.push(text);
        }
    };
    let total = mp4::inspect(cutp).map_err(|e| format!("切り抜いた動画を読めない: {}", e.message()))?;
    // 切り抜いた方: 最初、まん中、最後の絵を取っておく
    let n_cut = total.video_samples.len();
    let seen = scan(cutp, &|i, _| i == 0 || i == n_cut / 2 || i + 1 == n_cut)?;
    let numbers: Vec<i64> = seen.frames.iter().filter_map(|f| f.1).collect();
    if numbers.len() != seen.frames.len() || numbers.is_empty() {
        return Err(format!("コマの番号を読めない（{} コマのうち {}）", seen.frames.len(), numbers.len()));
    }
    // 元の動画: 同じ番号の絵を取っておく
    let wanted: Vec<i64> = seen.kept.iter().map(|k| k.0).collect();
    let src = scan(orig, &|_, n| wanted.contains(&n))?;
    let src_last = src.frames.iter().filter_map(|f| f.1).max().unwrap_or(0);
    let want_first = c.start * FPS / 10_000_000;
    let want_last = if c.end == i64::MAX { src_last } else { (c.end * FPS / 10_000_000).min(src_last) };
    let (first, last) = (numbers[0], *numbers.last().unwrap());
    info.push_str(&format!("{}〜{} 番のコマ", first, last));
    note(first == want_first, format!("最初のコマが {} 番（指したのは {} 番）", first, want_first));
    note(last == want_last, format!("最後のコマが {} 番（指したのは {} 番）", last, want_last));
    let in_order = numbers.windows(2).all(|p| p[1] == p[0] + 1);
    note(in_order && numbers.len() as i64 == want_last - want_first + 1, format!("コマの数が {}（{} のはず）、番号が 1 つずつ進む: {}", numbers.len(), want_last - want_first + 1, in_order));
    // 時刻: 頭が 0 で、元と同じ間隔
    let worst = seen.frames.iter().zip(&numbers).map(|(f, n)| (f.0 - (frame_time(*n) - frame_time(first))).abs()).max().unwrap_or(0);
    note(worst <= 10_000, format!("コマの時刻が、元と最大 {:.2} ミリ秒ずれている（頭は {:.4} 秒）", worst as f64 / 1e4, seen.frames[0].0 as f64 / 1e7));
    // 絵: 同じ番号のコマと比べる
    note((seen.w, seen.h) == (src.w, src.h), format!("大きさが {}x{}（元は {}x{}）", seen.w, seen.h, src.w, src.h));
    if (seen.w, seen.h) == (src.w, src.h) {
        let mut worst = 0f64;
        for (n, px) in &seen.kept {
            match src.kept.iter().find(|k| k.0 == *n) {
                Some((_, spx)) => {
                    let (d, shift, bias) = compare(px, spx, seen.w, seen.h);
                    worst = worst.max(d);
                    let good = shift == (0, 0) && if copied { d == 0.0 } else { d < 10.0 && bias < 1.5 };
                    note(good, format!("{} 番の絵が、元と違う: 色の差の平均 {:.2}、色の偏り {:.2}、いちばん合うずれ {:?}", n, d, bias, shift));
                }
                None => note(false, format!("{} 番の絵が、元の動画に無い", n)),
            }
        }
        info.push_str(&format!("、元との色の差 {:.2}", worst));
    }
    // 圧縮し直していないなら、コマの中身が元と同じ
    if copied {
        let a = mp4::inspect(orig).map_err(|e| format!("元の動画を読めない: {}", e.message()))?;
        let from = a.video_samples.iter().position(|s| s.time == frame_time(first));
        let same = from.is_some_and(|from| total.video_samples.iter().enumerate().all(|(k, s)| a.video_samples.get(from + k).is_some_and(|q| q.hash == s.hash && q.len == s.len && q.time == s.time)));
        note(same, "絵のコマの中身か時刻が、元と違う（圧縮し直していないはず）".into());
    }
    // 音
    note(total.has_audio == c.keep_audio, format!("音のトラックが{}", if total.has_audio { "ある（無いはず）" } else { "無い（あるはず）" }));
    if total.has_audio && c.keep_audio {
        let (afirst, pcm) = mp4::decode_audio(cutp).map_err(|e| format!("音を戻せない: {}", e.message()))?;
        let tones: Vec<i64> = crate::audio::find_tones(&pcm, TONE_HZ).into_iter().map(|f| afirst + mp4::frames_to_hns(f)).collect();
        // 元の動画では、k 秒ちょうどに鳴る。切ったあとは、頭の分だけ前に動く
        let (t0, vend) = (frame_time(first), frame_time(last + 1));
        // 切る場所が音の途中なら、残った分（30 ミリ秒より長ければ）が、頭から鳴る
        let want: Vec<i64> = (1..).map(|k| k * 10_000_000).take_while(|t| *t < vend).filter(|t| (*t + 1_500_000).min(vend) - (*t).max(t0) >= 300_000).map(|t| t.max(t0) - t0).collect();
        let secs = |v: &[i64]| v.iter().map(|t| (*t as f64 / 1e4).round() / 1e3).collect::<Vec<_>>();
        if tones.len() == want.len() && !want.is_empty() {
            let worst = tones.iter().zip(&want).map(|(a, b)| (a - b).abs()).max().unwrap_or(0);
            note(worst <= 250_000, format!("音の鳴り始めが、あるはずの時刻と最大 {:.1} ミリ秒ずれている", worst as f64 / 1e4));
            if seen.flashes.len() == tones.len() {
                let worst = seen.flashes.iter().zip(&tones).map(|(v, a)| ((a - v) as f64 / 1e4).abs()).fold(0f64, f64::max);
                info.push_str(&format!("、音と絵のずれ {:.0} ms", worst));
                note(worst <= 40.0, format!("音と絵が {:.0} ミリ秒ずれている", worst));
            } else {
                note(false, format!("絵が白くなった回数 {} と、音の回数 {} が合わない", seen.flashes.len(), tones.len()));
            }
        } else {
            note(false, format!("音の鳴り始めが合わない: あった {:?}、あるはず {:?}（秒）", secs(&tones), secs(&want)));
        }
        // 切った頭と、鳴っていないはずの所に、雑音が無いか（いちばん大きい振れ。32768 が最大）
        let quiet = |from: i64, to: i64| -> i32 {
            let (a, b) = (((from - afirst).max(0) * 48 / 10_000) as usize * 2, ((to - afirst).max(0) * 48 / 10_000) as usize * 2);
            pcm.get(a..b.min(pcm.len())).map_or(0, |p| p.iter().map(|v| (*v as i32).abs()).max().unwrap_or(0))
        };
        if want.first() != Some(&0) {
            let peak = quiet(0, 500_000);
            note(peak < 330, format!("切った頭の 50 ミリ秒に雑音がある（いちばん大きい振れ {}）", peak));
        }
        // 最初の音までが十分に長いときだけ、その間を見る
        if let Some(first_tone) = want.first().filter(|t| **t > 3_000_000) {
            let peak = quiet(1_000_000, first_tone - 500_000);
            note(peak < 330, format!("鳴っていないはずの所に音がある（いちばん大きい振れ {}）", peak));
        }
        let (aend, vlen) = (total.audio_end(), total.video_end());
        note((aend - vlen).abs() <= 500_000, format!("長さが合わない: 絵 {:.3} 秒、音 {:.3} 秒", vlen as f64 / 1e7, aend as f64 / 1e7));
    }
    Ok(())
}

fn hns(secs: f64) -> i64 {
    (secs * 1e7).round() as i64
}

/// 切り抜きの試験。dir は、試験の動画を置く一時フォルダー（呼んだ側が消す）
pub fn run(dir: &Path) -> bool {
    let name = "切り抜き";
    let src = dir.join("cut-src.mp4");
    match make(&src, W, H, SECS * FPS) {
        Ok(how) => println!("[{}] 試験用の動画: {}x{}、{} 秒、{}", name, W, H, SECS, how),
        Err(e) => {
            println!("[{}] !! 試験用の動画を作れない: {}", name, e);
            return false;
        }
    }
    let before = std::fs::read(&src).unwrap_or_default();
    let mut ok = true;

    // （名前、範囲、音を残すか、メモリーを通すか、そのまま写すはずか）
    let cases: [(&str, f64, Option<f64>, bool, bool, bool); 7] = [
        ("終わりだけを切る（そのまま写す）", 0.0, Some(7.52), true, false, true),
        ("開始と終了を切る（圧縮し直す）", 2.35, Some(7.52), true, false, false),
        ("開始と終了を切る（圧縮し直す。メモリーを通す）", 2.35, Some(7.52), true, true, false),
        ("開始だけを切って、音も消す（圧縮し直す）", 2.35, None, false, false, false),
        ("開始がコマの境目ちょうど（4.7 秒）", 4.7, Some(6.0), true, false, false),
        ("音を消すだけ（そのまま写す）", 0.0, None, false, false, true),
        ("何も変えずに写す", 0.0, None, true, false, true),
    ];
    for (k, (what, start, end, keep_audio, in_memory, copied)) in cases.iter().enumerate() {
        let dst = dir.join(format!("cut-{}.mp4", k));
        let c = Cut { start: hns(*start), end: end.map(hns).unwrap_or(i64::MAX), keep_audio: *keep_audio };
        let from = Instant::now();
        // 進み具合は、戻らずに、終わりまで進むこと
        let mut seen: Vec<f64> = Vec::new();
        let mut progress = |p: f64| {
            seen.push(p);
            true
        };
        let r = if *in_memory { mp4::cut_in_memory(&src, &dst, &c, &mut progress) } else { mp4::cut(&src, &dst, &c, &mut progress) };
        let st: CutStats = match r {
            Ok(Some(st)) => st,
            Ok(None) => {
                println!("[{}] !! {}: やめていないのに、やめたことになった", name, what);
                ok = false;
                continue;
            }
            Err(e) => {
                println!("[{}] !! {}: {}", name, what, e.message());
                ok = false;
                continue;
            }
        };
        let took = from.elapsed().as_secs_f64();
        let mut info = String::new();
        let mut bad = check(&src, &dst, &c, *copied, &mut info);
        if st.reencoded == *copied {
            bad.push(if *copied { "圧縮し直した（そのまま写すはず）".into() } else { "そのまま写した（圧縮し直すはず）".into() });
        }
        if *in_memory && st.encoder != "ソフトウェア" {
            bad.push(format!("エンコーダーが {}（ソフトウェアのはず）", st.encoder));
        }
        let steady = seen.windows(2).all(|p| p[1] >= p[0]) && seen.iter().all(|p| (0.0..=1.0).contains(p));
        if !steady || seen.last().copied().unwrap_or(0.0) < 0.9 {
            bad.push(format!("進み具合が、戻るか、終わりまで進まない（最後は {:.2}）", seen.last().copied().unwrap_or(0.0)));
        }
        println!(
            "[{}] {}: {} コマ、{:.2} 秒{}、{}{}",
            name,
            what,
            st.frames,
            took,
            if st.reencoded { format!("、エンコーダー {}", st.encoder) } else { String::new() },
            info,
            if bad.is_empty() { "" } else { " !!" }
        );
        for b in &bad {
            println!("[{}] !! {}: {}", name, what, b);
        }
        ok &= bad.is_empty();
        let _ = std::fs::remove_file(&dst);
    }

    // 途中でやめる: 書きかけのファイルが残らない
    let dst = dir.join("cut-cancel.mp4");
    let c = Cut { start: hns(1.0), end: i64::MAX, keep_audio: true };
    let mut calls = 0;
    match mp4::cut(&src, &dst, &c, &mut |p| {
        calls += 1;
        p < 0.3
    }) {
        Ok(None) if !dst.exists() => println!("[{}] 途中でやめる: やめた（進み具合を {} 回見たあと）。書きかけのファイルは残っていない", name, calls),
        Ok(None) => {
            println!("[{}] !! 途中でやめる: 書きかけのファイルが残った", name);
            ok = false;
        }
        Ok(Some(_)) => {
            println!("[{}] !! 途中でやめる: やめずに、最後まで書いた", name);
            ok = false;
        }
        Err(e) => {
            println!("[{}] !! 途中でやめる: {}", name, e.message());
            ok = false;
        }
    }
    let _ = std::fs::remove_file(&dst);

    // 残るコマが無い範囲、読めない動画: エラーになって、ファイルが残らない
    let dst = dir.join("cut-bad.mp4");
    let after_end = Cut { start: hns(60.0), end: i64::MAX, keep_audio: true };
    let missing = dir.join("no-such.mp4");
    for (what, from, c) in [("動画より後ろを指す", &src, &after_end), ("動画が無い", &missing, &Cut::whole(true))] {
        match mp4::cut(from, &dst, c, &mut |_| true) {
            Err(e) if !dst.exists() => println!("[{}] {}: エラーになった（{}）。ファイルは残っていない", name, what, e.message().trim()),
            Err(_) => {
                println!("[{}] !! {}: エラーのあとに、ファイルが残った", name, what);
                ok = false;
            }
            Ok(_) => {
                println!("[{}] !! {}: エラーにならなかった", name, what);
                ok = false;
            }
        }
        let _ = std::fs::remove_file(&dst);
    }

    // 元の動画は、変わっていない
    if std::fs::read(&src).unwrap_or_default() != before || before.is_empty() {
        println!("[{}] !! 元の動画が変わった", name);
        ok = false;
    } else {
        println!("[{}] 元の動画は、変わっていない", name);
    }
    let _ = std::fs::remove_file(&src);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_numbers_round_trip() {
        let (w, h) = (W as i32, H as i32);
        let base = base(w, h);
        let mut px = base.clone();
        for n in [0, 1, 70, 141, 225, 299, 65535] {
            draw(&mut px, &base, w, h, n);
            assert_eq!(frame_number(&px, w), Some(n));
        }
        // 印の無い絵からは、読まない
        assert_eq!(frame_number(&base, w), None);
    }

    #[test]
    fn tone_starts_each_second_after_the_first() {
        let pcm = tone(0, 48000 * 3);
        assert_eq!(pcm.len(), 48000 * 3 * 2);
        assert!(pcm[..48000 * 2].iter().all(|v| *v == 0));
        assert!(pcm[48000 * 2 + 20..48000 * 2 + 200].iter().any(|v| v.abs() > 8000));
        assert!(pcm[(48000 + 7200) * 2..48000 * 2 * 2].iter().all(|v| *v == 0));
    }
}
