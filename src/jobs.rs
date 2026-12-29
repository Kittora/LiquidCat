//! Trabajos: consulta de formatos, descarga + reencode, archivos locales y cola.
//! Port de la logica de app.py (clase Api).
use crate::cookies;
use crate::core::{Core, Job};
use crate::lang::{tr, trf};
use crate::media;
use crate::proc;
use crate::output::{self, VideoOut};
use crate::util;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ====================================================================
//  Datos de entrada
// ====================================================================
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
pub struct Payload {
    pub url: String,
    pub mode: String, // video | audio
    pub direct: bool,
    pub lang: String,
    pub quality: String,
    pub video_id: Option<String>,
    pub audio_id: Option<String>,
    pub audio_codec: String,
    pub audio_bitrate: String,
    pub audio_norm: bool,
    pub out_dir: Option<String>,
    pub vendor: String,
    #[serde(default)]
    pub video: VideoOut,
    pub cq: i32,
    pub trim_start: String,
    pub trim_end: String,
    pub subs: bool,
    pub subs_embed: bool,
    pub embed_thumb: bool,
    pub embed_meta: bool,
    pub cookies_browser: String,
    pub meta_title: String,
    pub meta_artist: String,
    pub meta_description: String,
    pub meta_date: String,
    pub meta_url: String,
    pub thumb_url: String,
    pub q_title: String,
    /// Entrada de una playlist: se espera un poco antes de descargarla para no
    /// disparar el limite de peticiones del sitio.
    #[serde(default)]
    pub playlist: bool,
    /// Lo que ya contesto yt-dlp sobre este enlace.
    #[serde(skip)]
    pub info: Option<Arc<Info>>,
}

/// Respuesta completa de yt-dlp a una consulta. Con ella la descarga empieza al
/// momento, sin volver a leer la pagina (varios segundos cada vez).
#[derive(Debug)]
pub struct Info {
    json: Vec<u8>,
    at: Instant,
}

#[derive(Clone, Default)]
pub struct LocalPayload {
    pub input: String,
    pub out_dir: String,
    pub mode: String, // video | audio | gif
    pub audio_codec: String,
    pub audio_norm: bool,
    pub vendor: String,
    pub video: VideoOut,
    pub cq: i32,
    pub trim_start: String,
    pub trim_end: String,
    pub gif_fps: String,
    pub gif_width: String,
}

/// Lo que ejecuta un trabajo de la cola. Todo pasa por la misma cola (un solo
/// hilo), porque los trabajos comparten la cancelacion, el progreso y la
/// ultima salida de `Core`.
#[derive(Clone)]
pub enum Task {
    Download(Box<Payload>),
    Local(Box<LocalPayload>),
}

/// Datos de un formato para elegirlo segun la calidad rapida.
#[derive(Clone, Default)]
pub struct FmtInfo {
    pub codec: String,
    pub height: i64,
    pub ext: String,
    pub fps: i64,
    pub size: f64,
}

pub struct FormatsResult {
    pub title: String,
    pub video: Vec<(String, String)>,
    pub audio: Vec<(String, String)>,
    pub video_info: Vec<FmtInfo>,
    pub audio_info: Vec<FmtInfo>,
    pub chips: Vec<String>,
    pub duration: f64,
    pub description: String,
    pub thumbnail: String,
    pub uploader: String,
    pub upload_date: String,
    pub webpage_url: String,
    pub info: Option<Arc<Info>>,
}

// ====================================================================
//  Consulta de formatos
// ====================================================================
/// El enlace va siempre detras de "--": si no, un texto que empiece por "-" se
/// leeria como una opcion de yt-dlp, y las hay que ejecutan programas (--exec).
pub fn fetch_formats(core: &Core, url: &str, cookies: &str, cancel: Option<&AtomicBool>) -> Result<FormatsResult, String> {
    let lang = core.lang();
    let ytdlp = core.bins().yt_dlp.ok_or_else(|| tr(&lang, "no_ytdlp"))?;
    let cookies = cookies::prepare(core, cookies);
    let mut c = util::cmd(&ytdlp);
    c.args(["-J", "--no-warnings", "--no-playlist"]).args(&cookies.args).args(["--", url]);
    let out = proc::run(c, Duration::from_secs(90), cancel).map_err(|e| if e == "timeout" { tr(&lang, "timeout") } else { e })?;
    if !out.ok {
        let err = String::from_utf8_lossy(&out.stderr).trim().chars().take(500).collect::<String>();
        return Err(if err.is_empty() { tr(&lang, "ytdlp_failed") } else { err });
    }
    let data: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let mut video_info = Vec::new();
    let mut audio_info = Vec::new();
    for f in data.get("formats").and_then(Value::as_array).into_iter().flatten() {
        let vcodec = f.get("vcodec").and_then(Value::as_str).unwrap_or("none");
        let acodec = f.get("acodec").and_then(Value::as_str).unwrap_or("none");
        let fid = f.get("format_id").and_then(Value::as_str).unwrap_or("?").to_string();
        let ext = f.get("ext").and_then(Value::as_str).unwrap_or("?");
        let size = f.get("filesize").and_then(Value::as_f64).or_else(|| f.get("filesize_approx").and_then(Value::as_f64)).unwrap_or(0.0);
        let size_txt = util::human_size_tight(size);
        if vcodec != "none" {
            let res = f
                .get("format_note")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}p", f.get("height").and_then(Value::as_i64).map(|h| h.to_string()).unwrap_or("?".into())));
            // YouTube ya pone los fps en el nombre ("2160p60"): solo se anaden si faltan.
            let fps = f
                .get("fps")
                .and_then(Value::as_f64)
                .filter(|v| *v > 30.0)
                .map(|v| format!("{}", v as i64))
                .filter(|f| !res.ends_with(f.as_str()))
                .unwrap_or_default();
            // Corto para que quepa en media columna: "1080p60 · H.264 · 12.3MB · mp4"
            let label = format!("{res}{fps} · {} · {size_txt} · {ext}", codec_name(vcodec));
            video.push((fid.clone(), label));
            video_info.push(FmtInfo {
                codec: vcodec.to_string(),
                height: f.get("height").and_then(Value::as_i64).unwrap_or(0),
                ext: ext.to_string(),
                fps: f.get("fps").and_then(Value::as_f64).unwrap_or(0.0).round() as i64,
                size,
            });
        }
        if acodec != "none" && vcodec == "none" {
            let abr = f.get("abr").and_then(Value::as_f64).map(|v| format!(" {}k", v as i64)).unwrap_or_default();
            let label = format!("{}{abr} · {size_txt} · {ext}", codec_name(acodec));
            audio.push((fid, label));
            audio_info.push(FmtInfo { codec: acodec.to_string(), height: 0, ext: ext.to_string(), fps: 0, size });
        }
    }
    video.reverse();
    audio.reverse();
    video_info.reverse();
    audio_info.reverse();

    let s = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let uploader = if !s("uploader").is_empty() { s("uploader") } else { s("channel") };
    let webpage_url = if !s("webpage_url").is_empty() { s("webpage_url") } else if !s("original_url").is_empty() { s("original_url") } else { url.to_string() };
    let label = |k: &str| crate::lang::ui(&lang, k);
    let mut chips = Vec::new();
    if !uploader.is_empty() {
        chips.push(format!("{}{}", label("chips_uploader"), uploader));
    }
    if let Some(d) = data.get("duration").and_then(Value::as_f64) {
        chips.push(format!("{}{}", label("chips_duration"), util::fmt_duration(d)));
    }
    if let Some(v) = data.get("view_count").and_then(Value::as_u64).filter(|v| *v > 0) {
        chips.push(format!("{}{}", label("chips_views"), util::fmt_count(v)));
    }
    let ud = s("upload_date");
    if ud.len() == 8 && ud.chars().all(|c| c.is_ascii_digit()) {
        chips.push(format!("{}{}/{}/{}", label("chips_date"), &ud[6..8], &ud[4..6], &ud[0..4]));
    }
    if let Some(v) = data.get("like_count").and_then(Value::as_u64).filter(|v| *v > 0) {
        chips.push(format!("{}{}", label("chips_like"), util::fmt_count(v)));
    }
    Ok(FormatsResult {
        title: s("title"),
        video,
        audio,
        video_info,
        audio_info,
        chips,
        duration: data.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
        description: s("description"),
        thumbnail: s("thumbnail"),
        uploader,
        upload_date: ud,
        webpage_url,
        // Sin formatos propios es una lista de varios videos: esa no sirve.
        info: data.get("formats").is_some().then(|| Arc::new(Info { json: out.stdout, at: Instant::now() })),
    })
}

/// Nombre corto y conocido de un codec de yt-dlp ("avc1.640028" -> "H.264").
pub fn codec_name(c: &str) -> String {
    let l = c.to_lowercase();
    let name = if l.starts_with("avc") || l.starts_with("h264") {
        "H.264"
    } else if l.starts_with("hev") || l.starts_with("hvc") || l.starts_with("h265") {
        "HEVC"
    } else if l.starts_with("av01") || l == "av1" {
        "AV1"
    } else if l.starts_with("vp09") || l.starts_with("vp9") {
        "VP9"
    } else if l.starts_with("vp8") {
        "VP8"
    } else if l.starts_with("mp4a") || l == "aac" {
        "AAC"
    } else if l.starts_with("opus") {
        "Opus"
    } else if l.starts_with("vorbis") {
        "Vorbis"
    } else if l.starts_with("mp3") {
        "MP3"
    } else if l.starts_with("flac") {
        "FLAC"
    } else {
        return c.split('.').next().unwrap_or(c).to_string();
    };
    name.to_string()
}

