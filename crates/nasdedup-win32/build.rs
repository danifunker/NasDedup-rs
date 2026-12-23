//! The program's resources (icon, manifest, version information), compiled with
//! embed-resource, and APP_VERSION from RELEASE_VERSION when CI sets it.

use std::path::{Path, PathBuf};

fn main() {
    for file in ["app.rc", "app.manifest", "assets/app.ico"] {
        println!("cargo:rerun-if-changed={file}");
    }
    println!("cargo:rerun-if-env-changed=RELEASE_VERSION");
    // An empty value counts as not set, as in the agent's.
    let version = std::env::var("RELEASE_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").expect("cargo sets it"));
    println!("cargo:rustc-env=APP_VERSION={version}");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        resources(&version);
    }
}

/// `2026-12-22-10-30` -> `2026,12,22,10`, `0.1.0` -> `0,1,0,0`.
fn numeric(version: &str) -> String {
    let digits = version.split(|c: char| !c.is_ascii_digit());
    let mut parts: Vec<u16> = digits.filter_map(|p| p.parse().ok()).take(4).collect();
    parts.resize(4, 0);
    let parts: Vec<String> = parts.iter().map(u16::to_string).collect();
    parts.join(",")
}

fn resources(version: &str) {
    find_rc();
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets it"));
    let abs = |p: &str| dir.join(p).display().to_string().replace('\\', "/");
    let rc = std::fs::read_to_string(dir.join("app.rc"))
        .expect("app.rc")
        .replace("assets/app.ico", &abs("assets/app.ico"))
        .replace("app.manifest", &abs("app.manifest"))
        .replace("VER_NUM", &numeric(version))
        .replace("VER_STR", &format!("\"{}\"", version.replace('"', "")));
    let path = out.join("nasdedup-app.rc");
    std::fs::write(&path, rc).expect("writing the resource script");
    // Without the manifest Windows loads the old common controls and the app cannot start.
    embed_resource::compile(&path, embed_resource::NONE)
        .manifest_required()
        .expect("the icon and the manifest compile into nasdedup-app");
}

/// Name the newest Windows SDK's rc.exe when neither `RC` nor the PATH has one.
fn find_rc() {
    println!("cargo:rerun-if-env-changed=RC");
    let on_path = std::process::Command::new("rc.exe").arg("/?").output();
    if std::env::var_os("RC").is_some() || on_path.is_ok() {
        return;
    }
    let host = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let mut found: Vec<PathBuf> = ["ProgramFiles(x86)", "ProgramFiles"]
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|r| std::fs::read_dir(Path::new(&r).join(r"Windows Kits\10\bin")).ok())
        .flatten()
        .flatten()
        .map(|v| v.path().join(host).join("rc.exe"))
        .filter(|rc| rc.is_file())
        .collect();
    found.sort();
    if let Some(rc) = found.pop() {
        std::env::set_var("RC", rc);
    }
}
