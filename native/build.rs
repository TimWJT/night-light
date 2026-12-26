fn main() {
    // Icon, version info and the manifest (Per-Monitor DPI v2).
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_required().unwrap();
    // Load Windows DLLs only from System32, never from the exe's folder.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // Build the C runtime in: a clean Windows has no VCRUNTIME140.dll, and without it the
        // app would not start. (ucrt is part of Windows.) The Tauri build does the same.
        if std::env::var("PROFILE").as_deref() == Ok("release") {
            for lib in ["libvcruntimed", "vcruntime", "vcruntimed", "libcmtd", "msvcrt", "msvcrtd", "libucrt", "libucrtd"] {
                println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:{lib}.lib");
            }
            for lib in ["libcmt", "libvcruntime", "ucrt"] {
                println!("cargo:rustc-link-arg-bins=/DEFAULTLIB:{lib}.lib");
            }
        }
    }
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
}