/// Indices (video, audio) que corresponden a la calidad rapida elegida, sobre
/// listas ordenadas de mejor a peor. "" = manual: el mejor de cada lista.
pub fn pick_for_quality(quality: &str, video: &[FmtInfo], audio: &[FmtInfo]) -> (usize, usize) {
    let q = quality.trim();
    if q == "h264" {
        let v = video
            .iter()
            .position(|f| f.codec.starts_with("avc1") && f.ext == "mp4")
            .or_else(|| video.iter().position(|f| f.codec.starts_with("avc1")))
            .unwrap_or(0);
        let a = audio
            .iter()
            .position(|f| f.codec.starts_with("mp4a"))
            .or_else(|| audio.iter().position(|f| f.ext == "m4a"))
            .unwrap_or(0);
        return (v, a);
    }
    if let Ok(h) = q.parse::<i64>() {
        let v = video.iter().position(|f| f.height > 0 && f.height <= h).unwrap_or(0);
        return (v, 0);
    }
    (0, 0)
}

pub fn enqueue_playlist(core: &Arc<Core>, url: &str, base: &Payload) -> Result<(usize, String), String> {
    let ytdlp = core.bins().yt_dlp.ok_or_else(|| tr(&core.lang(), "no_ytdlp"))?;
    let cookies = cookies::prepare(core, &base.cookies_browser);
    let mut c = util::cmd(&ytdlp);
    c.args(["--flat-playlist", "-J", "--no-warnings"]).args(&cookies.args).args(["--", url]);
    let out = proc::run(c, Duration::from_secs(120), None)?;
    let data: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for e in data.get("entries").and_then(Value::as_array).into_iter().flatten() {
        let vid = e.get("id").and_then(Value::as_str);
        let mut vurl = e.get("url").and_then(Value::as_str).map(str::to_string);
        if vurl.is_none() {
            vurl = vid.map(|v| format!("https://www.youtube.com/watch?v={v}"));
        }
        let Some(mut vurl) = vurl else { continue };
        if !util::is_web_url(&vurl) {
            match vid {
                Some(v) => vurl = format!("https://www.youtube.com/watch?v={v}"),
                None => continue,
            }
        }
        let mut p = base.clone();
        p.url = vurl.clone();
        p.q_title = e.get("title").and_then(Value::as_str).map(str::to_string).unwrap_or(vurl);
        p.video_id = None;
        p.audio_id = None;
        p.meta_title = e.get("title").and_then(Value::as_str).unwrap_or("").to_string();
        p.meta_artist = e.get("uploader").or_else(|| e.get("channel")).and_then(Value::as_str).unwrap_or("").to_string();
        p.meta_description = String::new();
        p.meta_date = e.get("upload_date").and_then(Value::as_str).unwrap_or("").to_string();
        // La URL vacía hace que download_worker consulte los metadatos completos
        // de esta entrada antes de descargarla.
        p.meta_url = String::new();
        p.thumb_url = e.get("thumbnail").and_then(Value::as_str).unwrap_or("").to_string();
        p.playlist = true;
        p.info = None;
        found.push(p);
    }
    let count = found.len();
    enqueue_all(core, found);
    Ok((count, data.get("title").and_then(Value::as_str).unwrap_or("").to_string()))
}

// ====================================================================
//  Cola
// ====================================================================
pub fn enqueue(core: &Arc<Core>, payload: Payload) {
    enqueue_all(core, vec![payload]);
}

pub fn enqueue_all(core: &Arc<Core>, payloads: Vec<Payload>) {
    let named = payloads.into_iter().map(|p| {
        let title = if !p.q_title.is_empty() { p.q_title.clone() } else { p.url.clone() };
        (title, Task::Download(Box::new(p)))
    });
    enqueue_tasks(core, named.collect());
}

pub fn enqueue_local(core: &Arc<Core>, payloads: Vec<LocalPayload>) {
    let named = payloads.into_iter().map(|p| {
        let title = Path::new(&p.input).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.input.clone());
        (title, Task::Local(Box::new(p)))
    });
    enqueue_tasks(core, named.collect());
}

/// Resumen de un trabajo para la lista: (detalle, tipo, miniatura). Tipo: 0 solo
/// descarga, 1 descarga y conversion, 2 archivo local.
pub fn describe(task: &Task) -> (String, i32, String) {
    match task {
        Task::Download(p) => {
            let mut parts = Vec::new();
            if p.mode == "audio" {
                parts.push(if p.direct { "Audio".to_string() } else { p.audio_codec.to_uppercase() });
            } else {
                match p.quality.as_str() {
                    _ if !p.direct && p.video.height.is_some() => parts.push(format!("{}p", p.video.height.unwrap_or(0))),
                    "" => {}
                    "2160" => parts.push("4K".into()),
                    "h264" => parts.push("H.264 + AAC".into()),
                    q => parts.push(format!("{q}p")),
                }
                if !p.direct {
                    parts.push(p.video.label());
                }
            }
            (parts.join(", "), if p.direct { 0 } else { 1 }, p.thumb_url.clone())
        }
        Task::Local(p) => {
            let d = match p.mode.as_str() { "audio" => p.audio_codec.to_uppercase(), "gif" => "GIF".into(), _ => p.video.label() };
            (d, 2, String::new())
        }
    }
}

/// Todos de una vez: la lista se vuelve a dibujar una sola, aunque sea una
/// playlist de cientos de videos.
fn enqueue_tasks(core: &Arc<Core>, tasks: Vec<(String, Task)>) {
    {
        let mut q = core.queue.lock().unwrap();
        q.cancelled = false; // un trabajo nuevo reactiva la cola
        for (title, task) in tasks {
            q.seq += 1;
            let id = q.seq;
            q.jobs.push(Job { id, title, status: 0, output: String::new(), note: String::new(), task });
        }
    }
    core.emit_queue();
    ensure_worker(core);
}

fn ensure_worker(core: &Arc<Core>) {
    {
        let mut q = core.queue.lock().unwrap();
        if q.worker_alive {
            return;
        }
        q.worker_alive = true;
    }
    let core = core.clone();
    std::thread::spawn(move || queue_run(core));
}

fn queue_run(core: Arc<Core>) {
    loop {
        let job = {
            let mut q = core.queue.lock().unwrap();
            let next = if q.cancelled { None } else { q.jobs.iter().position(|j| j.status == 0) };
            let Some(i) = next else {
                // Con el cerrojo tomado: si justo ahora llega otro trabajo, su
                // hilo empieza despues de esto y no se le pisa el estado.
                q.current = None;
                q.worker_alive = false;
                core.running.store(false, Ordering::SeqCst);
                core.ui(|a| {
                    use slint::ComponentHandle;
                    a.global::<crate::S>().set_busy(false);
                });
                break;
            };
            q.jobs[i].status = 1;
            let job = q.jobs[i].clone();
            q.current = Some(job.id);
            core.cancel.store(false, Ordering::SeqCst);
            core.running.store(true, Ordering::SeqCst);
            job
        };
        core.emit_queue();
        core.log(&format!("[>] {}", job.title));
        {
            let title = job.title.clone();
            core.ui(move |a| {
                use slint::ComponentHandle;
                let s = a.global::<crate::S>();
                s.set_current_title(title.as_str().into());
                s.set_current_state(1);
                s.set_progress(0.0);
                s.set_stage(0);
                s.set_progress_label(Default::default());
            });
        }
        core.ui(|a| {
            use slint::ComponentHandle;
            let s = a.global::<crate::S>();
            s.set_busy(true);
            s.set_can_open_folder(false);
        });
        match &job.task {
            Task::Download(p) => download_worker(&core, p),
            Task::Local(p) => local_worker(&core, p),
        }
    }
    core.emit_queue();
}

/// Detiene solo el trabajo en curso; la cola sigue con el siguiente.
pub fn cancel_current(core: &Arc<Core>) {
    core.cancel.store(true, Ordering::SeqCst);
}

pub fn cancel_all(core: &Arc<Core>) {
    {
        let mut q = core.queue.lock().unwrap();
        core.cancel.store(true, Ordering::SeqCst);
        q.cancelled = true;
        q.jobs.retain(|j| j.status == 1);
    }
    core.emit_queue();
}

