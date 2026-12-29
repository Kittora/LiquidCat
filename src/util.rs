//! Utilidades pequenas: procesos ocultos, rutas, formatos de texto.
use std::path::{Path, PathBuf};
use std::process::Command;

pub const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// Crea un `Command` que no abre ventana de consola en Windows.
pub fn cmd<S: AsRef<std::ffi::OsStr>>(prog: S) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(prog);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

pub fn home() -> PathBuf {
    env_dir("USERPROFILE").or_else(|| env_dir("HOME")).unwrap_or_else(|| PathBuf::from("."))
}

pub fn downloads_dir() -> PathBuf {
    home().join("Downloads")
}

/// %APPDATA%\LiquidCat (config.json). Mismo lugar que la version en Python.
pub fn config_dir() -> PathBuf {
    let base = if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(home)
    } else {
        env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
    };
    base.join("LiquidCat")
}

/// %LOCALAPPDATA%\LiquidCat\bin (yt-dlp y ffmpeg descargados por la app).
pub fn bin_dir() -> PathBuf {
    let base = if cfg!(windows) {
        env_dir("LOCALAPPDATA").unwrap_or_else(home)
    } else {
        env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"))
    };
    base.join("LiquidCat").join("bin")
}

pub fn human_size(n: u64) -> String {
    let mut x = n as f64;
    for u in ["B", "KB", "MB", "GB", "TB"] {
        if x < 1024.0 {
            return format!("{:.1} {}", x, u);
        }
        x /= 1024.0;
    }
    format!("{:.1} PB", x)
}

/// Tamano sin espacio ("12.3MB") para la lista de formatos.
pub fn human_size_tight(n: f64) -> String {
    if n <= 0.0 {
        return "?".into();
    }
    let mut x = n;
    for u in ["B", "KB", "MB", "GB"] {
        if x < 1024.0 {
            return format!("{:.1}{}", x, u);
        }
        x /= 1024.0;
    }
    format!("{:.1}TB", x)
}

/// Un enlace normal de internet (nada de rutas, opciones ni otros esquemas).
pub fn is_web_url(u: &str) -> bool {
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| r.contains('.') && !r.starts_with('.')) && !u.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Archivos que la app crea y se pueden abrir con un clic. Cualquier otra cosa
/// que aparezca en el historial (un .exe, un .bat) no se ejecuta.
pub fn is_media_file(p: &Path) -> bool {
    const KNOWN: [&str; 24] = [
        "mp4", "mkv", "webm", "mov", "avi", "flv", "wmv", "m4v", "ts", "3gp", "mpg", "mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "oga", "mka",
        "weba", "ac3", "wma", "gif",
    ];
    p.extension().is_some_and(|e| KNOWN.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// Imagen de internet a memoria. Con limites: un archivo pequeno puede decir
/// que mide 60000x60000 y llenar la memoria al abrirlo.
pub fn decode_image(bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(8192), Some(8192), Some(128 << 20));
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    r.limits(limits);
    r.decode().ok()
}

const TMP_PREFIX: &str = "liquidcat_";

/// Ruta nueva en la carpeta temporal del sistema (no la crea).
pub fn temp_path(kind: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    std::env::temp_dir().join(format!("{TMP_PREFIX}{kind}{}_{t}_{n}", std::process::id()))
}

/// Carpeta que no puede existir ya y que solo ve este usuario (en Linux, /tmp
/// es de todos).
pub fn private_dir(p: &Path) -> std::io::Result<()> {
    #[allow(unused_mut)]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(p)
}

/// Lo que quedo de un cierre forzado en mitad de un trabajo. Va en su hilo: la
/// carpeta temporal puede tener miles de archivos.
pub fn clean_leftovers() {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
    std::thread::spawn(|| {
        for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // "ytreenc_": el nombre que usaban las versiones anteriores.
            if !name.starts_with(TMP_PREFIX) && !name.starts_with("ytreenc_") {
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            if m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|d| d > DAY)) {
                let _ = if m.is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
            }
        }
    });
}

/// Quita lo que Windows no admite en un nombre de archivo.
pub fn safe_name(s: &str, fallback: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if "\\/*?:\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let short: String = cleaned.trim().chars().take(120).collect();
    let name = short.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return fallback.to_string();
    }
    // CON, NUL, COM1... son dispositivos, tambien con extension.
    let base = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let port = base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.ends_with(|c: char| c.is_ascii_digit());
    if port || matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return format!("_{name}");
    }
    name.to_string()
}

pub fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = p.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let parent = p.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut i = 1;
    loop {
        let c = parent.join(format!("{stem} ({i}){ext}"));
        if !c.exists() {
            return c;
        }
        i += 1;
    }
}

pub fn fmt_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

pub fn fmt_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// "2026-08-06 14:30" a partir de segundos Unix, en hora local (sin dependencias de fecha).
pub fn fmt_datetime(ts: f64) -> String {
    let secs = ts as i64 + local_offset_secs();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // algoritmo de Howard Hinnant (civil from days)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, (rem % 3600) / 60)
}

pub fn free_space(folder: &str) -> Option<u64> {
    let mut d = if folder.trim().is_empty() { downloads_dir() } else { PathBuf::from(folder.trim()) };
    while !d.exists() {
        if !d.pop() {
            return None;
        }
    }
    fs2::available_space(&d).ok()
}

/// Desfase de la zona horaria local respecto a UTC, en segundos.
pub fn local_offset_secs() -> i64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        unsafe {
            let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
            let id = GetTimeZoneInformation(&mut tz);
            let mut bias = tz.Bias as i64;
            if id == 2 {
                bias += tz.DaylightBias as i64;
            } else if id == 1 {
                bias += tz.StandardBias as i64;
            }
            -bias * 60
        }
    }
    #[cfg(not(windows))]
    {
        static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
        *OFF.get_or_init(|| {
            cmd("date")
                .arg("+%z")
                .output()
                .ok()
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if s.len() != 5 {
                        return None;
                    }
                    let sign = if s.starts_with('-') { -1 } else { 1 };
                    let h: i64 = s.get(1..3)?.parse().ok()?;
                    let m: i64 = s.get(3..5)?.parse().ok()?;
                    Some(sign * (h * 3600 + m * 60))
                })
                .unwrap_or(0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(safe_name("a/b:c?", "x"), "a_b_c_");
        assert_eq!(safe_name(" ... ", "x"), "x");
        assert_eq!(safe_name("con", "x"), "_con");
        assert_eq!(safe_name("LPT1.txt", "x"), "_LPT1.txt");
        assert_eq!(safe_name("Concierto", "x"), "Concierto");
        // al cortar no puede quedar un espacio o un punto al final
        assert_eq!(safe_name(&format!("{} bcd", "a".repeat(119)), "x"), "a".repeat(119));
        assert_eq!(safe_name("..\\..\\evil", "x"), ".._.._evil");
    }

    #[test]
    fn links() {
        assert!(is_web_url("https://youtu.be/abc"));
        for bad in ["--exec=calc", "file:///c:/a.b", "javascript:a.b", "https://", "https://a b.c", "httpx://a.b", "\\\\host\\a.b"] {
            assert!(!is_web_url(bad), "{bad}");
        }
        assert!(is_media_file(Path::new("C:/a/video.MP4")));
        assert!(!is_media_file(Path::new("C:/a/video.mp4.exe")));
    }

    #[test]
    fn huge_images_are_refused() {
        // PNG de 60000x60000 con una cabecera valida y nada mas
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend([0, 0, 0xEA, 0x60, 0, 0, 0xEA, 0x60, 8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(decode_image(&b).is_none());
    }
}
