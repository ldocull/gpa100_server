fn main() {
    println!("cargo:rerun-if-changed=wr9r.ico");
    // Embed the icon and version info in the Windows .exe (Explorer, taskbar, Alt-Tab).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("wr9r.ico");
        res.set("ProductName", "GPA100 Server");
        res.set("FileDescription", "GPA100 Server");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed Windows icon: {e}");
        }
    }
}
