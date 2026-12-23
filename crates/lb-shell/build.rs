fn main() {
    #[cfg(target_os = "windows")]
    {
        // Give the .exe its icon and version metadata. Without this, Windows
        // shows a generic icon and "unknown publisher" in the task manager.
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "LightBrowser");
        res.set("FileDescription", "LightBrowser");
        res.set("LegalCopyright", "MPL-2.0");
        if std::path::Path::new("../../assets/icon.ico").exists() {
            res.set_icon("../../assets/icon.ico");
        }
        let _ = res.compile();
    }
}
