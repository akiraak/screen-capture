//! 動画を撮る機能の試作。難しいところだけを作って、確かめる。
//!
//!   video-proto info                     モニター、音のデバイス
//!   video-proto exact                    取り込んだ絵が、1 ピクセルもずれないか（モニターごと）
//!   video-proto border                   黄色い枠を消せるか
//!   video-proto record [オプション] <out.mp4>
//!   video-proto inspect <mp4>            中身（大きさ、コマの数、長さ、音）
//!   video-proto sizes                    エンコーダーが受ける大きさ
//!   video-proto strip <in.mp4> <out.mp4> 音を取り除く（圧縮し直さない）
//!   video-proto sync [オプション] <out.mp4> 音と絵のずれ
//!   video-proto play <mp4>               再生（Media Engine）
//!
//! 切り抜きの試作（docs/plans/archive/video-trim.md の Step 2）。画面も音も使わない:
//!   video-proto cuttest [--size 幅x高さ] [--secs 秒] [--noproc] [--bitrate 倍] [--keep]
//!                                        試験用の動画を一時フォルダーに作り、切り抜いて、確かめる（--keep が無ければ消す）
//!   video-proto mkcut <out.mp4> [--size 幅x高さ] [--secs 秒] [--mem]   試験用の動画だけを作る
//!   video-proto playrange                範囲の中の再生（終了で止める）。画面の右下に、試験用の動画の小さいウィンドウを 1 分半ほど出す（音は出さない）
//!
//! 画面を録るが、できた MP4 は指定した場所にだけ書く。リポジトリには入れないこと。

