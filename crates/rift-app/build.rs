fn main() {
    #[cfg(windows)]
    {
        println!("cargo::rerun-if-changed=icons/rift.rc");
        println!("cargo::rerun-if-changed=icons/rift.ico");
        embed_resource::compile("icons/rift.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the Rift application icon");
    }
}
