//! Con que se dibuja la interfaz en Windows: OpenGL, Direct3D 12 o software.
//!
//! OpenGL es lo normal, pero el driver de Intel (visto en una UHD Graphics)
//! corrompe la memoria al compilar los shaders y la app se cierra antes de
//! mostrar la ventana. Ahi se usa Direct3D 12, que tambien va por la GPU.
//!
//! Un fallo asi mata el proceso y no se puede capturar. Por eso cada arranque
//! deja una marca que se borra cuando la ventana ya funciona: si al abrir la
//! marca sigue ahi, el intento anterior murio y se prueba el siguiente modo.
use crate::{gpu, util};
use std::path::PathBuf;

const MODES: [&str; 3] = ["opengl", "d3d", "software"];

fn marker() -> PathBuf {
    util::bin_dir().with_file_name("render.txt")
}

/// La marca solo vale para esta version de la app y esta GPU: al actualizar o
/// al cambiar de pantalla/driver se vuelve a empezar por el modo normal.
fn key(gpu: &gpu::Display) -> String {
    format!("{} {:04x}:{:04x} {}", env!("CARGO_PKG_VERSION"), gpu.vendor, gpu.device, gpu.driver)
}

/// Modo para este arranque segun la marca que dejo el anterior.
fn choose(default: usize, key: &str, marker: &str) -> usize {
    let mut l = marker.lines();
    if l.next() != Some(key) {
        return default;
    }
    let Some(last) = l.next().and_then(|m| MODES.iter().position(|x| *x == m)) else { return default };
    if l.next() == Some("ok") { last } else { (last + 1).min(MODES.len() - 1) }
}

/// Elige el modo y lo activa. Hay que llamarla antes de crear la ventana.
/// Devuelve lo que hay que guardar con `confirm` cuando la ventana funcione.
pub fn select() -> Option<String> {
    // SLINT_BACKEND y LIQUIDCAT_SOFTWARE mandan: ahi no hay nada que elegir.
    if std::env::var_os("SLINT_BACKEND").is_some() {
        return None;
    }
    if std::env::var_os("LIQUIDCAT_SOFTWARE").is_some() {
        use_software();
        return None;
    }
    let display = gpu::primary_display();
    let key = key(&display);
    let default = if display.vendor == gpu::INTEL { 1 } else { 0 };
    let mode = MODES[choose(default, &key, &std::fs::read_to_string(marker()).unwrap_or_default())];
    match mode {
        "d3d" => {
            if slint::BackendSelector::new().backend_name("winit".into()).require_d3d().select().is_err() {
                use_software();
            }
        }
        "software" => use_software(),
        _ => {} // Skia con OpenGL, lo que Slint usa por defecto.
    }
    let state = format!("{key}\n{mode}\n");
    let path = marker();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, &state);
    Some(state)
}

fn use_software() {
    std::env::set_var("SLINT_BACKEND", "winit-software");
}

/// La ventana ya se ve: este modo sirve.
pub fn confirm(state: &str) {
    let _ = std::fs::write(marker(), format!("{state}ok\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eleccion_de_modo() {
        let k = "0.4.7 8086:3e9b 1";
        assert_eq!(choose(0, k, ""), 0);
        assert_eq!(choose(1, k, ""), 1);
        // El arranque anterior murio: siguiente modo, sin pasar de software.
        assert_eq!(choose(0, k, &format!("{k}\nopengl\n")), 1);
        assert_eq!(choose(1, k, &format!("{k}\nd3d\n")), 2);
        assert_eq!(choose(1, k, &format!("{k}\nsoftware\n")), 2);
        // El que funciono se mantiene.
        assert_eq!(choose(0, k, &format!("{k}\nd3d\nok\n")), 1);
        // Otra version, GPU o driver: se empieza de nuevo.
        assert_eq!(choose(0, k, "0.4.6 8086:3e9b 1\nd3d\n"), 0);
    }
}
