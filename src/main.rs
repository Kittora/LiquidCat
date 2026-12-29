#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod cookies;
mod core;
mod accent;
mod deps;
mod gpu;
mod i18n_data;
mod jobs;
mod lang;
mod glass;
mod launcher;
mod output;
mod proc;
mod media;
mod notify;
#[cfg(windows)]
mod render;
mod sound;
mod themes;
mod ui_bridge;
mod util;

slint::include_modules!();

/// Esquinas redondeadas nativas (Windows 11). Evita depender de una ventana
/// transparente: la app se pinta opaca y DWM recorta la silueta, asi que no
/// queda ningun fondo detras de las esquinas. En Windows 10 las llamadas
/// simplemente fallan y la ventana queda cuadrada.
#[cfg(windows)]
fn round_window(app: &App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;

    let slint_handle = app.window().window_handle();
    let Ok(handle) = slint_handle.window_handle() else { return };
    let RawWindowHandle::Win32(w) = handle.as_raw() else { return };
    let hwnd = w.hwnd.get() as *mut std::ffi::c_void;

    // DWMWA_WINDOW_CORNER_PREFERENCE (33) = DWMWCP_ROUND (2)
    let round: i32 = 2;
    // DWMWA_BORDER_COLOR (34) = DWMWA_COLOR_NONE (0xFFFFFFFE)
    let no_border: u32 = 0xFFFF_FFFE;
    // DWMWA_SYSTEMBACKDROP_TYPE (38) = DWMSBT_NONE (1). Con el valor automatico
    // Windows 11 pinta un fondo gris detras de la ventana, que se veia alrededor
    // del lanzador.
    let no_backdrop: i32 = 1;
    unsafe {
        DwmSetWindowAttribute(hwnd, 38, &no_backdrop as *const _ as *const _, std::mem::size_of::<i32>() as u32);
        DwmSetWindowAttribute(hwnd, 33, &round as *const _ as *const _, std::mem::size_of::<i32>() as u32);
        DwmSetWindowAttribute(hwnd, 34, &no_border as *const _ as *const _, std::mem::size_of::<u32>() as u32);
    }
}

fn main() {
    #[cfg(windows)]
    notify::set_process_identity();
    // Renderer: por defecto Slint usa Skia (GPU, con vsync a la tasa del
    // monitor: 60/120/144 Hz). Se cambio desde FemtoVG porque este dejaba las
    // esquinas redondeadas y los bordes con dientes de sierra. Si no hay GPU
    // disponible, cae solo al renderer por software. Ese fallback automatico
    // solo ocurre si NO forzamos el backend a mano.
    // En Windows elige render.rs, que evita OpenGL donde el driver falla.
    // Para forzar software (menos memoria, sin vsync): LIQUIDCAT_SOFTWARE=1
    #[cfg(windows)]
    let render_state = render::select();
    #[cfg(not(windows))]
    if std::env::var_os("SLINT_BACKEND").is_none() && std::env::var_os("LIQUIDCAT_SOFTWARE").is_some() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let app = App::new().expect("no se pudo crear la ventana");
    let core = core::Core::new(app.as_weak());
    if launcher::SUPPORTED && core.cfg.lock().unwrap().pref_bool("launcher", true) {
        launcher::warm_up();
    }
    core::init_models(&app);
    let first_run = core.cfg.lock().unwrap().prefs.get("dl_settings").is_none();
    util::clean_leftovers();
    ui_bridge::load_initial(&core, &app);
    ui_bridge::setup(&core, &app);
    ui_bridge::dev_url(&app);
    ui_bridge::startup_deps(&core, first_run);
    ui_bridge::check_update(&core);
    // La ventana debe existir antes de pedir el HWND a DWM.
    launcher::prepare(&app);
    app.show().expect("no se pudo mostrar la ventana");
    launcher::start(&app, |app| {
        #[cfg(windows)]
        round_window(app);
        themes::refresh_logo(app);
    });
    // La escala real de la pantalla solo se conoce con la ventana creada.
    themes::refresh_logo(&app);
    #[cfg(windows)]
    {
        notify::ensure_shortcut();
        // Con la ventana ya dibujada un rato, este modo de dibujo sirve.
        if let Some(state) = render_state.clone() {
            slint::Timer::single_shot(std::time::Duration::from_secs(3), move || render::confirm(&state));
        }
    }
    app.run().expect("error en el bucle de eventos");
    // Con algo a medias: se corta y se espera a que borre lo que dejo sin
    // terminar (si no, quedaban ffmpeg trabajando solo y un video roto).
    let _ = app.hide();
    jobs::cancel_all(&core);
    let closing = std::time::Instant::now();
    while core.running.load(std::sync::atomic::Ordering::SeqCst) && closing.elapsed().as_secs() < 4 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Cerrada enseguida, pero sin fallar: que no cuente como arranque roto.
    #[cfg(windows)]
    if let Some(state) = render_state {
        render::confirm(&state);
    }
}
