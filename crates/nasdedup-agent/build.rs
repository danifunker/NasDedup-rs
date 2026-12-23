fn main() {
    // APP_VERSION: RELEASE_VERSION from CI, else the Cargo version (`-dev` on debug builds).
    // Both rerun lines are needed, or a cached run pins the version a test build baked in.
    println!("cargo:rerun-if-env-changed=RELEASE_VERSION");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    // An empty value (an unset Docker build arg) counts as not set.
    let release = std::env::var("RELEASE_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let version = release
        .clone()
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap());
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let full = if profile == "debug" && release.is_none() {
        format!("{version}-dev")
    } else {
        version
    };
    println!("cargo:rustc-env=APP_VERSION={full}");
}
