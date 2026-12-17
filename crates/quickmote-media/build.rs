//! Build script for `quickmote-media`.
//!
//! Links Apple VideoToolbox, CoreMedia, CoreVideo, and CoreFoundation frameworks when compiling
//! for macOS so the in-process hardware H.264 encoder and decoder have zero external crate
//! dependencies. Non-macOS targets (such as Linux) emit no framework linker flags.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
}