// ====================================================================
//  Registro amigable de lineas de yt-dlp / ffmpeg
// ====================================================================
fn friendly_log(lang: &str, raw: &str) -> Option<String> {
    let line = raw.trim();
    if line.is_empty() {
        return None;
    }
    const NOISE: &[&str] = &[
        "ffmpeg version", "built with", "configuration:", "libavutil", "libavcodec", "libavformat", "libavdevice", "libavfilter",
        "libswscale", "libswresample", "Metadata:", "major_brand", "minor_version", "compatible_brands", "creation_time",
        "handler_name", "timebase", "start_time", "Duration:", "Stream #", "Input #", "Output #", "Press [q]", "trailing",
        "frame=", "fps=", "speed=", "bitrate=", "total_size", "out_time", "progress=", "size=", "dup_frames", "drop_frames",
        "stream_", "chapter", "encoder:", "vendor_id", "isom",
    ];
    if NOISE.iter().any(|p| line.starts_with(p)) {
        return None;
    }
    let low = line.to_lowercase();
    const NOISE_LOW: &[&str] = &[
        "libx264", "libx265", "libsvtav1", "libaom", "libvpx", "aac @", "mp3 @", "flac @", "opus @", "mov,mp4", "matroska",
        "webm @", "flv @", "video:", "audio:", "exact 2 pass", "lookahead", "x264 [info]", "avc1", "h264", "hevc", "vp9", "av1",
    ];
    if NOISE_LOW.iter().any(|p| low.starts_with(p)) {
        return None;
    }
    if line.starts_with("[download]") {
        return None; // el progreso se muestra en la barra; el resto es ruido
    }
    if line.starts_with("[youtube]") || line.starts_with("[generic]") || line.starts_with("[Extractor]") {
        if line.contains("Extracting URL") {
            return Some(format!("[i] {}", tr(lang, "friendly_fetching")));
        }
        return None;
    }
    if line.contains("[Merger]") {
        return Some(format!("[i] {}", tr(lang, "friendly_merging")));
    }
    if line.contains("[ExtractAudio]") {
        return Some(format!("[i] {}", tr(lang, "friendly_audio_extract")));
    }
    if line.starts_with("[info]") {
        return None;
    }
    if line.contains("100%") && line.contains("of") {
        return Some(format!("[OK] {}", tr(lang, "friendly_downloaded")));
    }
    if line.starts_with("ERROR") {
        if crate::ui_bridge::is_bot_check(line) {
            return Some(format!("[!] {}", tr(lang, "bot_check")));
        }
        if cookies::read_error(line).is_some() {
            return Some(format!("[!] {}", tr(lang, "cookie_unreadable")));
        }
        return Some(format!("[!] {line}"));
    }
    if line.chars().count() > 200 {
        return None;
    }
    Some(line.to_string())
}

/// Busca "NN.N%" en una linea de yt-dlp.
fn parse_percent(line: &str) -> Option<f64> {
    let idx = line.find('%')?;
    let head = &line[..idx];
    let start = head.rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map(|i| i + 1).unwrap_or(0);
    head[start..].parse::<f64>().ok().map(|v| v.clamp(0.0, 100.0))
}

/// `labels`: que se esta bajando en cada archivo, por orden.
fn run_ytdlp(core: &Core, cmd: Command, labels: &[String]) -> i32 {
    core.stage(0);
    let lang = core.lang();
    let mut last: Option<Instant> = None;
    let mut files = 0;
    let rc = media::run_streaming(cmd, &core.cancel, |line| {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if line.starts_with("[download] Destination:") {
            files += 1;
        }
        let label = &labels[(files.max(1) - 1).min(labels.len() - 1)];
        if line.starts_with("[download]") {
            if let Some(p) = parse_percent(line) {
                if last.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) || p >= 100.0 {
                    core.progress(Some((p / 100.0) as f32), Some(format!("{label}: {p:.1}%")));
                    last = Some(Instant::now());
                }
                return;
            }
        }
        if line.chars().count() < 300 {
            if let Some(f) = friendly_log(&lang, line) {
                core.log(&f);
            }
        }
    });
    if rc == -1 {
        core.log(&trf(&lang, "cancelled", &[("phase", &labels[0])]));
    }
    rc
}

/// Reencode de video con respaldo en CPU: si el encoder de la GPU falla (la
/// GPU no admite ese codec, p. ej. AV1 en NVENC antiguas, o no hay driver),
/// se repite el mismo trabajo con el encoder por software. `build` arma la
/// linea de ffmpeg a partir de los argumentos del encoder.
#[allow(clippy::too_many_arguments)]
fn encode_video(
    core: &Core,
    ffmpeg: &Path,
    vendor: &str,
    video: &VideoOut,
    cq: i32,
    src_fps: Option<&str>,
    duration: Option<f64>,
    label: &str,
    build: impl Fn(Vec<String>) -> Vec<String>,
) -> i32 {
    // Los codecs de edicion no tienen version por GPU.
    let vendor = if video.pro() { "cpu" } else { vendor };
    let duration = duration.map(|d| d / video.rate());
    let args = build(video.video_args(ffmpeg, vendor, cq, src_fps));
    let rc = run_ffmpeg(core, ffmpeg_cmd(ffmpeg, &args), duration, label);
    if rc == 0 || rc == -1 || vendor == "cpu" || core.cancel.load(Ordering::SeqCst) {
        return rc;
    }
    let gpu = match vendor {
        "nvidia" => "NVIDIA",
        "amd" => "AMD",
        "intel" => "Intel",
        "apple" => "Apple",
        other => other,
    };
    core.log(&trf(&core.lang(), "gpu_fallback", &[("gpu", gpu)]));
    core.progress(Some(0.0), Some(label.to_string()));
    let args = build(video.video_args(ffmpeg, "cpu", cq, src_fps));
    run_ffmpeg(core, ffmpeg_cmd(ffmpeg, &args), duration, label)
}

fn run_ffmpeg(core: &Core, cmd: Command, duration: Option<f64>, label: &str) -> i32 {
    core.stage(1);
    let lang = core.lang();
    let mut duration = duration;
    let mut last: Option<Instant> = None;
    let rc = media::run_streaming(cmd, &core.cancel, |line| {
        let line = line.trim();
        if duration.is_none() && line.starts_with("Duration:") {
            if let Some(rest) = line.strip_prefix("Duration:") {
                let t = rest.trim().split(',').next().unwrap_or("");
                let p: Vec<&str> = t.split(':').collect();
                if p.len() == 3 {
                    if let (Ok(h), Ok(m), Ok(s)) = (p[0].parse::<f64>(), p[1].parse::<f64>(), p[2].parse::<f64>()) {
                        duration = Some(h * 3600.0 + m * 60.0 + s);
                    }
                }
            }
        }
        if let Some(v) = line.strip_prefix("out_time_ms=").or_else(|| line.strip_prefix("out_time_us=")) {
            if let (Ok(us), Some(d)) = (v.parse::<f64>(), duration) {
                if d > 0.0 && last.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) {
                    let pct = (us / 1_000_000.0 / d * 100.0).clamp(0.0, 100.0);
                    core.progress(Some((pct / 100.0) as f32), Some(format!("{label}: {pct:.1}%")));
                    last = Some(Instant::now());
                }
            }
            return;
        }
        const SKIP: &[&str] = &["out_time", "total_size", "progress=", "speed=", "fps=", "frame=", "bitrate=", "stream_", "dup_frames", "drop_frames"];
        if line.is_empty() || SKIP.iter().any(|p| line.starts_with(p)) {
            return;
        }
        if line.chars().count() < 300 {
            if let Some(f) = friendly_log(&lang, line) {
                core.log(&f);
            }
        }
    });
    if rc == -1 {
        core.log(&trf(&lang, "cancelled", &[("phase", label)]));
    }
    rc
}

// ====================================================================
//  Auxiliares de argumentos
// ====================================================================
/// Recorte pedido en segundos: (inicio, fin opcional). None si no hay recorte.
/// Un tiempo que no se entiende, o un final anterior al inicio, no cuenta (la
/// interfaz lo muestra igual).
fn trim_window(start: &str, end: &str) -> Option<(f64, Option<f64>)> {
    let s = parse_secs(start).unwrap_or(0.0);
    let e = parse_secs(end).filter(|e| *e > s);
    (s > 0.0 || e.is_some()).then_some((s, e))
}

/// Recorte como opciones de ENTRADA (van antes de cada `-i`). Con `-ss` de
/// entrada, un `-to` de salida se mide desde el inicio del recorte y acaba
/// funcionando como una duracion; como opcion de entrada es una posicion absoluta.
fn trim_in(window: Option<(f64, Option<f64>)>) -> Vec<String> {
    let Some((start, end)) = window else { return vec![] };
    let mut a = vec!["-ss".to_string(), format!("{start:.3}")];
    if let Some(e) = end {
        a.extend(["-to".to_string(), format!("{e:.3}")]);
    }
    a
}

/// Lo que dura un archivo de `total` segundos despues del recorte.
fn trimmed(total: Option<f64>, window: Option<(f64, Option<f64>)>) -> Option<f64> {
    let Some((start, end)) = window else { return total };
    let end = match (total, end) {
        (Some(t), Some(e)) => t.min(e),
        (t, e) => t.or(e)?,
    };
    Some((end - start).max(0.0))
}

/// Archivo de salida a medio hacer: si el trabajo falla o se cancela, se borra.
/// Siempre es un nombre nuevo (`unique_path`), nunca un archivo del usuario.
struct Partial<'a> {
    path: &'a Path,
    done: bool,
}

