fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "SmaX");
        res.set("FileDescription", "SmaX - Scientific Plotting Tool");
        if let Err(e) = res.compile() {
            panic!("Failed to compile Windows icon resource: {e}");
        }
    }
}
