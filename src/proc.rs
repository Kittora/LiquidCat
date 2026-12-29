//! Procesos externos (yt-dlp y ffmpeg): siempre con limite de tiempo o
//! cancelables, y sin dejar hijos sueltos al terminar.
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Un proceso con todos sus hijos. Al soltarlo se cierra lo que quede vivo.
///
/// En Windows es un "job": el sistema mata el arbol entero, tambien si la app
/// se cierra de golpe. Antes se lanzaba `taskkill`, que Windows busca primero
/// junto a LiquidCat.exe: en Descargas, cualquiera podia dejar uno falso.
pub struct Tree {
    pub child: Child,
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

impl Tree {
    pub fn spawn(c: &mut Command) -> std::io::Result<Tree> {
        // Grupo propio, para poder matar tambien a los hijos.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(c, 0);
        let child = c.spawn()?;
        #[cfg(windows)]
        let job = job_for(&child);
        Ok(Tree {
            child,
            #[cfg(windows)]
            job,
        })
    }

    pub fn kill(&mut self) {
        #[cfg(windows)]
        if !self.job.is_null() {
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1) };
        }
        #[cfg(unix)]
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", self.child.id())]).status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.kill();
        }
        #[cfg(windows)]
        if !self.job.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
        }
    }
}

#[cfg(windows)]
fn job_for(child: &Child) -> windows_sys::Win32::Foundation::HANDLE {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if !job.is_null() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&info) as u32;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size);
            AssignProcessToJobObject(job, child.as_raw_handle() as _);
        }
        job
    }
}

#[derive(Debug)]
pub struct Output {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Espera a que termine y devuelve lo que escribio. Error "timeout" si tarda
/// mas de `limit` y "cancelled" si se activa `cancel`.
pub fn run(mut c: Command, limit: Duration, cancel: Option<&AtomicBool>) -> Result<Output, String> {
    fn read(r: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut v);
            }
            v
        })
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut tree = Tree::spawn(&mut c).map_err(|e| e.to_string())?;
    let (out, err) = (read(tree.child.stdout.take()), read(tree.child.stderr.take()));
    let start = Instant::now();
    let ok = loop {
        if let Some(s) = tree.child.try_wait().map_err(|e| e.to_string())? {
            break s.success();
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            tree.kill();
            return Err("cancelled".into());
        }
        if start.elapsed() > limit {
            tree.kill();
            return Err("timeout".into());
        }
        // Los comandos cortos se notan al instante; los largos no gastan CPU.
        std::thread::sleep(Duration::from_millis(if start.elapsed().as_millis() < 300 { 5 } else { 40 }));
    };
    // Un hijo que siga vivo tendria las tuberias abiertas y esto no acabaria.
    drop(tree);
    Ok(Output { ok, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Un cmd que lanza un ping de 30 s y espera por el.
    fn slow() -> Command {
        let mut c = crate::util::cmd("C:\\Windows\\System32\\cmd.exe");
        c.args(["/c", "ping -n 30 127.0.0.1"]);
        c
    }

    #[test]
    fn stops_with_all_its_children() {
        // Si el ping siguiera vivo, `run` no volveria: conserva la tuberia.
        let t = Instant::now();
        assert_eq!(run(slow(), Duration::from_millis(400), None).unwrap_err(), "timeout");
        assert_eq!(run(slow(), Duration::from_secs(20), Some(&AtomicBool::new(true))).unwrap_err(), "cancelled");
        assert!(t.elapsed() < Duration::from_secs(5));

        let mut c = slow();
        c.stdout(Stdio::piped());
        let mut tree = Tree::spawn(&mut c).unwrap();
        let mut pipe = tree.child.stdout.take().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        drop(tree);
        let _ = pipe.read_to_end(&mut Vec::new());
        assert!(t.elapsed() < Duration::from_secs(8));
    }
}