impl<'a> Partial<'a> {
    fn new(path: &'a Path) -> Self {
        Partial { path, done: false }
    }
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

/// "90", "1:30", "01:01:30" o con decimales ("1:30.5") -> segundos.
pub fn parse_secs(t: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in t.split(':') {
        let part = part.trim();
        // Solo cifras: "inf", "nan" o "1e9" tambien son numeros para Rust.
        if !part.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return None;
        }
        let v: f64 = part.parse().ok()?;
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Descarga solo el fragmento pedido. Sin --force-keyframes-at-cuts: con esa
/// opcion yt-dlp reencodeaba el video con x264 (CPU) para cortar exacto. Asi
/// se copia tal cual desde el fotograma clave anterior al inicio, y el corte
/// exacto lo hace despues LiquidCat con la GPU (ver `section_lead`).
fn download_sections(p: &Payload) -> Vec<String> {
    let Some((start, end)) = trim_window(&p.trim_start, &p.trim_end) else { return vec![] };
    let end = end.map(|e| e.to_string()).unwrap_or_else(|| "inf".into());
    vec!["--download-sections".into(), format!("*{start}-{end}")]
}

/// Segundos que sobran al principio de un fragmento descargado: empieza en el
/// fotograma clave anterior al inicio pedido, pero termina justo en el final,
/// asi que lo que sobra es su duracion menos la pedida.
fn section_lead(ffprobe: &Path, file: &Path, wanted: f64) -> f64 {
    media::probe_duration(ffprobe, file).map(|d| (d - wanted).max(0.0)).unwrap_or(0.0)
}

/// Calidad "h264": se pide la mejor pista H.264 (avc1) y el mejor audio AAC
/// (mp4a/m4a), asi el mp4 final se reproduce en cualquier dispositivo aunque se
/// descargue tal cual, sin reencode.
fn h264_compat(p: &Payload) -> bool {
    p.quality.trim() == "h264"
}

/// Todas acaban en "/best": hay sitios que no dan el video y el audio por
/// separado, y sin eso la descarga fallaba.
fn video_format(p: &Payload) -> String {
    if h264_compat(p) {
        return "bestvideo[vcodec^=avc1][ext=mp4]/bestvideo[vcodec^=avc1]/bestvideo[ext=mp4]/bestvideo/best".into();
    }
    let q = p.quality.trim();
    if !q.is_empty() && q.chars().all(|c| c.is_ascii_digit()) {
        return format!("bestvideo[height<={q}]/best[height<={q}]/bestvideo/best");
    }
    p.video_id.clone().filter(|v| !v.is_empty()).unwrap_or_else(|| "bestvideo/best".into())
}

fn push_meta(a: &mut Vec<String>, key: &str, value: &str) {
    let v = value.trim().replace('\0', "");
    if !v.is_empty() {
        a.extend(["-metadata".to_string(), format!("{key}={v}")]);
    }
}

fn format_meta_date(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8])
    } else {
        s.to_string()
    }
}

fn metadata_args(embed: bool, p: &Payload) -> Vec<String> {
    if !embed {
        return Vec::new();
    }
    let mut a = Vec::new();
    // La descripción puede ser muy larga; 4000 caracteres bastan para que
    // reproductores y exploradores la muestren sin inflar el archivo.
    let desc: String = p.meta_description.trim().chars().take(4000).collect();
    let url = if p.meta_url.trim().is_empty() { p.url.trim() } else { p.meta_url.trim() };
    push_meta(&mut a, "title", &p.meta_title);
    push_meta(&mut a, "artist", &p.meta_artist);
    push_meta(&mut a, "album_artist", &p.meta_artist);
    push_meta(&mut a, "album", &p.meta_artist);
    push_meta(&mut a, "comment", &desc);
    push_meta(&mut a, "description", &desc);
    push_meta(&mut a, "synopsis", &desc);
    push_meta(&mut a, "date", &format_meta_date(&p.meta_date));
    push_meta(&mut a, "purl", url);
    a
}

fn ffmpeg_cmd(ffmpeg: &Path, args: &[String]) -> Command {
    let mut c = util::cmd(ffmpeg);
    c.args(args);
    c
}

