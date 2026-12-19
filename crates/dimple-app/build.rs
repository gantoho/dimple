fn main() {
    println!("cargo:rerun-if-changed=windows/dimple.rc");
    println!("cargo:rerun-if-changed=windows/dimple.exe.manifest");
    println!("cargo:rerun-if-changed=windows/dimple.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("windows/dimple.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to compile Dimple Windows resources");
    }
}