mod audio;
mod common;
mod cut;
mod mp4;
mod player;
mod range;
mod rec;
mod testwin;
mod wgc;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FILETIME, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use common::{monitors, Monitor, Res};
use testwin::TestWin;

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // MF の DLL を呼ばない命令。DLL が無い PC でも動くことを確かめるため
    if args.first().map(String::as_str) == Some("hello") {
        println!("hello（Media Foundation を使わずに起動できた）");
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let r = match args.first().map(String::as_str) {
        Some("info") => info(),
        Some("exact") => exact(),
        Some("border") => border(),
        Some("exactvideo") => exact_video(&args[1..]),
        Some("record") => record(&args[1..]),
        Some("inspect") => inspect(Path::new(&args[1])),
        Some("sizes") => sizes(&args[1..]),
        Some("strip") => strip(Path::new(&args[1]), Path::new(&args[2])),
        Some("sync") => sync(&args[1..]),
        Some("analyze") => analyze(Path::new(&args[1])),
        Some("cuttest") => cut_test(&args[1..]),
        Some("mkcut") => mk_cut(&args[1..]),
        Some("playrange") => {
            // 編集画面と同じく、画面のスレッド（STA）で動かす
            std::thread::spawn(move || -> Res<()> {
                mp4::startup()?;
                let dir = std::env::temp_dir().join("video-proto");
                std::fs::create_dir_all(&dir)?;
                let ok = range::run(&dir)?;
                println!("{}", if ok { "OK" } else { "NG" });
                Ok(())
            })
            .join()
            .unwrap()
        }
        Some("dumpframe") => dump_frame(Path::new(&args[1]), args[2].parse().unwrap_or(0), Path::new(&args[3])),
        Some("play") => {
            // 編集画面と同じく、画面のスレッド（STA）で動かす
            let p = PathBuf::from(&args[1]);
            std::thread::spawn(move || player::play(&p)).join().unwrap().map(|ok| println!("{}", if ok { "OK: 再生できた" } else { "NG" }))
        }
        _ => {
            eprintln!("使い方は src/main.rs の頭を見る");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("失敗: {}", e);
        std::process::exit(1);
    }
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn pick_monitor(args: &[String]) -> Monitor {
    let all = monitors();
    match opt(args, "--monitor").and_then(|s| s.parse::<usize>().ok()) {
        Some(i) => all[i],
        None => *all.iter().find(|m| m.primary).unwrap_or(&all[0]),
    }
}

fn cpu_seconds() -> f64 {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

fn info() -> Res<()> {
    for (i, m) in monitors().iter().enumerate() {
        let r = m.rect;
        println!("モニター {}: {}x{} 左上 ({}, {}){}", i, r.right - r.left, r.bottom - r.top, r.left, r.top, if m.primary { " 主" } else { "" });
    }
    match audio::devices() {
        Ok(list) => {
            for (i, (id, name, default)) in list.iter().enumerate() {
                let f = audio::mix_format(Some(id)).map(|(ch, rate, bits)| format!("{} チャンネル、{} Hz、{} ビット", ch, rate, bits)).unwrap_or_default();
                println!("音の再生デバイス {}: {}（{}、消音 {:?}）{}", i, name, f, audio::mute(Some(id), None).unwrap_or(false), if *default { " 既定" } else { "" });
            }
        }
        Err(e) => println!("音の再生デバイス: 無い（{}）", e),
    }
    println!("画面の取り込み（Windows.Graphics.Capture）: {:?}", windows::Graphics::Capture::GraphicsCaptureSession::IsSupported());
    println!("Media Foundation: {:?}", mp4::startup());
    for e in mp4::h264_encoders() {
        println!("H.264 のエンコーダー {}", e);
    }
    Ok(())
}

/// モニターの r を、取り込みで読む（BGRA）
fn grab(gpu: &wgc::Gpu, cap: &wgc::Capture, mon: &Monitor, r: RECT, wait: Duration) -> Res<Vec<u8>> {
    let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
    let staging = gpu.texture(w, h, true)?;
    let until = Instant::now() + wait;
    let mut got = false;
    // 待っている間に届いたコマのうち、最後のものを使う
    loop {
        if let Some((tex, _, _)) = cap.latest() {
            gpu.copy_region(&staging, 0, &tex, (r.left - mon.rect.left) as u32, (r.top - mon.rect.top) as u32, w, h);
            got = true;
        }
        if Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !got {
        return Err("コマが届かない".into());
    }
    let mut px = Vec::new();
    gpu.read(&staging, w, h, &mut px)?;
    Ok(px)
}

/// a と b（BGRA）で、色が違うピクセルの数（アルファは見ない）
fn diff_count(a: &[u8], b: &[u8]) -> usize {
    a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| p[..3] != q[..3]).count()
}

fn exact() -> Res<()> {
    let gpu = wgc::Gpu::new()?;
    let mut ok = true;
    for (i, m) in monitors().iter().enumerate() {
        // 半端な位置と大きさ（奇数）に置く
        let r = RECT { left: m.rect.left + 101, top: m.rect.top + 57, right: m.rect.left + 101 + 321, bottom: m.rect.top + 57 + 243 };
        let want = testwin::pattern(321, 243, i as u32);
        let win = TestWin::show(r, want.clone());
        let placed = win.actual_rect();
        let cap = wgc::Capture::new(&gpu, m.handle, false, false)?;
        let got = grab(&gpu, &cap, m, r, Duration::from_millis(700))?;
        let bad = diff_count(&got, &want);
        // まわりも 1 ピクセルずつ見る: 1 つ外側は、試験用の画面の色ではないはず
        println!(
            "モニター {} ({}x{}): 置いた所 {:?}、違うピクセル {} / {}、取り込みの大きさ {}x{}、黄色い枠を消せた {}",
            i,
            m.rect.right - m.rect.left,
            m.rect.bottom - m.rect.top,
            (placed.left, placed.top, placed.right, placed.bottom),
            bad,
            want.len() / 4,
            cap.size.Width,
            cap.size.Height,
            cap.borderless
        );
        if bad != 0 {
            ok = false;
            // どれだけずれているかを探す
            let big = RECT { left: r.left - 8, top: r.top - 8, right: r.right + 8, bottom: r.bottom + 8 };
            let around = grab(&gpu, &cap, m, big, Duration::from_millis(200))?;
            let bw = (big.right - big.left) as usize;
            let mut best = (usize::MAX, 0, 0);
            for dy in -8i32..=8 {
                for dx in -8i32..=8 {
                    let mut bad = 0;
                    for y in 0..243usize {
                        for x in 0..321usize {
                            let s = ((y as i32 + 8 + dy) as usize * bw + (x as i32 + 8 + dx) as usize) * 4;
                            if around[s..s + 3] != want[(y * 321 + x) * 4..(y * 321 + x) * 4 + 3] {
                                bad += 1;
                            }
                        }
                    }
                    if bad < best.0 {
                        best = (bad, dx, dy);
                    }
                }
            }
            println!("  いちばん合うずれ: ({}, {}) で違うピクセル {}", best.1, best.2, best.0);
        }
    }
    println!("{}", if ok { "OK: ずれなし" } else { "NG" });
    Ok(())
}

/// 録った動画の中で、絵の位置がずれていないか。試験用の画面と同じ四角を録り、1 コマを戻して比べる。
/// 圧縮で色は少し変わるので、上下左右に 2 ピクセルまでずらして比べ、ずらさないときが一番合うことで見る
fn exact_video(args: &[String]) -> Res<()> {
    mp4::startup()?;
    let dir = std::env::temp_dir().join("video-proto");
    std::fs::create_dir_all(&dir)?;
    let mut ok = true;
    for (i, m) in monitors().iter().enumerate() {
        // 16 の倍数ではない大きさ（エンコーダーの中では切り上げられる）
        let (w, h) = match opt(args, "--size").map(|s| s.split('x').filter_map(|p| p.parse().ok()).collect::<Vec<i32>>()) {
            Some(v) if v.len() == 2 => (v[0], v[1]),
            _ => (322i32, 242i32),
        };
        let r = RECT { left: m.rect.left + 101, top: m.rect.top + 57, right: m.rect.left + 101 + w, bottom: m.rect.top + 57 + h };
        let want = testwin::blocks(w, h, 23);
        let win = TestWin::show(r, want.clone());
        std::thread::sleep(Duration::from_millis(300));
        let path = dir.join(format!("exact-{}.mp4", i));
        let mut o = options(args, m, r, &path);
        o.cursor = false;
        o.audio = false;
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2500));
            s2.store(true, Ordering::SeqCst);
        });
        let st = rec::record(&o, stop)?;
        drop(win);
        // まん中あたりのコマ
        let mut frame: Option<(u32, u32, Vec<u8>)> = None;
        let mut n = 0;
        mp4::decode_video(&path, |_, fw, fh, px| {
            n += 1;
            if n == 20 {
                frame = Some((fw, fh, px.to_vec()));
            }
            n < 20
        })?;
        let _ = std::fs::remove_file(&path);
        let (fw, fh, got) = frame.ok_or("コマが足りない")?;
        if (fw as i32, fh as i32) != (w, h) {
            println!("モニター {}: NG 動画の大きさ {}x{}（録ったのは {}x{}）", i, fw, fh, w, h);
            ok = false;
            continue;
        }
        // ずらして比べる（重なる所だけ）
        let mut best = (f64::MAX, 0, 0);
        let mut at0 = 0.0;
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                let (mut sum, mut cnt) = (0u64, 0u64);
                for y in 2..h - 2 {
                    for x in 2..w - 2 {
                        let a = (((y + dy) * w + x + dx) * 4) as usize;
                        let b = ((y * w + x) * 4) as usize;
                        for c in 0..3 {
                            sum += (got[a + c] as i32 - want[b + c] as i32).unsigned_abs() as u64;
                        }
                        cnt += 3;
                    }
                }
                let d = sum as f64 / cnt as f64;
                if (dx, dy) == (0, 0) {
                    at0 = d;
                }
                if d < best.0 {
                    best = (d, dx, dy);
                }
            }
        }
        // 色の四角のまん中だけ（縁は、色の情報を間引く圧縮でにじむ）。色の決まりが合っていれば、ほぼ同じ色になる
        let (mut isum, mut icnt, mut worst) = (0u64, 0u64, 0u32);
        let mut signed = [0i64; 3];
        for y in 0..h {
            for x in 0..w {
                if (x % 23).min(22 - x % 23) < 6 || (y % 23).min(22 - y % 23) < 6 || x >= w - 23 || y >= h - 23 {
                    continue;
                }
                let a = ((y * w + x) * 4) as usize;
                for c in 0..3 {
                    let d = got[a + c] as i32 - want[a + c] as i32;
                    isum += d.unsigned_abs() as u64;
                    signed[c] += d as i64;
                    worst = worst.max(d.unsigned_abs());
                }
                icnt += 1;
            }
        }
        println!(
            "  四角のまん中の色の差: 平均 {:.2}、最大 {}、色ごとの偏り B {:+.2} G {:+.2} R {:+.2}",
            isum as f64 / (icnt * 3) as f64,
            worst,
            signed[0] as f64 / icnt as f64,
            signed[1] as f64 / icnt as f64,
            signed[2] as f64 / icnt as f64
        );
        if std::env::var_os("PROTO_DEBUG").is_some() {
            for k in 0..10 {
                let (x, y) = (11 + 23 * k, 11 + 23 * (k % 5));
                let a = ((y * w + x) * 4) as usize;
                println!("    元 BGR {:?} → 動画 {:?}", &want[a..a + 3], &got[a..a + 3]);
            }
        }
        let good = (best.1, best.2) == (0, 0) && at0 < 12.0;
        ok &= good;
        println!("モニター {}: {} いちばん合うずれ ({}, {})、ずらさないときの色の差 平均 {:.2}（0〜255）、エンコーダー {}", i, if good { "OK" } else { "NG" }, best.1, best.2, at0, st.encoder);
    }
    println!("{}", if ok { "OK: 動画の中でもずれなし" } else { "NG" });
    Ok(())
}