fn strs<const N: usize>(a: [&str; N]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

// ====================================================================
//  Descarga + reencode
// ====================================================================
pub fn download_worker(core: &Arc<Core>, p: &Payload) {
    // Si el usuario descarga sin pulsar "Consultar formatos" (o si viene de
    // una playlist), no hay metadatos en el payload. Se consultan una vez
    // aquí para que el archivo final no salga sin título/descripción.
    let mut payload = p.clone();
    if payload.meta_url.trim().is_empty() {
        if let Ok(res) = fetch_formats(core, &payload.url, &payload.cookies_browser, Some(&core.cancel)) {
            payload.meta_title = res.title;
            payload.meta_artist = res.uploader;
            payload.meta_description = res.description;
            payload.meta_date = res.upload_date;
            payload.meta_url = res.webpage_url;
            payload.thumb_url = res.thumbnail;
            payload.info = res.info;
            if payload.q_title.trim().is_empty() {
                payload.q_title = payload.meta_title.clone();
            }
        }
    }
    let p = &payload;
    let lang = if p.lang.is_empty() { core.lang() } else { p.lang.clone() };
    let t = |k: &str| tr(&lang, k);
    *core.last_output.lock().unwrap() = String::new();
    {
        let mut m = core.job_meta.lock().unwrap();
        m.title = p.meta_title.clone();
        m.artist = p.meta_artist.clone();
        m.thumb = p.thumb_url.clone();
        m.description = p.meta_description.clone();
        m.date = p.meta_date.clone();
        m.url = if p.meta_url.trim().is_empty() { p.url.clone() } else { p.meta_url.clone() };
    }
    let bins = core.bins();
    let (Some(ytdlp), Some(ffmpeg)) = (bins.yt_dlp.clone(), bins.ffmpeg.clone()) else {
        core.finish(false, &t("no_ytdlp"));
        return;
    };
    let ffprobe = bins.ffprobe.clone().unwrap_or_else(|| ffmpeg.with_file_name(format!("ffprobe{}", util::EXE)));
    let out_dir = p.out_dir.clone().filter(|d| !d.trim().is_empty()).map(PathBuf::from).unwrap_or_else(util::downloads_dir);
    let _ = std::fs::create_dir_all(&out_dir);
    let tmp = util::temp_path("job_");
    if let Err(e) = util::private_dir(&tmp) {
        core.finish(false, &trf(&lang, "error", &[("msg", &e.to_string())]));
        return;
    }

    let result = (|| -> Result<(), String> {
        let video_sel = video_format(p);
        let window = trim_window(&p.trim_start, &p.trim_end);
        let audio_mode = p.mode == "audio";
        // Si el sitio ya lo tiene en el formato pedido, se baja ese: se guarda
        // tal cual, sin la espera ni la perdida de una conversion.
        let same_audio = !p.direct && window.is_none() && !p.audio_norm && p.audio_bitrate.is_empty();
        let wants_aac = matches!(p.video.container.as_str(), "mp4" | "mov") && p.video.keeps_audio("aac", "", false);
        let audio_like = match p.audio_codec.as_str() {
            _ if !same_audio => "",
            "aac" if audio_mode => "mp4a",
            c @ ("opus" | "mp3" | "flac") if audio_mode => c,
            "ogg" if audio_mode => "vorbis",
            _ if !audio_mode && wants_aac => "mp4a",
            _ if !audio_mode && p.video.container == "webm" => "opus",
            _ => "",
        };
        let sort = if !audio_mode && !p.direct && window.is_none() && p.video.height.is_none() && p.video.asks_nothing(p.cq) {
            let codec = match p.video.codec.as_str() {
                "hevc" => "h265",
                "av1" => "av01",
                c => c,
            };
            // El orden de yt-dlp, con el codec pedido por delante de los demas
            // solo a igualdad de resolucion y cuadros.
            vec!["-S".to_string(), format!("lang,quality,res,fps,vcodec:{codec}")]
        } else {
            vec![]
        };
        let audio_sel = if h264_compat(p) {
            "bestaudio[acodec^=mp4a]/bestaudio[ext=m4a]/bestaudio/best".to_string()
        } else {
            match p.audio_id.clone().filter(|a| !a.is_empty()) {
                Some(id) => id,
                None if audio_like.is_empty() => "bestaudio/best".into(),
                None => format!("bestaudio[acodec^={audio_like}]/bestaudio/best"),
            }
        };
        // Con recorte se descarga solo el fragmento (en video siempre; en
        // audio solo sin reencode, donde el corte se copia tal cual).
        let sections = if p.mode != "audio" || p.direct { download_sections(p) } else { vec![] };
        let mut ytd: Vec<String> = strs(["--retries", "15", "--fragment-retries", "15"]);
        let cookies = cookies::prepare(core, &p.cookies_browser);
        ytd.extend(cookies.args.iter().cloned());
        if let Some(dir) = ffmpeg.parent() {
            if !dir.as_os_str().is_empty() {
                ytd.extend(["--ffmpeg-location".to_string(), dir.to_string_lossy().to_string()]);
            }
        }
        // De donde sale: lo ya consultado, o el enlace. Las direcciones que da
        // el sitio caducan a las horas; si aun asi una falla, yt-dlp vuelve al
        // enlace por su cuenta.
        const FRESH: Duration = Duration::from_secs(2 * 3600);
        let saved = tmp.join("info.json");
        let known = p.info.as_ref().filter(|i| i.at.elapsed() < FRESH).is_some_and(|i| std::fs::write(&saved, &i.json).is_ok());
        let source = if known { vec!["--load-info-json".to_string(), saved.to_string_lossy().to_string()] } else { strs(["--", &p.url]) };
        // Los formatos separados por comas se bajan en orden, en un solo
        // proceso: quedan en src_1 (video) y src_2 (audio).
        let ytcmd = |fmt: &str| {
            let mut c = util::cmd(&ytdlp);
            // En la plantilla de yt-dlp, "%" es especial: la carpeta puede traerlo.
            let out = format!("{}_%(autonumber)d.%(ext)s", tmp.join("src").to_string_lossy().replace('%', "%%"));
            c.args(["-f", fmt, "-o", &out]).args(&ytd).args(&sort).args(&sections).args(["--newline", "--no-playlist"]);
            c.args(["--concurrent-fragments", "4"]).args(&source);
            c
        };
        // Preguntas cortas a yt-dlp sobre este enlace.
        let ask = |args: &[&str]| -> Option<String> {
            let mut c = util::cmd(&ytdlp);
            c.args(args).args(["--no-warnings", "--no-playlist"]).args(&cookies.args).args(&source);
            let o = proc::run(c, Duration::from_secs(90), Some(&core.cancel)).ok()?;
            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        // Entre videos de una playlist se espera un poco, para no disparar el
        // limite de peticiones del sitio. En un trabajo suelto, no.
        if p.playlist {
            let wait = 3000 + std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as u64 / 1000 % 7000);
            let until = Instant::now() + Duration::from_millis(wait);
            while Instant::now() < until && !core.cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let find = |prefix: &str| -> Option<PathBuf> {
            std::fs::read_dir(&tmp).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|f| {
                f.file_name().map(|n| n.to_string_lossy().starts_with(prefix)).unwrap_or(false)
                    && !f.extension().map(|e| e == "part" || e == "ytdl").unwrap_or(false)
            })
        };
        let title_for = || -> String {
            if !p.meta_title.trim().is_empty() {
                return util::safe_name(&p.meta_title, "video");
            }
            util::safe_name(&ask(&["--get-filename", "-o", "%(title)s"]).unwrap_or_default(), "video")
        };
        let cancelled = || core.cancel.load(Ordering::SeqCst);

        // ---------------- modo solo audio ----------------
        if p.mode == "audio" {
            core.progress(Some(0.0), Some(t("dl_audio_only")));
            let rc = run_ytdlp(core, ytcmd(&audio_sel), &[t("dl_audio_only")]);
            if rc != 0 || cancelled() {
                return Err(t("failed_dl_audio"));
            }
            let Some(mut audio_file) = find("src_1.") else { return Err(t("failed_no_audio")) };
            let title = title_for();
            // El sitio solo daba el video con su audio: se saca la pista tal cual.
            if p.direct && media::probe_fps(&ffprobe, &audio_file).is_some() {
                let from = audio_file.to_string_lossy().to_string();
                let only = ["m4a", "mka"].into_iter().map(|e| tmp.join(format!("track.{e}"))).find(|to| {
                    let mut args = strs(["-y", "-i", &from, "-vn", "-c:a", "copy"]);
                    args.push(to.to_string_lossy().to_string());
                    run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), None, &t("dl_audio_only")) == 0
                });
                audio_file = only.ok_or_else(|| t("failed_no_audio"))?;
            }
            if p.direct {
                let ext = audio_file.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or("m4a".into());
                // YouTube da el Opus dentro de un .webm, que parece un video.
                let own = output::audio_ext(&media::probe_streams(&ffprobe, &audio_file).audio).filter(|own| ext == "webm" && *own != ext);
                let out = util::unique_path(&out_dir.join(format!("{title}.{}", own.unwrap_or(&ext))));
                let mut part = Partial::new(&out);
                if own.is_some() {
                    let mut args = strs(["-y", "-i", &audio_file.to_string_lossy(), "-vn", "-c:a", "copy", "-map_metadata", "0"]);
                    args.push(out.to_string_lossy().to_string());
                    if run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), None, "Muxing") != 0 {
                        return Err(t("failed_conv_audio"));
                    }
                } else {
                    std::fs::copy(&audio_file, &out).map_err(|e| e.to_string())?;
                }
                embed_audio_tags(core, &ffmpeg, &out, p, &tmp);
                part.done = true;
                core.finish_done(&out, "audio", None);
                return Ok(());
            }
            let duration = trimmed(media::probe_duration(&ffprobe, &audio_file), window);
            let (ac, ext) = media::audio_output(&p.audio_codec);
            let kept = same_audio && media::probe_streams(&ffprobe, &audio_file).audio == output::audio_name(&p.audio_codec);
            let ac = if kept { strs(["-c:a", "copy"]) } else { media::audio_args(ac, &p.audio_codec, &p.audio_bitrate, p.audio_norm) };
            let out = util::unique_path(&out_dir.join(format!("{title}.{ext}")));
            let mut part = Partial::new(&out);
            let mut args = trim_in(window);
            args.extend(["-y".to_string(), "-i".into(), audio_file.to_string_lossy().to_string(), "-vn".into()]);
            args.extend(ac);
            args.extend(strs(["-map_metadata", "0", "-progress", "pipe:1", "-nostats"]));
            args.push(out.to_string_lossy().to_string());
            let label = if kept { "Muxing".to_string() } else { trf(&lang, "conv_audio", &[("fmt", &p.audio_codec)]) };
            if kept {
                core.log(&trf(&lang, "kept_as_is", &[("fmt", &p.audio_codec.to_uppercase())]));
            }
            core.progress(Some(0.0), Some(label.clone()));
            let rc = run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), duration, &label);
            if rc != 0 || cancelled() {
                return Err(t("failed_conv_audio"));
            }
            embed_audio_tags(core, &ffmpeg, &out, p, &tmp);
            part.done = true;
            core.finish_done(&out, "audio", duration);
            return Ok(());
        }

        // ---------------- modo video ----------------
        core.progress(Some(0.0), Some(t("dl_video")));
        let rc = run_ytdlp(core, ytcmd(&format!("{video_sel},{audio_sel}")), &[t("dl_video"), t("dl_audio")]);
        let video_file = find("src_1.").ok_or_else(|| t("failed_no_video"))?;
        let audio_file = find("src_2.").filter(|_| rc == 0 && !cancelled()).ok_or_else(|| t("failed_dl_audio"))?;
        let title = title_for();
        let vs = video_file.to_string_lossy().to_string();
        let au = audio_file.to_string_lossy().to_string();

        let streams = media::probe_streams(&ffprobe, &video_file);
        let sound = media::probe_streams(&ffprobe, &audio_file).audio;

        if p.direct && window.is_none() {
            let ext = if streams.video.is_empty() { "mkv" } else { output::container_for(&streams, &sound) };
            let out = util::unique_path(&out_dir.join(format!("{title}.{ext}")));
            let mut part = Partial::new(&out);
            let mut args = strs(["-y", "-i"]);
            args.extend([vs, "-i".into(), au]);
            args.extend(strs(["-map", "0:v:0", "-map", "1:a:0?", "-c", "copy", "-map_metadata", "0"]));
            if ext == "mp4" {
                args.extend(strs(["-movflags", "+faststart"]));
                if streams.video == "hevc" {
                    args.extend(strs(["-tag:v", "hvc1"]));
                }
            }
            args.extend(metadata_args(p.embed_meta, p));
            args.push(out.to_string_lossy().to_string());
            core.progress(Some(0.0), Some("Muxing…".into()));
            let rc = run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), None, "Muxing");
            if rc != 0 || cancelled() {
                return Err(t("failed_reencode"));
            }
            handle_subtitles(core, &ytdlp, &ffmpeg, p, &source, None, &out, &tmp);
            part.done = true;
            core.finish_done(&out, "video", None);
            return Ok(());
        }

        // Con recorte, el fragmento descargado trae de mas el trozo desde el
        // fotograma clave anterior: se salta con -ss y se corta con -t, con la
        // GPU elegida (tambien en modo directo: cortar exacto obliga a
        // reencodear, y asi no lo hace la CPU).
        let cut = window.and_then(|(start, end)| {
            let wanted = match end {
                Some(end) => end - start,
                None => {
                    ask(&["--print", "duration"])?.parse::<f64>().ok()? - start
                }
            };
            (wanted > 0.0).then(|| (section_lead(&ffprobe, &video_file, wanted), section_lead(&ffprobe, &audio_file, wanted), wanted))
        });
        let duration = cut.map(|(_, _, wanted)| wanted).or_else(|| media::probe_duration(&ffprobe, &video_file));
        let out = util::unique_path(&out_dir.join(format!("{title}.{}", p.video.container)));
        let mut part = Partial::new(&out);
        let keep_audio = cut.is_none() && window.is_none() && p.video.keeps_audio(&sound, &p.audio_bitrate, p.audio_norm);
        let keep_video = window.is_none() && p.video.keeps_video(&streams, p.cq);
        let audio_out = if keep_audio { strs(["-c:a", "copy"]) } else { p.video.audio_args(&p.audio_bitrate, p.audio_norm) };
        let src_fps = media::probe_fps(&ffprobe, &video_file);
        let build = |enc: Vec<String>| {
            let mut args = strs(["-y"]);
            match cut {
                Some((lead_v, lead_a, wanted)) => {
                    args.extend(["-ss".to_string(), format!("{lead_v:.3}"), "-i".into(), vs.clone()]);
                    args.extend(["-ss".to_string(), format!("{lead_a:.3}"), "-i".into(), au.clone()]);
                    args.extend(["-t".to_string(), format!("{:.3}", wanted / p.video.rate())]);
                }
                // Sin recorte. Tampoco se toca si no se supo cuanto dura el
                // video: el fragmento ya empieza casi donde se pidio.
                None => args.extend(["-i".to_string(), vs.clone(), "-i".into(), au.clone()]),
            }
            args.extend(strs(["-map", "0:v:0", "-map", "1:a:0?"]));
            args.extend(enc);
            args.extend(audio_out.clone());
            args.extend(p.video.mux_args());
            args.extend(strs(["-map_metadata", "0"]));
            args.extend(metadata_args(p.embed_meta, p));
            args.extend(strs(["-progress", "pipe:1", "-nostats"]));
            args.push(out.to_string_lossy().to_string());
            args
        };
        let rc = if keep_video {
            core.log(&trf(&lang, "kept_as_is", &[("fmt", &p.video.label())]));
            core.progress(Some(0.0), Some("Muxing…".into()));
            run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &build(p.video.copy_video_args())), duration, "Muxing")
        } else {
            core.progress(Some(0.0), Some(t("reencode")));
            encode_video(core, &ffmpeg, &p.vendor, &p.video, p.cq, src_fps.as_deref(), duration, &t("reencode"), build)
        };
        if rc != 0 || cancelled() {
            return Err(t("failed_reencode"));
        }
        handle_subtitles(core, &ytdlp, &ffmpeg, p, &source, window, &out, &tmp);
        part.done = true;
        core.finish_done(&out, "video", duration.map(|d| d / p.video.rate()));
        Ok(())
    })();

    if let Err(msg) = result {
        core.finish(false, &msg);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

fn supports_cover(ext: &str) -> bool {
    matches!(ext, "mp3" | "m4a" | "flac")
}

fn cover_urls(url: &str) -> Vec<String> {
    let u = url.trim();
    if u.is_empty() {
        return Vec::new();
    }
    let mut v = vec![u.to_string()];
    // maxresdefault/sddefault no existen para todos los videos: hqdefault sí.
    let fallback = u.replace("maxresdefault", "hqdefault").replace("sddefault", "hqdefault");
    if fallback != u {
        v.push(fallback);
    }
    v
}

fn fetch_cover(p: &Payload, tmp: &Path) -> Option<PathBuf> {
    for url in cover_urls(&p.thumb_url) {
        if let Some(bytes) = crate::deps::fetch_bytes(&url, 8_000_000) {
            let dest = tmp.join("cover.jpg");
            // se normaliza a JPEG por si la miniatura llega en WebP
            let ok = util::decode_image(&bytes).is_some_and(|img| img.to_rgb8().save_with_format(&dest, image::ImageFormat::Jpeg).is_ok());
            if ok {
                return Some(dest);
            }
        }
    }
    None
}

/// Cambia `dst` por `src`. Si otro programa lo tiene abierto (el antivirus
/// suele revisarlo recien creado) se reintenta; si no hay manera, `dst` se
/// queda como estaba.
fn replace_file(src: &Path, dst: &Path) -> bool {
    for _ in 0..10 {
        if std::fs::rename(src, dst).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let _ = std::fs::remove_file(src);
    false
}

/// Las tareas cortas de ffmpeg (etiquetas, caratulas): copian, no codifican.
const QUICK: Duration = Duration::from_secs(15 * 60);

/// Añade metadatos y/o carátula a un audio, conservando los tags existentes.
/// Si la carátula falla, reintenta solo con metadatos para no perderlos.
fn tag_audio(core: &Core, ffmpeg: &Path, audio: &Path, ext: &str, meta: &[String], cover: Option<&Path>) -> Result<(), String> {
    let stem = audio.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let tagged = util::unique_path(&audio.with_file_name(format!("{stem}_tagged.{ext}")));
    let mut args = strs(["-y", "-i"]);
    args.push(audio.to_string_lossy().to_string());
    if let Some(c) = cover {
        args.extend(["-i".to_string(), c.to_string_lossy().to_string()]);
        args.extend(strs(["-map", "0:a", "-map", "1:v", "-c", "copy", "-disposition:v", "attached_pic"]));
        if ext == "mp3" {
            args.extend(strs(["-id3v2_version", "3"]));
        }
    } else {
        args.extend(strs(["-c", "copy"]));
    }
    args.extend(strs(["-map_metadata", "0"]));
    args.extend_from_slice(meta);
    args.push(tagged.to_string_lossy().to_string());
    let out = proc::run(ffmpeg_cmd(ffmpeg, &args), QUICK, Some(&core.cancel)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tagged);
    })?;
    if out.ok && tagged.exists() {
        if replace_file(&tagged, audio) {
            return Ok(());
        }
        return Err("no se pudo reemplazar el archivo final".into());
    }
    let err = String::from_utf8_lossy(&out.stderr)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string();
    let _ = std::fs::remove_file(&tagged);
    Err(if err.is_empty() { "ffmpeg falló".into() } else { err })
}

