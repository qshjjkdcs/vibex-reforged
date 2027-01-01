fn main() {
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        println!("cargo:rerun-if-changed=resources/windows/icon.rc");
        println!("cargo:rerun-if-changed=assets/app-icons/icon.ico");
        println!("cargo:rerun-if-changed=assets/app-icons/cryosphere.ico");
        println!("cargo:rerun-if-env-changed=CRYOSPHERE_PREVIEW");
        println!("cargo:rerun-if-changed=resources/windows/cryosphere.rc");
        let resource = if std::env::var("CRYOSPHERE_PREVIEW").as_deref() == Ok("1") {
            "resources/windows/cryosphere.rc"
        } else {
            "resources/windows/icon.rc"
        };
        embed_resource::compile(resource, embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed the Vibex Windows application icon");
    }
}
