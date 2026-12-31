//! Build script for `quickmote-input`.
//!
//! Links Apple CoreGraphics, ApplicationServices, and CoreFoundation frameworks when compiling
//! for the in-process macOS `CGEvent` host input injector.
//! Non-macOS targets (such as Linux) emit no framework linker flags.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=ApplicationServices");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
}
