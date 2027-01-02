fn main() {
    println!("cargo:rerun-if-changed=../../assets/icons/app-icon.ico");
    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/app-icon.ico");
        res.set("ProductName", "GitHedgehog");
        res.set("FileDescription", "GitHedgehog — Native Rust & GPUI Git Client");
        res.set("CompanyName", "GitHedgehog Contributors");
        res.set("InternalName", "git-hedgehog");
        res.set("OriginalFilename", "git-hedgehog.exe");
        res.set("LegalCopyright", "Copyright 2026 GitHedgehog Contributors");
        if let Err(err) = res.compile() {
            if std::env::var("PROFILE").as_deref() == Ok("release") {
                panic!("Failed to embed Windows icon/version resource in release build: {err}");
            }
            println!("cargo:warning=Failed to embed Windows icon resource: {err}");
        }
    }
}
