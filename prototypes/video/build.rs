//! Media Foundation の DLL を、遅れて読む（Windows の N エディションには入っていないため）。
//! 遅れて読む形にすると、MF の関数を呼ぶまで DLL を探さないので、無い PC でも exe は起動する。
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in ["mfplat.dll", "mfreadwrite.dll", "mf.dll"] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{}", dll);
    }
    println!("cargo:rustc-link-lib=delayimp");
}
