//! Cookies para contenido que pide iniciar sesion: de un navegador (las lee
//! yt-dlp) o de un archivo cookies.txt que elige el usuario.
use crate::{core::Core, jobs, lang::tr, util};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Valor de la opcion "Archivo cookies.txt" (el resto son navegadores).
pub const FILE: &str = "file";
const BROWSERS: [&str; 7] = ["chrome", "edge", "firefox", "brave", "opera", "vivaldi", "chromium"];
const HEADER: &str = "# Netscape HTTP Cookie File";
const TMP_PREFIX: &str = "liquidcat_cookies_";

/// Argumentos de yt-dlp. Si se usa un archivo, es una copia temporal que se
/// borra al soltar este valor: yt-dlp reescribe el archivo que recibe y el del
/// usuario no se toca. Hay que conservarlo hasta que yt-dlp termine.
#[derive(Default)]
pub struct Cookies {
    pub args: Vec<String>,
    tmp: Option<PathBuf>,
}

impl Drop for Cookies {
    fn drop(&mut self) {
        if let Some(p) = &self.tmp {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `choice` es lo elegido en la interfaz y manda siempre: vacio significa
/// "Ninguna", no "usar el de Ajustes" (si no, elegir Ninguna no tenia efecto).
pub fn prepare(core: &Core, choice: &str) -> Cookies {
    let choice = choice.trim();
    if BROWSERS.contains(&choice) {
        return Cookies { args: vec!["--cookies-from-browser".into(), choice.into()], tmp: None };
    }
    if choice != FILE {
        return Cookies::default();
    }
    let path = core.cfg.lock().unwrap().pref_str("cookies_file");
    match read_file(Path::new(&path)).ok().and_then(|(text, _)| copy_to_temp(&text)) {
        Some(tmp) => Cookies { args: vec!["--cookies".into(), tmp.to_string_lossy().to_string()], tmp: Some(tmp) },
        None => {
            // yt-dlp seguiria sin cookies y sin decir nada: se avisa aqui.
            let msg = tr(&core.lang(), "cookie_file_gone");
            core.log(&format!("[!] {msg}"));
            core.toast(&msg, 2);
            Cookies::default()
        }
    }
}

fn copy_to_temp(text: &str) -> Option<PathBuf> {
    use std::io::Write;
    static N: AtomicU32 = AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!("{TMP_PREFIX}{}_{}.txt", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(&path).ok()?.write_all(text.as_bytes()).ok()?;
    Some(path)
}

/// Copias que quedaron si la app se cerro a la fuerza en mitad de un trabajo.
pub fn clean_leftovers() {
    const DAY: Duration = Duration::from_secs(24 * 3600);
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let old = || e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|d| d > DAY));
        if e.file_name().to_string_lossy().starts_with(TMP_PREFIX) && old() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ====================================================================
//  Archivo cookies.txt
// ====================================================================
#[derive(Debug, PartialEq)]
pub enum FileError {
    Json,
    Invalid,
}

/// Contenido listo para yt-dlp y cuantas cookies trae.
pub fn read_file(path: &Path) -> Result<(String, usize), FileError> {
    parse(&std::fs::read_to_string(path).map_err(|_| FileError::Invalid)?)
}

/// Formato Netscape: 7 campos separados por tabulador. yt-dlp rechaza el
/// archivo si falta la cabecera, asi que se le pone.
fn parse(text: &str) -> Result<(String, usize), FileError> {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with(['[', '{']) {
        return Err(FileError::Json);
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with('#') || l.starts_with("#HttpOnly_"))
        .filter(|l| l.split('\t').count() == 7)
        .collect();
    if lines.is_empty() {
        return Err(FileError::Invalid);
    }
    Ok((format!("{HEADER}\n\n{}\n", lines.join("\n")), lines.len()))
}

// ====================================================================
//  Prueba de un navegador
// ====================================================================
#[derive(Debug, PartialEq)]
pub enum BrowserError {
    /// Chromium en Windows: las cookies estan cifradas para el navegador.
    Encrypted,
    /// El navegador esta abierto y bloquea su archivo de cookies.
    Busy,
    Missing,
    NoYtdlp,
}

/// Pide a yt-dlp que lea de verdad las cookies y devuelve cuantas hay. La
/// direccion es local y no responde: no se conecta a ningun sitio.
pub fn check_browser(core: &Core, browser: &str) -> Result<usize, BrowserError> {
    let ytdlp = core.bins().yt_dlp.ok_or(BrowserError::NoYtdlp)?;
    let mut c = util::cmd(&ytdlp);
    c.args(["--ignore-config", "--simulate", "--proxy", "", "--retries", "0", "--extractor-retries", "0", "--socket-timeout", "1"])
        .args(prepare(core, browser).args.iter())
        .arg("http://127.0.0.1:9/");
    let out = jobs::run_with_timeout(c, Duration::from_secs(45)).map_err(|_| BrowserError::Missing)?;
    read_check(&format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn read_check(out: &str) -> Result<usize, BrowserError> {
    if let Some(e) = read_error(out) {
        return Err(e);
    }
    let n = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("Extracted ")?.split(' ').next()?.parse().ok())
        .unwrap_or(0);
    if n > 0 {
        Ok(n)
    } else if out.contains("could not be decrypted") {
        Err(BrowserError::Encrypted)
    } else {
        Err(BrowserError::Missing)
    }
}

/// Reconoce en un mensaje de yt-dlp que no pudo leer las cookies.
pub fn read_error(msg: &str) -> Option<BrowserError> {
    if msg.contains("decrypt with DPAPI") {
        Some(BrowserError::Encrypted)
    } else if msg.contains("Could not copy") && msg.contains("cookie database") {
        Some(BrowserError::Busy)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = ".example.com\tTRUE\t/\tFALSE\t2000000000\tprueba\tvalor";

    #[test]
    fn archivo_netscape() {
        let (text, n) = parse(&format!("{HEADER}\n# comentario\n\n{LINE}\r\n#HttpOnly_{LINE}\n")).unwrap();
        assert_eq!(n, 2);
        assert_eq!(text, format!("{HEADER}\n\n{LINE}\n#HttpOnly_{LINE}\n"));
        // Sin cabecera y con BOM tambien vale; el valor puede ir vacio.
        assert_eq!(parse(&format!("\u{feff}{LINE}")).unwrap().1, 1);
        assert_eq!(parse(".example.com\tTRUE\t/\tFALSE\t0\tprueba\t").unwrap().1, 1);
    }

    #[test]
    fn archivo_no_valido() {
        assert_eq!(parse("[{\"name\":\"a\"}]"), Err(FileError::Json));
        assert_eq!(parse("hola mundo"), Err(FileError::Invalid));
        assert_eq!(parse(HEADER), Err(FileError::Invalid));
    }

    #[test]
    fn copia_temporal() {
        let (text, _) = parse(LINE).unwrap();
        let tmp = copy_to_temp(&text).unwrap();
        let c = Cookies { args: vec![], tmp: Some(tmp.clone()) };
        assert_eq!(read_file(&tmp).unwrap().1, 1);
        drop(c);
        assert!(!tmp.exists());
    }

    #[test]
    fn respuesta_de_ytdlp() {
        assert_eq!(read_check("Extracting cookies from firefox\nExtracted 108 cookies from firefox\nERROR: x"), Ok(108));
        assert_eq!(read_check("Extracted 0 cookies from edge (50 could not be decrypted)"), Err(BrowserError::Encrypted));
        assert_eq!(read_check("ERROR: Failed to decrypt with DPAPI. See ..."), Err(BrowserError::Encrypted));
        assert_eq!(read_check("ERROR: Could not copy Chrome cookie database. See ..."), Err(BrowserError::Busy));
        assert_eq!(read_check("ERROR: could not find firefox cookies database"), Err(BrowserError::Missing));
    }
}
