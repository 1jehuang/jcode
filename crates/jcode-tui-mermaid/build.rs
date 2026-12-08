// Build scripts read cargo-provided env directly; the jcode_env overlay is
// a runtime concept and is not a dependency here.
#![allow(clippy::disallowed_methods)]

fn main() {
    println!("cargo:rustc-check-cfg=cfg(mmdr_size_api_available)");
    // The pinned mermaid-rs-renderer tag (v0.3.0+) ships the render size
    // metadata API, so the size-API path is available by default. Set
    // JCODE_MMDR_SIZE_API_DISABLE=1 to force the legacy SVG-retarget path
    // (e.g. when testing against an older renderer via a Cargo patch).
    println!("cargo:rerun-if-env-changed=JCODE_MMDR_SIZE_API_DISABLE");
    // Legacy opt-in env var kept for compatibility with old build scripts.
    println!("cargo:rerun-if-env-changed=JCODE_MMDR_SIZE_API_AVAILABLE");
    if std::env::var_os("JCODE_MMDR_SIZE_API_DISABLE").is_none() {
        println!("cargo:rustc-cfg=mmdr_size_api_available");
    }
}
