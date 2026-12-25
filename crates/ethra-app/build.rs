fn main() {
    slint_build::compile("../../ui/windows/app.slint").unwrap();
    println!("cargo:rerun-if-changed=ethra.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ethra.manifest");
        println!("cargo:rustc-link-arg-bin=ethra-app=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=ethra-app=/MANIFESTINPUT:{}", manifest.display());
    }
}
