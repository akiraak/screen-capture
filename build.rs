//! アイコン（assets/screen-capture.ico）を exe に入れる。
//! リソース ファイル（.res）をここで作ってリンカーに渡すので、rc.exe や外のクレートは要らない。
//!
//! Media Foundation の DLL は、遅れて読むようにする（動画を撮るときに初めて読む）。
//! Windows の N エディションには入っていないので、ふつうにリンクすると exe が起動しなくなる。

use std::path::Path;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// アイコンの番号（src/win.rs の ICON_ID と同じ）
const ICON_ID: u16 = 1;

fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // 見出しの大きさ
    for v in [0xffff, kind, 0xffff, id] {
        out.extend(v.to_le_bytes());
    }
    out.extend([0u8; 16]); // 版、フラグ、言語など
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/screen-capture.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in ["mfplat.dll", "mfreadwrite.dll"] {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{}", dll);
    }
    println!("cargo:rustc-link-lib=delayimp");
    let ico = std::fs::read("assets/screen-capture.ico").expect("assets/screen-capture.ico を読めない");
    let u32_at = |i: usize| u32::from_le_bytes(ico[i..i + 4].try_into().unwrap()) as usize;
    let count = u16::from_le_bytes([ico[4], ico[5]]);

    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]); // .res の始まりの印
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let e = 6 + 16 * i as usize;
        let (len, offset) = (u32_at(e + 8), u32_at(e + 12));
        entry(&mut res, RT_ICON, i + 1, &ico[offset..offset + len]);
        // 一覧の項目は .ico と同じで、終わりの位置だけがリソースの番号に変わる
        group.extend(&ico[e..e + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, ICON_ID, &group);

    let path = Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&path, res).expect("icon.res を書けない");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
