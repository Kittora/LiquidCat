fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    #[cfg(windows)]
    {
        // Incrusta assets/icon.ico en LiquidCat.exe para que Windows lo use
        // en el Explorador y en la barra de tareas.
        let mut res = winresource::WindowsResource::new();
        res.set("FileDescription", "LiquidCat");
        res.set("ProductName", "LiquidCat");
        res.set("OriginalFilename", "LiquidCat.exe");
        res.set("InternalName", "LiquidCat");
        res.set_icon("assets/icon.ico");
        res.compile().unwrap();
        // Las DLL del sistema, solo de System32: si no, Windows prueba antes la
        // carpeta del exe (Descargas) y bastaria un dwmapi.dll falso ahi.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        }
    }
}
