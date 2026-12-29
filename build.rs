//! Stamps the program with a build number, and gives the Windows program its
//! icon and file properties.

use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-env-changed=FURIGANA_BUILD");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=Cargo.toml");
    // Packaging sets one number for all systems; other builds use the time.
    let build = std::env::var("FURIGANA_BUILD").ok().filter(|b| !b.is_empty()).unwrap_or_else(|| {
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        format!("dev.{seconds}")
    });
    println!("cargo:rustc-env=FURIGANA_BUILD={build}");
    let version = env!("CARGO_PKG_VERSION").replace('+', ".");
    println!("cargo:rustc-env=FURIGANA_VERSION={version}");

    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let version = format!("{version} (build {build})");
        let mut resource = winresource::WindowsResource::new();
        resource
            .set("ProductName", "Furigana Overlay")
            .set("FileDescription", "Furigana Overlay")
            .set("ProductVersion", &version)
            .set("FileVersion", &version)
            .set_icon("assets/icon.ico");
        if let Err(problem) = resource.compile() {
            println!("cargo:warning=no icon or file properties: {problem}");
        }
    }
}
