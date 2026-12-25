//! The version, as nasdedup-agent's build.rs decides it.

fn main() {
    println!("cargo:rerun-if-env-changed=RELEASE_VERSION");
    let own = env!("CARGO_PKG_VERSION");
    let debug = std::env::var("PROFILE").is_ok_and(|p| p == "debug");
    let version = match std::env::var("RELEASE_VERSION") {
        Ok(v) if !v.is_empty() => v,
        _ if debug => format!("{own}-dev"),
        _ => own.to_string(),
    };
    println!("cargo:rustc-env=APP_VERSION={version}");
}
