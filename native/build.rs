fn main() {
    // Icon, version info and the manifest (Per-Monitor DPI v2).
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_required().unwrap();
    // Load Windows DLLs only from System32, never from the exe's folder.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
}