/// Incrusta caratula y/o metadatos en un audio ya generado (best-effort).
fn embed_audio_tags(core: &Core, ffmpeg: &Path, audio: &Path, p: &Payload, tmp: &Path) {
    if !(p.embed_meta || p.embed_thumb) {
        return;
    }
    let lang = core.lang();
    let ext = audio.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let meta = metadata_args(p.embed_meta, p);
    let mut cover: Option<PathBuf> = None;
    if p.embed_thumb {
        if !supports_cover(&ext) {
            if ext == "wav" {
                core.log(&core.t("cover_wav"));
            }
        } else if !p.thumb_url.trim().is_empty() {
            cover = fetch_cover(p, tmp);
            if cover.is_none() {
                core.log(&trf(&lang, "cover_failed", &[("msg", &tr(&lang, "cover_thumb"))]));
            }
        }
    }
    if meta.is_empty() && cover.is_none() {
        return;
    }
    if let Some(c) = cover.as_deref() {
        match tag_audio(core, ffmpeg, audio, &ext, &meta, Some(c)) {
            Ok(()) => return,
            Err(e) => {
                core.log(&trf(&lang, "cover_failed", &[("msg", &e.chars().take(200).collect::<String>())]));
                if meta.is_empty() {
                    return;
                }
            }
        }
    }
    if !meta.is_empty() {
        if let Err(e) = tag_audio(core, ffmpeg, audio, &ext, &meta, None) {
            core.log(&trf(&lang, "tags_failed", &[("msg", &e.chars().take(200).collect::<String>())]));
        }
    }
}

/// Índice global del stream de carátula incrustada, si existe.
fn attached_pic_index(ffprobe: &Path, media: &Path) -> Option<u32> {
    let mut c = util::cmd(ffprobe);
    c.args(["-v", "error", "-select_streams", "v", "-show_entries", "stream=index:stream_disposition=attached_pic", "-of", "json"]).arg(media);
    let out = proc::run(c, Duration::from_secs(60), None).ok()?;
    if !out.ok {
        return None;
    }
    let data: Value = serde_json::from_slice(&out.stdout).ok()?;
    data.get("streams")?.as_array()?.iter().find_map(|s| {
        let attached = s.get("disposition").and_then(|d| d.get("attached_pic")).and_then(Value::as_i64).unwrap_or(0) == 1;
        if !attached {
            return None;
        }
        s.get("index").and_then(Value::as_u64).map(|v| v as u32)
    })
}

fn extract_cover(ffmpeg: &Path, src: &Path, stream: u32, dest: &Path) -> bool {
    let mut c = util::cmd(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(src)
        .args(["-map", &format!("0:{stream}"), "-frames:v", "1", "-c:v", "mjpeg", "-q:v", "2"])
        .arg(dest);
    proc::run(c, Duration::from_secs(60), None).is_ok_and(|o| o.ok) && dest.exists()
}

/// Conserva la carátula de un archivo local al reencodearlo a un formato que la soporta.
fn attach_local_cover(core: &Core, ffmpeg: &Path, ffprobe: &Path, src: &Path, audio: &Path) {
    let ext = audio.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !supports_cover(&ext) {
        return;
    }
    let Some(stream) = attached_pic_index(ffprobe, src) else { return };
    let cover = util::temp_path("cover_").with_extension("jpg");
    if !extract_cover(ffmpeg, src, stream, &cover) {
        return;
    }
    if let Err(e) = tag_audio(core, ffmpeg, audio, &ext, &[], Some(&cover)) {
        let lang = core.lang();
        core.log(&trf(&lang, "cover_failed", &[("msg", &e.chars().take(200).collect::<String>())]));
    }
    let _ = std::fs::remove_file(&cover);
}

/// Descarga subtitulos y los incrusta o los deja junto al archivo (best-effort).
/// `window`: el recorte del video, para que los tiempos sigan cuadrando.
#[allow(clippy::too_many_arguments)]
fn handle_subtitles(core: &Core, ytdlp: &Path, ffmpeg: &Path, p: &Payload, source: &[String], window: Option<(f64, Option<f64>)>, out: &Path, tmp: &Path) {
    if !p.subs {
        return;
    }
    let cookies = cookies::prepare(core, &p.cookies_browser);
    let mut c = util::cmd(ytdlp);
    c.args(["--skip-download", "--write-subs", "--write-auto-subs", "--sub-langs", "en,es", "--convert-subs", "srt"])
        .args(&cookies.args)
        .args(["-o", &tmp.join("subs").to_string_lossy().replace('%', "%%")]);
    if let Some(dir) = ffmpeg.parent().filter(|d| !d.as_os_str().is_empty()) {
        c.arg("--ffmpeg-location").arg(dir);
    }
    c.arg("--no-playlist").args(source);
    let _ = proc::run(c, Duration::from_secs(180), Some(&core.cancel));
    let mut srts: Vec<PathBuf> = std::fs::read_dir(tmp)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|f| f.extension().map(|e| e == "srt").unwrap_or(false))
        .collect();
    srts.sort();
    if srts.is_empty() {
        return;
    }
    let speed = if p.direct { 1.0 } else { p.video.rate() };
    if speed != 1.0 || window.is_some() {
        for s in &srts {
            if let Ok(text) = std::fs::read_to_string(s) {
                let _ = std::fs::write(s, output::retime_srt(&text, window.unwrap_or((0.0, None)), speed));
            }
        }
    }
    let ext = out.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = out.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    // "subs.en.srt" -> "en"
    let lang = |s: &Path| s.file_stem().and_then(|n| Path::new(n).extension()).map(|l| l.to_string_lossy().to_string()).unwrap_or_default();
    if let Some(sub_codec) = output::subtitle_codec(&ext).filter(|_| p.subs_embed) {
        let tmp_out = util::unique_path(&out.with_file_name(format!("{stem}_subbed.{ext}")));
        let mut c = util::cmd(ffmpeg);
        c.args(["-y", "-i"]).arg(out);
        for s in &srts {
            c.arg("-i").arg(s);
        }
        c.args(["-map", "0"]);
        for (i, s) in srts.iter().enumerate() {
            let code = match lang(s).as_str() { "en" => "eng", "es" => "spa", _ => "und" };
            c.args(["-map", &(i + 1).to_string(), &format!("-metadata:s:s:{i}"), &format!("language={code}")]);
        }
        c.args(["-c", "copy", "-c:s", sub_codec, "-map_metadata", "0"]).args(p.video.mux_args()).arg(&tmp_out);
        if proc::run(c, QUICK, Some(&core.cancel)).is_ok_and(|o| o.ok) {
            replace_file(&tmp_out, out);
        } else {
            let _ = std::fs::remove_file(&tmp_out);
        }
    } else {
        for s in &srts {
            let _ = std::fs::copy(s, util::unique_path(&out.with_file_name(format!("{stem}.{}.srt", lang(s)))));
        }
    }
}