/// GDI で、モニターの縁の帯（上の 8 行）を撮る
fn edge_strip(m: &Monitor) -> Vec<u8> {
    let w = m.rect.right - m.rect.left;
    let h = 8;
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(mem, dib.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), m.rect.left, m.rect.top, SRCCOPY | CAPTUREBLT);
        let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        px
    }
}

fn border() -> Res<()> {
    let gpu = wgc::Gpu::new()?;
    let m = pick_monitor(&[]);
    let before = edge_strip(&m);
    for want_border in [true, false] {
        let cap = wgc::Capture::new(&gpu, m.handle, true, want_border)?;
        std::thread::sleep(Duration::from_millis(1200));
        let now = edge_strip(&m);
        let changed = diff_count(&before, &now);
        println!(
            "枠を{}: IsBorderRequired = {:?}、画面の上の縁で変わったピクセル {} / {}",
            if want_border { "出す" } else { "消す" },
            cap.session.IsBorderRequired(),
            changed,
            now.len() / 4
        );
        drop(cap);
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn parse_rect(s: &str) -> Option<RECT> {
    let v: Vec<i32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    (v.len() == 4).then(|| RECT { left: v[0], top: v[1], right: v[0] + v[2], bottom: v[1] + v[3] })
}

fn options(args: &[String], m: &Monitor, rect: RECT, path: &Path) -> rec::Options {
    let rect = rec::fit(rect, m.rect);
    let (w, h) = ((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32);
    rec::Options {
        monitor: m.handle,
        mon_rect: m.rect,
        rect,
        path: path.to_path_buf(),
        audio: !flag(args, "--no-audio"),
        audio_device: opt(args, "--device").and_then(|s| s.parse::<usize>().ok()).and_then(|i| audio::devices().ok()?.get(i).map(|d| d.0.clone())),
        input: if flag(args, "--cpu") {
            mp4::Input::Memory
        } else if flag(args, "--bgra") {
            mp4::Input::Bgra
        } else {
            mp4::Input::Nv12
        },
        hw: !flag(args, "--sw"),
        cursor: !flag(args, "--no-cursor"),
        border: flag(args, "--border"),
        fps: opt(args, "--fps").and_then(|s| s.parse().ok()).unwrap_or(30),
        bitrate: opt(args, "--bitrate").and_then(|s| s.parse().ok()).unwrap_or(rec::bitrate_for(w, h)),
        fragmented: flag(args, "--fragmented"),
        skip_every: opt(args, "--skip-every").and_then(|s| s.parse().ok()).unwrap_or(0),
    }
}

fn print_stats(st: &rec::Stats, wall: f64, cpu: f64) {
    println!("エンコーダー: {}", st.encoder);
    println!("黄色い枠を消せた: {}", st.borderless);
    println!(
        "書いたコマ {}（1 秒に {:.2}）、画面から届いたコマ {}、飛ばしたコマ {}、書き込みの待ち 平均 {:.2} ms 最大 {:.2} ms",
        st.frames,
        st.frames as f64 / (st.duration as f64 / 1e7).max(0.001),
        st.captured,
        st.late,
        st.write_ms_avg,
        st.write_ms_max
    );
    println!("長さ {:.3} 秒、かかった時間 {:.2} 秒、CPU {:.2} 秒（コア 1 つの {:.1}%）", st.duration as f64 / 1e7, wall, cpu, cpu / wall * 100.0);
    if let Some(e) = &st.audio_error {
        println!("音を取り込めない: {}", e);
    }
    if let Some(a) = &st.audio {
        println!(
            "音: かたまり {}、取り込んだ {:.3} 秒、無音で埋めた {:.3} 秒（{} 回）、捨てた {} サンプル、時刻のずれ {}〜{} サンプル、付いた時刻の先行 {:.1} ms、書いた {:.3} 秒、開き直し {}、エラー {:?}",
            a.packets,
            a.captured as f64 / 48000.0,
            a.silence as f64 / 48000.0,
            a.gaps,
            a.dropped,
            a.jitter_min,
            a.jitter_max,
            a.lead as f64 / 48.0,
            a.written as f64 / 48000.0,
            a.reopened,
            a.error
        );
    }
    if let Some(s) = &st.stopped {
        println!("途中で止まった: {}", s);
    }
}

fn record(args: &[String]) -> Res<()> {
    let path = PathBuf::from(args.last().ok_or("出力のパスが無い")?);
    let m = pick_monitor(args);
    let rect = opt(args, "--rect").and_then(parse_rect).unwrap_or(m.rect);
    let secs: f64 = opt(args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let o = options(args, &m, rect, &path);
    println!(
        "録る: モニター {}x{} の中の {}x{}（左上 {}, {}）、{} 秒、{} bps、コマの渡し方 {}、エンコーダー {}",
        m.rect.right - m.rect.left,
        m.rect.bottom - m.rect.top,
        o.rect.right - o.rect.left,
        o.rect.bottom - o.rect.top,
        o.rect.left,
        o.rect.top,
        secs,
        o.bitrate,
        format!("{:?}", o.input),
        if o.hw { "GPU も可" } else { "ソフトウェアだけ" }
    );
    // 画面を動かしつづける（コマが届きつづけるように）
    let anim = flag(args, "--anim").then(|| {
        let r = RECT { left: m.rect.left + 200, top: m.rect.top + 200, right: m.rect.left + 200 + 640, bottom: m.rect.top + 200 + 360 };
        let win = TestWin::show(r, testwin::pattern(640, 360, 0));
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut k = 0u32;
            while !s2.load(Ordering::SeqCst) {
                k += 3;
                win.update(|px| px.copy_from_slice(&testwin::pattern(640, 360, k)));
                std::thread::sleep(Duration::from_millis(8));
            }
        });
        (stop, t)
    });
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(secs));
        s2.store(true, Ordering::SeqCst);
    });
    let (c0, t0) = (cpu_seconds(), Instant::now());
    let st = rec::record(&o, stop);
    let (cpu, wall) = (cpu_seconds() - c0, t0.elapsed().as_secs_f64());
    if let Some((stop, t)) = anim {
        stop.store(true, Ordering::SeqCst);
        let _ = t.join();
    }
    let st = st?;
    print_stats(&st, wall, cpu);
    inspect(&path)
}

