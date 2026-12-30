fn main() {
    println!("cargo:rerun-if-changed=windows/dimple.rc");
    println!("cargo:rerun-if-changed=windows/dimple.exe.manifest");
    println!("cargo:rerun-if-changed=windows/dimple.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Link the manifest/icon into every artifact (binaries and test
        // harnesses): GPUI/accesskit imports Common Controls v6 symbols such
        // as TaskDialogIndirect, which the loader can only resolve when the
        // executable carries the v6 manifest.
        embed_resource::compile_for_everything("windows/dimple.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to compile Dimple Windows resources");
    }
}