// ====================================================================
//  Archivo local
// ====================================================================
pub fn local_worker(core: &Arc<Core>, p: &LocalPayload) {
    *core.last_output.lock().unwrap() = String::new();
    *core.job_meta.lock().unwrap() = Default::default();
    let lang = core.lang();
    let t = |k: &str| tr(&lang, k);
    let bins = core.bins();
    let Some(ffmpeg) = bins.ffmpeg.clone() else {
        core.finish(false, &t("no_ytdlp"));
        return;
    };
    let ffprobe = bins.ffprobe.clone().unwrap_or_else(|| ffmpeg.with_file_name(format!("ffprobe{}", util::EXE)));
    let src = PathBuf::from(&p.input);
    if p.input.is_empty() || !src.is_file() {
        core.finish(false, &trf(&lang, "error", &[("msg", &t("file_not_found"))]));
        return;
    }
    let out_dir = if p.out_dir.trim().is_empty() { util::downloads_dir() } else { PathBuf::from(p.out_dir.trim()) };
    let _ = std::fs::create_dir_all(&out_dir);
    let window = trim_window(&p.trim_start, &p.trim_end);
    let duration = trimmed(media::probe_duration(&ffprobe, &src), window);
    let stem = util::safe_name(&src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), "archivo");
    let input = src.to_string_lossy().to_string();
    let cancelled = || core.cancel.load(Ordering::SeqCst);

    match p.mode.as_str() {
        "gif" => {
            // Van dentro de un filtro de ffmpeg: solo numeros, y razonables.
            let fps = p.gif_fps.trim().parse::<u32>().unwrap_or(12).clamp(1, 50);
            let width = p.gif_width.trim().parse::<u32>().unwrap_or(480).clamp(16, 3840);
            let out = util::unique_path(&out_dir.join(format!("{stem}.gif")));
            let vf = format!("fps={fps},scale={width}:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse");
            let mut part = Partial::new(&out);
            let mut args = strs(["-y"]);
            args.extend(trim_in(window));
            args.extend(["-i".to_string(), input]);
            args.extend(["-vf".to_string(), vf]);
            args.extend(strs(["-loop", "0", "-progress", "pipe:1", "-nostats"]));
            args.push(out.to_string_lossy().to_string());
            core.progress(Some(0.0), Some("GIF…".into()));
            let rc = run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), duration, "GIF");
            if rc != 0 || cancelled() {
                core.finish(false, &t("failed_reencode"));
                return;
            }
            part.done = true;
            core.finish_done(&out, "gif", duration);
        }
        "audio" => {
            let (ac, ext) = media::audio_output(&p.audio_codec);
            let kept = window.is_none() && !p.audio_norm && media::probe_streams(&ffprobe, &src).audio == output::audio_name(&p.audio_codec);
            let ac = if kept { strs(["-c:a", "copy"]) } else { media::audio_args(ac, &p.audio_codec, "", p.audio_norm) };
            if kept {
                core.log(&trf(&lang, "kept_as_is", &[("fmt", &p.audio_codec.to_uppercase())]));
            }
            let out = util::unique_path(&out_dir.join(format!("{stem}.{ext}")));
            let mut part = Partial::new(&out);
            let mut args = strs(["-y"]);
            args.extend(trim_in(window));
            args.extend(["-i".to_string(), input]);
            args.push("-vn".into());
            args.extend(ac);
            args.extend(strs(["-sn", "-dn", "-map_metadata", "0", "-progress", "pipe:1", "-nostats"]));
            args.push(out.to_string_lossy().to_string());
            let label = trf(&lang, "conv_audio", &[("fmt", &p.audio_codec)]);
            core.progress(Some(0.0), Some(label.clone()));
            let rc = run_ffmpeg(core, ffmpeg_cmd(&ffmpeg, &args), duration, &label);
            if rc != 0 || cancelled() {
                core.finish(false, &t("failed_conv_audio"));
                return;
            }
            attach_local_cover(core, &ffmpeg, &ffprobe, &src, &out);
            part.done = true;
            core.finish_done(&out, "audio", duration);
        }
        _ => {
            let out = util::unique_path(&out_dir.join(format!("{stem}.{}", p.video.container)));
            let mut part = Partial::new(&out);
            let audio_out = p.video.audio_args("", false);
            let src_fps = media::probe_fps(&ffprobe, &src);
            let build = |enc: Vec<String>| {
                let mut args = strs(["-y"]);
                args.extend(trim_in(window));
                args.extend(["-i".to_string(), input.clone()]);
                args.extend(enc);
                args.extend(audio_out.clone());
                args.extend(p.video.mux_args());
                args.extend(strs(["-sn", "-dn", "-map_metadata", "0", "-progress", "pipe:1", "-nostats"]));
                args.push(out.to_string_lossy().to_string());
                args
            };
            core.progress(Some(0.0), Some(t("reencode")));
            let rc = encode_video(core, &ffmpeg, &p.vendor, &p.video, p.cq, src_fps.as_deref(), duration, &t("reencode"), build);
            if rc != 0 || cancelled() {
                core.finish(false, &t("failed_reencode"));
                return;
            }
            part.done = true;
            core.finish_done(&out, "video", duration.map(|d| d / p.video.rate()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_only_digits() {
        assert_eq!(parse_secs("1:30.5"), Some(90.5));
        assert_eq!(parse_secs("01:01:30"), Some(3690.0));
        for bad in ["", "inf", "nan", "1e9", "-5", "1::2", "10s", "-f lavfi"] {
            assert_eq!(parse_secs(bad), None, "{bad}");
        }
    }

    #[test]
    fn trim_windows() {
        assert_eq!(trim_window("", ""), None);
        assert_eq!(trim_window("0:10", ""), Some((10.0, None)));
        // un final anterior al inicio no cuenta
        assert_eq!(trim_window("0:30", "0:10"), Some((30.0, None)));
        assert_eq!(trim_in(trim_window("", "5")), ["-ss", "0.000", "-to", "5.000"]);
        assert_eq!(trimmed(Some(60.0), Some((10.0, Some(90.0)))), Some(50.0));
        assert_eq!(trimmed(Some(60.0), None), Some(60.0));
    }

    // ---- trabajos de verdad: cargo test real_ -- --ignored --test-threads=1
    // Usan el yt-dlp y el ffmpeg instalados y escriben en una carpeta temporal.

    /// Sirve un archivo por http, como un sitio que da video y audio juntos.
    fn serve(file: PathBuf) -> String {
        use std::io::{BufRead, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/{}", l.local_addr().unwrap(), file.file_name().unwrap().to_string_lossy());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let body = std::fs::read(&file).unwrap();
                let lines: Vec<String> = std::io::BufReader::new(c.try_clone().unwrap()).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
                let head = lines.first().is_some_and(|l| l.starts_with("HEAD"));
                // Sin trozos (Range) no se puede bajar solo un recorte.
                let range = lines.iter().find_map(|l| l.to_lowercase().strip_prefix("range: bytes=")?.split('-').next()?.parse::<usize>().ok());
                let (from, size) = (range.unwrap_or(0).min(body.len()), body.len());
                let body = &body[from..];
                let status = if range.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{size}", size - 1) } else { "200 OK".into() };
                let mut c = c;
                let _ = write!(c, "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                if !head {
                    let _ = c.write_all(body);
                }
            }
        });
        url
    }

    struct Lab {
        core: Arc<Core>,
        dir: PathBuf,
    }

    impl Lab {
        fn new() -> Lab {
            let dir = util::temp_path("lab_");
            std::fs::create_dir_all(dir.join("out")).unwrap();
            std::env::set_var("APPDATA", &dir);
            let core = Core::new(slint::Weak::default());
            core.cfg.lock().unwrap().set_pref("notify_on_done", false.into());
            core.refresh_bins();
            Lab { core, dir }
        }

        /// 6 s de video; `args`: que pistas lleva.
        fn clip(&self, name: &str, args: &str) -> PathBuf {
            let to = self.dir.join(name);
            let ok = util::cmd(self.core.bins().ffmpeg.unwrap()).args(["-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x180:r=30:d=6"]).args(args.split_whitespace()).arg(&to).status();
            assert!(ok.unwrap().success());
            to
        }

        fn payload(&self, url: &str) -> Payload {
            let video = VideoOut { container: "mp4".into(), codec: "h264".into(), ..Default::default() };
            let out = self.dir.join("out").to_string_lossy().to_string();
            Payload { url: url.into(), mode: "video".into(), vendor: "cpu".into(), cq: 30, video, out_dir: Some(out), audio_codec: "mp3".into(), ..Default::default() }
        }

        fn files(&self) -> Vec<PathBuf> {
            let mut v: Vec<_> = std::fs::read_dir(self.dir.join("out")).unwrap().flatten().map(|e| e.path()).collect();
            v.sort();
            v
        }

        /// Hace el trabajo; devuelve lo que dejo en la carpeta (y la vacia).
        fn run(&self, p: &Payload) -> Vec<(String, f64, String)> {
            let t = Instant::now();
            download_worker(&self.core, p);
            let probe = self.core.bins().ffprobe.unwrap();
            let mut made = Vec::new();
            for f in self.files() {
                let o = util::cmd(&probe).args(["-v", "error", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).arg(&f).output().unwrap();
                let codecs = String::from_utf8_lossy(&o.stdout).split_whitespace().collect::<Vec<_>>().join(" ");
                made.push((f.file_name().unwrap().to_string_lossy().to_string(), media::probe_duration(&probe, &f).unwrap_or(0.0), codecs));
                std::fs::remove_file(f).unwrap();
            }
            println!("{:.1}s {made:?} {}", t.elapsed().as_secs_f32(), self.core.last_log.lock().unwrap());
            made
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    #[ignore]
    fn real_single_file_sites() {
        let lab = Lab::new();
        let both = serve(lab.clip("junto.mp4", "-f lavfi -i sine=d=6 -c:v libx264 -g 30 -c:a aac"));
        let mute = serve(lab.clip("mudo.mp4", "-c:v libx264"));
        let near = |a: f64, b: f64| (a - b).abs() < 0.35;
        // tal cual, convertido, solo audio tal cual y convertido
        let base = lab.payload(&both);
        let r = lab.run(&Payload { direct: true, ..base.clone() });
        assert!(r.len() == 1 && r[0].2 == "h264 aac" && near(r[0].1, 6.0));
        let r = lab.run(&Payload { trim_start: "1".into(), trim_end: "0:03".into(), video: VideoOut { speed: 2.0, ..base.video.clone() }, ..base.clone() });
        assert!(r.len() == 1 && r[0].2 == "h264 aac" && near(r[0].1, 1.0));
        let r = lab.run(&Payload { mode: "audio".into(), direct: true, ..base.clone() });
        assert!(r.len() == 1 && r[0].2 == "aac" && r[0].0.ends_with(".m4a"));
        let r = lab.run(&Payload { mode: "audio".into(), trim_end: "2".into(), ..base.clone() });
        assert!(r.len() == 1 && r[0].2 == "mp3" && near(r[0].1, 2.0));
        let r = lab.run(&lab.payload(&mute));
        assert!(r.len() == 1 && r[0].2 == "h264");
        // un "enlace" que es una opcion no se ejecuta
        assert!(lab.run(&lab.payload("--version")).is_empty());
    }

    #[test]
    #[ignore]
    fn real_cancel_leaves_nothing() {
        let lab = Lab::new();
        let input = lab.clip("largo.mp4", "-c:v libx264").to_string_lossy().to_string();
        let video = VideoOut { container: "mkv".into(), codec: "av1".into(), height: None, ..Default::default() };
        let p = LocalPayload { input, out_dir: lab.dir.join("out").to_string_lossy().to_string(), mode: "video".into(), vendor: "cpu".into(), video, cq: 1, ..Default::default() };
        enqueue_local(&lab.core, vec![p.clone(), p.clone(), p]);
        let wait = |what: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !what() && t.elapsed().as_secs() < 20 {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(what());
        };
        let states = || lab.core.queue.lock().unwrap().jobs.iter().map(|j| j.status).collect::<Vec<_>>();
        wait(&|| !lab.files().is_empty());
        cancel_current(&lab.core);
        // el siguiente sigue solo, y al cancelar todo no queda nada a medias
        wait(&|| states() == [3, 1, 0] && lab.files().len() == 1);
        cancel_all(&lab.core);
        wait(&|| !lab.core.running.load(Ordering::SeqCst));
        assert!(lab.files().is_empty(), "{:?}", lab.files());
        let q = lab.core.queue.lock().unwrap();
        assert!(q.current.is_none() && !q.worker_alive);
    }

    /// Con internet: el primer video de YouTube (19 s, con subtitulos).
    #[test]
    #[ignore]
    fn real_youtube() {
        let lab = Lab::new();
        let url = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        let t = Instant::now();
        let r = fetch_formats(&lab.core, url, "", None).unwrap();
        println!("consulta {:.1}s: {}", t.elapsed().as_secs_f32(), r.title);
        let base = Payload { meta_url: r.webpage_url, meta_title: r.title, thumb_url: r.thumbnail, info: r.info, embed_meta: true, embed_thumb: true, subs: true, subs_embed: true, ..lab.payload(url) };
        let r = lab.run(&Payload { trim_start: "5".into(), trim_end: "12".into(), ..base.clone() });
        assert!(r.len() == 1 && r[0].2.starts_with("h264 aac mov_text") && (r[0].1 - 7.0).abs() < 0.5);
        let r = lab.run(&Payload { direct: true, subs_embed: false, quality: "h264".into(), ..base.clone() });
        assert!(r.iter().any(|f| f.0.ends_with(".mp4") && f.2 == "h264 aac") && r.iter().any(|f| f.0.ends_with(".en.srt")));
        let r = lab.run(&Payload { mode: "audio".into(), subs: false, ..base });
        assert!(r.len() == 1 && r[0].2 == "mp3 mjpeg");
    }

    /// Con internet: lo que ya viene en el formato pedido no se convierte.
    #[test]
    #[ignore]
    fn real_kept_as_is() {
        let lab = Lab::new();
        // Su mejor audio es AAC 5.1; tambien tiene Opus.
        let url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let r = fetch_formats(&lab.core, url, "", None).unwrap();
        let base = Payload { meta_url: r.webpage_url, meta_title: "x".into(), info: r.info, quality: "480".into(), cq: 23, ..lab.payload(url) };
        let video = |container: &str, codec: &str| VideoOut { container: container.into(), codec: codec.into(), ..Default::default() };
        for (container, codec, direct, want) in [("mp4", "h264", false, ("x.mp4", "h264 aac")), ("webm", "vp9", false, ("x.webm", "vp9 opus")), ("mkv", "av1", false, ("x.mkv", "av1 aac")), ("mp4", "h264", true, ("x.mp4", "av1 aac"))] {
            let r = lab.run(&Payload { video: video(container, codec), direct, ..base.clone() });
            assert_eq!((r[0].0.as_str(), r[0].2.as_str()), want);
        }
        let fmt = |v: &str, a: &str| Payload { quality: String::new(), video_id: Some(v.into()), audio_id: Some(a.into()), direct: true, ..base.clone() };
        // a mano: VP9 + AAC no cabe en WebM
        let r = lab.run(&fmt("bestvideo[vcodec^=vp][height<=480]", "bestaudio[ext=m4a]"));
        assert_eq!((r[0].0.as_str(), r[0].2.as_str()), ("x.mkv", "vp9 aac"));
        let r = lab.run(&fmt("bestvideo[vcodec^=av01][height<=480]", "bestaudio[acodec^=opus]"));
        assert_eq!((r[0].0.as_str(), r[0].2.as_str()), ("x.webm", "av1 opus"));
        let r = lab.run(&Payload { mode: "audio".into(), ..fmt("", "bestaudio[acodec^=opus]") });
        assert_eq!((r[0].0.as_str(), r[0].2.as_str()), ("x.opus", "opus"));
        for (codec, direct, want) in [("opus", false, ("x.opus", "opus")), ("aac", false, ("x.m4a", "aac")), ("mp3", false, ("x.mp3", "mp3")), ("mp3", true, ("x.m4a", "aac"))] {
            let r = lab.run(&Payload { mode: "audio".into(), audio_codec: codec.into(), direct, ..base.clone() });
            assert_eq!((r[0].0.as_str(), r[0].2.as_str()), want);
        }
    }

    /// Con internet y varios GB libres: 4K que el sitio no da en H.264, entero.
    /// LC_VENDOR elige el acelerador (nvidia si no se dice).
    #[test]
    #[ignore]
    fn long_4k_to_h264() {
        let lab = Lab::new();
        let url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        let r = fetch_formats(&lab.core, url, "", None).unwrap();
        let vendor = std::env::var("LC_VENDOR").unwrap_or("nvidia".into());
        let p = Payload { meta_url: r.webpage_url, meta_title: "x".into(), info: r.info, quality: "2160".into(), cq: 23, vendor, ..lab.payload(url) };
        let t = Instant::now();
        download_worker(&lab.core, &p);
        println!("{:.0}s {}", t.elapsed().as_secs_f32(), lab.core.last_log.lock().unwrap());
        let files = lab.files();
        assert_eq!(files.len(), 1);
        let bins = lab.core.bins();
        let o = util::cmd(bins.ffprobe.unwrap()).args(["-v", "error", "-show_entries", "stream=codec_name,profile,level,pix_fmt,width,height,avg_frame_rate,duration,channels:stream_tags=encoder:format=duration,size", "-of", "default=nk=0"]).arg(&files[0]).output().unwrap();
        println!("{}", String::from_utf8_lossy(&o.stdout));
        // se decodifica entero: ni cortes ni cuadros rotos
        let o = util::cmd(bins.ffmpeg.unwrap()).args(["-v", "error", "-hwaccel", "auto", "-i"]).arg(&files[0]).args(["-f", "null", "-"]).output().unwrap();
        println!("errores al reproducir: {:?}", String::from_utf8_lossy(&o.stderr));
        let s = media::probe_streams(&lab.core.bins().ffprobe.unwrap(), &files[0]);
        assert_eq!((s.video.as_str(), s.short, s.audio.as_str()), ("h264", 2160, "aac"));
    }
}