fn inspect(path: &Path) -> Res<()> {
    mp4::startup()?;
    let i = mp4::inspect(path)?;
    println!("ファイル: {} バイト", std::fs::metadata(path)?.len());
    match &i.video {
        Some((w, h, f)) => {
            let n = i.video_samples.len();
            let keys = i.video_samples.iter().filter(|s| s.key).count();
            let durs: Vec<i64> = i.video_samples.windows(2).map(|p| p[1].time - p[0].time).collect();
            println!(
                "絵: {}x{} {}、コマ {}（キー {}）、頭 {:.4} 秒、終わり {:.4} 秒、コマの間 {:.2}〜{:.2} ms",
                w,
                h,
                f,
                n,
                keys,
                i.video_samples.first().map(|s| s.time).unwrap_or(0) as f64 / 1e7,
                i.video_end() as f64 / 1e7,
                durs.iter().min().copied().unwrap_or(0) as f64 / 1e4,
                durs.iter().max().copied().unwrap_or(0) as f64 / 1e4
            );
        }
        None => println!("絵: 無い"),
    }
    match &i.audio {
        Some((rate, ch, f)) => println!(
            "音: {} Hz {} チャンネル {}、かたまり {}、頭 {:.4} 秒、終わり {:.4} 秒",
            rate,
            ch,
            f,
            i.audio_samples.len(),
            i.audio_samples.first().map(|s| s.time).unwrap_or(0) as f64 / 1e7,
            i.audio_end() as f64 / 1e7
        ),
        None => println!("音: 無い"),
    }
    Ok(())
}

