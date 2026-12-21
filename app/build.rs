//! Gives the Windows app its icon.
//!
//! `assets/icon.res` is a compiled resource made by `assets/make_can_icon.py`.
//! The MSVC linker takes `.res` files as plain inputs, so no resource
//! compiler or extra build dependency is needed.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.res");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows && msvc {
        let res = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("assets")
            .join("icon.res");
        println!("cargo:rustc-link-arg-bins={}", res.display());
    }
}
