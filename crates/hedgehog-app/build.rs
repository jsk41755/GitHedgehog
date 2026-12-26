fn main() {
    println!("cargo:rerun-if-changed=../../assets/icons/app-icon.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/app-icon.ico");
        res.set("ProductName", "GitHedgehog");
        res.set("FileDescription", "GitHedgehog — Native Rust & GPUI Git Client");
        res.set("LegalCopyright", "Copyright © GitHedgehog Team");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon resource: {err}");
        }
    }
}