/// 作った絵を、決まった大きさで MP4 にしてみる
fn synth(path: &Path, w: u32, h: u32, gpu: bool, hw: bool) -> Res<String> {
    let g = wgc::Gpu::new()?;
    let manager = if gpu {
        unsafe {
            use windows::Win32::Media::MediaFoundation::MFCreateDXGIDeviceManager;
            let (mut token, mut m) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut m)?;
            let m = m.unwrap();
            m.ResetDevice(&g.device, token)?;
            Some(m)
        }
    } else {
        None
    };
    let input = if gpu { mp4::Input::Bgra } else { mp4::Input::Memory };
    let o = mp4::WriterOptions { w, h, fps: 30, bitrate: rec::bitrate_for(w, h), audio: false, input, manager: manager.as_ref(), hw, fragmented: false };
    let writer = mp4::Writer::create(path, &o)?;
    let name = writer.encoder_name();
    let px = testwin::blocks(w as i32, h as i32, 16);
    for n in 0..15 {
        let sample = if gpu {
            unsafe {
                use windows::core::Interface;
                use windows::Win32::Graphics::Direct3D11::*;
                use windows::Win32::Media::MediaFoundation::*;
                let tex = g.texture(w, h, false)?;
                g.ctx.UpdateSubresource(&tex, 0, None, px.as_ptr() as *const _, w * 4, 0);
                let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex, 0, false)?;
                let b2: IMF2DBuffer = buf.cast()?;
                buf.SetCurrentLength(b2.GetContiguousLength()?)?;
                let s = MFCreateSample()?;
                s.AddBuffer(&buf)?;
                s
            }
        } else {
            mp4::memory_sample(&px)?
        };
        writer.write_video(&sample, n * 333_333, 333_333)?;
    }
    writer.finish()?;
    let i = mp4::inspect(path)?;
    let (rw, rh, _) = i.video.clone().ok_or("絵のトラックが無い")?;
    if (rw, rh) != (w, h) || i.video_samples.len() != 15 {
        return Err(format!("読み戻したら {}x{}、コマ {}", rw, rh, i.video_samples.len()).into());
    }
    Ok(name)
}

