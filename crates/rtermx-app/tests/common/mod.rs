/// Run CLI / askpass integration tests against the packaged executable too.
pub fn binary() -> std::path::PathBuf {
    if let Some(bundle) = std::env::var_os("RTERMX_TEST_RELEASE_BUNDLE") {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release");
        let path = if cfg!(target_os = "macos") {
            let bundle = std::path::PathBuf::from(bundle);
            if bundle.is_absolute() {
                bundle.join("Contents/MacOS/rtermx")
            } else {
                root.join("rtermx.app/Contents/MacOS/rtermx")
            }
        } else {
            root.join("rtermx")
        };
        path.canonicalize().expect("build the release bundle first")
    } else {
        env!("CARGO_BIN_EXE_rtermx").into()
    }
}