fn sizes(args: &[String]) -> Res<()> {
    mp4::startup()?;
    let dir = std::env::temp_dir().join("video-proto-sizes");
    std::fs::create_dir_all(&dir)?;
    let list: Vec<(u32, u32)> = match opt(args, "--size") {
        Some(s) => {
            let v: Vec<u32> = s.split('x').filter_map(|p| p.parse().ok()).collect();
            vec![(v[0], v[1])]
        }
        None => vec![
            (2, 2), (16, 16), (32, 32), (48, 48), (64, 64), (96, 96), (128, 128), (144, 48), (160, 120), (256, 144), (2, 600), (600, 2), (1920, 1080), (2560, 1440), (3840, 2160),
            (4096, 2160), (4096, 2304), (5120, 1440), (5120, 2880), (7680, 4320), (1080, 3840), (2160, 4096),
        ],
    };
    println!("大きさ / コマの渡し方とエンコーダー: GPU+GPU可、メモリー+GPU可、メモリー+ソフトウェアだけ");
    for (w, h) in list {
        let mut line = format!("{:>4}x{:<4}", w, h);
        for (gpu, hw) in [(true, true), (false, true), (false, false)] {
            let path = dir.join(format!("{}x{}-{}{}.mp4", w, h, gpu as u8, hw as u8));
            let r = synth(&path, w, h, gpu, hw);
            let _ = std::fs::remove_file(&path);
            line += &match r {
                Ok(name) => format!(" | OK（{}）", name),
                Err(e) => format!(" | NG {}", e.to_string().chars().take(60).collect::<String>()),
            };
        }
        println!("{}", line);
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

fn strip(src: &Path, dst: &Path) -> Res<()> {
    mp4::startup()?;
    let t = Instant::now();
    mp4::strip_audio(src, dst)?;
    println!("音を取り除いた: {:.3} 秒", t.elapsed().as_secs_f64());
    let (a, b) = (mp4::inspect(src)?, mp4::inspect(dst)?);
    println!("元: 絵 {:?} コマ {}、音 {:?}、{} バイト", a.video, a.video_samples.len(), a.audio, std::fs::metadata(src)?.len());
    println!("後: 絵 {:?} コマ {}、音 {:?}、{} バイト", b.video, b.video_samples.len(), b.audio, std::fs::metadata(dst)?.len());
    let same_data = a.video_samples.len() == b.video_samples.len() && a.video_samples.iter().zip(&b.video_samples).all(|(p, q)| p.hash == q.hash && p.len == q.len && p.key == q.key);
    let same_time = a.video_samples.iter().zip(&b.video_samples).all(|(p, q)| p.time == q.time && p.duration == q.duration);
    println!("絵の中身が同じ（圧縮し直していない）: {}、時刻が同じ: {}、音が無い: {}", same_data, same_time, b.audio.is_none());
    if !same_time {
        for (p, q) in a.video_samples.iter().zip(&b.video_samples).take(3) {
            println!("  元 {} +{} / 後 {} +{}", p.time, p.duration, q.time, q.duration);
        }
    }
    Ok(())
}

/// 音と絵のずれ。試験用の画面を白くするのと同時に音を鳴らし、動画の中での時刻を比べる
fn sync(args: &[String]) -> Res<()> {
    let path = PathBuf::from(args.last().ok_or("出力のパスが無い")?);
    let m = pick_monitor(args);
    let secs: f64 = opt(args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(12.0);
    let every: f64 = opt(args, "--every").and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let r = RECT { left: m.rect.left + 120, top: m.rect.top + 120, right: m.rect.left + 120 + 320, bottom: m.rect.top + 120 + 240 };
    let win = TestWin::show(r, vec![0; 320 * 240 * 4]);
    win.fill(0, 0, 0);
    let o = options(args, &m, r, &path);
    // 消音にして録れるなら、音を出さずに試せる。--device で、ふだん使っていないデバイスを選べば、じゃまにならない
    let dev = o.audio_device.clone();
    let was_muted = if flag(args, "--mute") { Some(audio::mute(dev.as_deref(), Some(true))?) } else { None };
    // --gaps: 鳴らすときだけデバイスを開く（その間のほかは、何も鳴っていない = 音が届かない時間になる）
    let gaps = flag(args, "--gaps");
    let mut tone = if gaps { None } else { Some(audio::Tone::open(dev.as_deref())?) };
    let hz: f32 = 3000.0;
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let rec_thread = std::thread::spawn(move || rec::record(&o, s2));
    let begin = Instant::now();
    let mut k = 1;
    while begin.elapsed().as_secs_f64() < secs {
        let next = every * k as f64;
        let now = begin.elapsed().as_secs_f64();
        if now < next {
            std::thread::sleep(Duration::from_secs_f64((next - now).min(0.05)));
            continue;
        }
        if next + 0.6 > secs {
            break;
        }
        if gaps {
            tone = Some(audio::Tone::open(dev.as_deref())?);
        }
        // 白くして、同時に鳴らす
        win.fill(255, 255, 255);
        tone.as_ref().unwrap().beep(hz, 150, 0.5)?;
        std::thread::sleep(Duration::from_millis(300));
        win.fill(0, 0, 0);
        if gaps {
            tone = None;
        }
        k += 1;
    }
    std::thread::sleep(Duration::from_secs_f64((secs - begin.elapsed().as_secs_f64()).max(0.0)));
    stop.store(true, Ordering::SeqCst);
    let st = rec_thread.join().map_err(|_| "録画のスレッドが落ちた")?;
    if let Some(mu) = was_muted {
        audio::mute(dev.as_deref(), Some(mu))?;
    }
    drop(win);
    let st = st?;
    print_stats(&st, begin.elapsed().as_secs_f64(), 0.0);
    inspect(&path)?;
    analyze(&path)
}

/// sync で録った動画の、絵が白くなった時刻と、音が鳴り始めた時刻を比べる
fn analyze(path: &Path) -> Res<()> {
    mp4::startup()?;
    // 絵: 黒から白に変わったコマの時刻
    let mut flashes = Vec::new();
    let mut was_white = false;
    mp4::decode_video(path, |time, w, h, px| {
        let c = ((h / 2 * w + w / 2) * 4) as usize;
        let white = px[c] as u32 + px[c + 1] as u32 + px[c + 2] as u32 > 384;
        if white && !was_white {
            flashes.push(time);
        }
        was_white = white;
        true
    })?;
    // 音: 鳴り始めの時刻
    let (first, pcm) = mp4::decode_audio(path)?;
    let tones: Vec<i64> = audio::find_tones(&pcm, 3000.0).into_iter().map(|f| first + mp4::frames_to_hns(f)).collect();
    println!("絵が白くなった時刻（秒）: {:?}", flashes.iter().map(|t| (*t as f64 / 1e4).round() / 1e3).collect::<Vec<_>>());
    println!("音が鳴り始めた時刻（秒）: {:?}", tones.iter().map(|t| (*t as f64 / 1e4).round() / 1e3).collect::<Vec<_>>());
    if flashes.len() == tones.len() && !flashes.is_empty() {
        let d: Vec<f64> = flashes.iter().zip(&tones).map(|(v, a)| (a - v) as f64 / 1e4).collect();
        println!("ずれ（音 − 絵、ミリ秒）: {:?}", d.iter().map(|v| v.round()).collect::<Vec<_>>());
        println!("最初と最後のずれの差: {:.0} ms", d.last().unwrap() - d[0]);
    } else {
        println!("数が合わない（絵 {}、音 {}）", flashes.len(), tones.len());
    }
    Ok(())
}

fn size_opt(args: &[String], default: (u32, u32)) -> (u32, u32) {
    match opt(args, "--size").map(|s| s.split('x').filter_map(|p| p.parse().ok()).collect::<Vec<u32>>()) {
        Some(v) if v.len() == 2 => (v[0], v[1]),
        _ => default,
    }
}

fn mk_cut(args: &[String]) -> Res<()> {
    mp4::startup()?;
    let path = PathBuf::from(args.first().ok_or("出力のパスが無い")?);
    let (w, h) = size_opt(args, (640, 360));
    let secs: f64 = opt(args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let enc = cut::make(&path, w, h, secs, !flag(args, "--mem"))?;
    println!("作った: {}x{}、{} 秒、エンコーダー {}", w, h, secs, enc);
    println!("  {}", cut::structure(&path)?);
    Ok(())
}

/// 切り抜きをまとめて試す。試験用の動画を一時フォルダーに作り、終わったら消す
fn cut_test(args: &[String]) -> Res<()> {
    mp4::startup()?;
    let dir = std::env::temp_dir().join("video-proto");
    std::fs::create_dir_all(&dir)?;
    let (w, h) = size_opt(args, (322, 242));
    let secs: f64 = opt(args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let scale: f64 = opt(args, "--bitrate").and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let processing = !flag(args, "--noproc");
    let src = dir.join("cut-src.mp4");
    let t = Instant::now();
    let enc = cut::make(&src, w, h, secs, true)?;
    println!("試験用の動画: {}x{}、{} 秒、{} バイト、作るのに {:.1} 秒、エンコーダー {}", w, h, secs, std::fs::metadata(&src)?.len(), t.elapsed().as_secs_f64(), enc);
    println!("  {}", cut::structure(&src)?);
    println!("  色の決まり: {}", cut::color_info(&src)?);
    let hns = |s: f64| (s * 1e7).round() as i64;
    let (a, b, all) = (secs * 0.235, secs * 0.752, secs + 1.0);
    // （名前、開始、終了、圧縮し直す、GPU の上で、音を残す）
    let cases = [
        ("終わりだけを切る（そのまま写す）", 0.0, b, false, false, true),
        ("開始と終了を切る（圧縮し直す。GPU の上でつなぐ）", a, b, true, true, true),
        ("開始と終了を切る（圧縮し直す。メモリーを通す）", a, b, true, false, true),
        ("開始だけを切って、音も消す（圧縮し直す）", a, all, true, true, false),
        ("音を消すだけ（そのまま写す）", 0.0, all, false, false, false),
    ];
    let mut ok = true;
    for (k, (name, start, end, reencode, on_gpu, keep_audio)) in cases.iter().enumerate() {
        println!("[{}] {}: {:.3}〜{:.3} 秒", k + 1, name, start, end.min(secs));
        let dst = dir.join(format!("cut-{}.mp4", k + 1));
        let o = cut::CutOptions { start: hns(*start), end: hns(*end), reencode: *reencode, on_gpu: *on_gpu, keep_audio: *keep_audio, processing, bitrate_scale: scale };
        match cut::cut(&src, &dst, &o) {
            Ok(st) => {
                let len = (st.vend - st.t0) as f64 / 1e7;
                println!(
                    "    書いた: {:.2} 秒（残した長さ {:.2} 秒の {:.1} 倍の速さ）、絵 {} コマ、音 {} かたまり、{} バイト、エンコーダー {}{}",
                    st.secs,
                    len,
                    len / st.secs.max(1e-9),
                    st.frames,
                    st.audio,
                    std::fs::metadata(&dst)?.len(),
                    st.encoder,
                    if *reencode { format!("、復号した大きさ {}x{}、ビット レート {} kbps", st.decoded.0, st.decoded.1, st.bitrate / 1000) } else { String::new() }
                );
                println!("    {}", cut::structure(&dst)?);
                println!("    色の決まり: {}", cut::color_info(&dst)?);
                match cut::check(&src, &dst, &cut::CheckOptions { start: hns(*start), end: hns(*end), copied: !*reencode, expect_audio: *keep_audio }) {
                    Ok(good) => ok &= good,
                    Err(e) => {
                        println!("    NG 確かめられない: {}", e);
                        ok = false;
                    }
                }
            }
            Err(e) => {
                println!("    NG 切り抜けない: {}", e);
                ok = false;
            }
        }
        if !flag(args, "--keep") {
            let _ = std::fs::remove_file(&dst);
        }
    }
    if flag(args, "--keep") {
        println!("残した: {}", dir.display());
    } else {
        let _ = std::fs::remove_file(&src);
    }
    println!("{}", if ok { "OK: 切り抜きは、指したとおり" } else { "NG" });
    Ok(())
}

/// 動画の n 番目（0 から）のコマを、BMP に書く（試験用の動画を目で見るため）
fn dump_frame(path: &Path, n: usize, out: &Path) -> Res<()> {
    mp4::startup()?;
    let mut k = 0;
    let mut got: Option<(u32, u32, Vec<u8>)> = None;
    mp4::decode_video(path, |_, w, h, px| {
        if k == n {
            got = Some((w, h, px.to_vec()));
        }
        k += 1;
        k <= n
    })?;
    let (w, h, px) = got.ok_or("そのコマが無い")?;
    let mut f = Vec::new();
    let size = 54 + px.len() as u32;
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&size.to_le_bytes());
    f.extend_from_slice(&[0; 4]);
    f.extend_from_slice(&54u32.to_le_bytes());
    f.extend_from_slice(&40u32.to_le_bytes());
    f.extend_from_slice(&(w as i32).to_le_bytes());
    f.extend_from_slice(&(-(h as i32)).to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0; 24]);
    f.extend_from_slice(&px);
    std::fs::write(out, f)?;
    println!("書いた: {}x{}", w, h);
    Ok(())
}
