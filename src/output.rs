//! Formato de salida del video: contenedor, codec, tamano, fps y velocidad.
//! Aqui se decide que combinaciones existen y como se le piden a ffmpeg.
use crate::media::{self, Streams};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CONTAINERS: [&str; 4] = ["mp4", "mkv", "mov", "webm"];
/// Mismo orden que los nombres de VideoCodec en views.slint.
pub const CODECS: [&str; 6] = ["h264", "hevc", "av1", "vp9", "prores", "dnxhr"];
pub const PROFILES: usize = 5;

#[derive(Clone, Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(default)]
pub struct VideoOut {
    pub container: String,
    pub codec: String,
    /// Perfil de ProRes o DNxHR (0-4, de mas ligero a mas calidad).
    pub profile: usize,
    /// Alto maximo (el lado corto en videos verticales). None = original.
    pub height: Option<u32>,
    pub fps: Option<u32>,
    /// 1 = normal; 0 se trata igual (valor por defecto).
    pub speed: f64,
}

/// Codecs que admite cada contenedor; el primero es el que se propone.
pub fn codecs_for(container: &str) -> &'static [&'static str] {
    match container {
        "mkv" => &["h264", "hevc", "av1", "vp9"],
        "mov" => &["h264", "hevc", "prores", "dnxhr"],
        "webm" => &["vp9", "av1"],
        _ => &["h264", "hevc", "av1"],
    }
}

/// Contenedor de los ajustes guardados antes de poder elegirlo.
pub fn legacy_container(codec: &str) -> &'static str {
    if codec == "vp9" { "webm" } else { "mp4" }
}

fn strs(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// CQ de fabrica (config::default_settings).
pub const STANDARD_CQ: i32 = 23;

/// Contenedor que admite de verdad esos codecs, para unir sin convertir; los
/// mismos criterios que yt-dlp. MKV los admite todos.
pub fn container_for(src: &Streams, audio: &str) -> &'static str {
    let (v, a) = (src.video.as_str(), audio);
    if matches!(v, "h264" | "hevc" | "av1" | "mpeg4") && matches!(a, "" | "aac" | "mp3" | "ac3" | "eac3" | "alac") {
        "mp4"
    } else if matches!(v, "vp8" | "vp9" | "av1") && matches!(a, "" | "opus" | "vorbis") {
        "webm"
    } else {
        "mkv"
    }
}

/// Nombre que da ffprobe al codec de audio elegido en la app.
pub fn audio_name(chosen: &str) -> &str {
    if chosen == "ogg" { "vorbis" } else { chosen }
}

/// Extension propia de una pista de audio suelta.
pub fn audio_ext(codec: &str) -> Option<&'static str> {
    match codec {
        "aac" | "alac" => Some("m4a"),
        "opus" => Some("opus"),
        "vorbis" => Some("ogg"),
        "mp3" => Some("mp3"),
        "flac" => Some("flac"),
        _ => None,
    }
}

impl VideoOut {
    /// Corrige una combinacion que no exista (ajustes viejos o a mano).
    pub fn valid(mut self) -> VideoOut {
        if !CONTAINERS.contains(&self.container.as_str()) {
            self.container = legacy_container(&self.codec).into();
        }
        let ok = codecs_for(&self.container);
        if !ok.contains(&self.codec.as_str()) {
            self.codec = ok[0].into();
        }
        self.profile = self.profile.min(PROFILES - 1);
        self
    }

    /// Sin reencodear no se cambia nada; si un recorte obliga a hacerlo, sale
    /// un archivo normal con el codec elegido.
    pub fn plain(self) -> VideoOut {
        let codec = if self.pro() { "h264".to_string() } else { self.codec };
        VideoOut { container: legacy_container(&codec).into(), codec, ..Default::default() }
    }

    /// Codecs de edicion: van por CPU, con perfil en vez de CQ y audio PCM.
    pub fn pro(&self) -> bool {
        matches!(self.codec.as_str(), "prores" | "dnxhr")
    }

    pub fn rate(&self) -> f64 {
        if self.speed > 0.0 { self.speed } else { 1.0 }
    }

    pub fn label(&self) -> String {
        let codec = match self.codec.as_str() {
            "hevc" => "H.265",
            "av1" => "AV1",
            "vp9" => "VP9",
            "prores" => "ProRes",
            "dnxhr" => "DNxHR",
            _ => "H.264",
        };
        let container = if self.container == "webm" { "WebM".to_string() } else { self.container.to_uppercase() };
        let mut parts = vec![codec.to_string(), container];
        if let Some(f) = self.fps {
            parts.push(format!("{f} fps"));
        }
        if self.rate() != 1.0 {
            parts.push(format!("{}x", self.rate()));
        }
        parts.join(", ")
    }

    /// Cadena de filtros de video. `src_fps` es la cadencia del original: al
    /// cambiar la velocidad se conserva (a 2x, un video de 60 fps daria 120).
    fn video_filters(&self, src_fps: Option<&str>) -> Vec<String> {
        let mut f = Vec::new();
        if let Some(h) = self.height {
            // Limita el lado corto y nunca amplia; siempre medidas pares.
            f.push(format!(
                "scale=w='if(gt(iw,ih),-2,trunc(min({h},iw)/2)*2)':h='if(gt(iw,ih),trunc(min({h},ih)/2)*2,-2)'"
            ));
        }
        if self.rate() != 1.0 {
            f.push(format!("setpts=PTS/{}", self.rate()));
        }
        match (self.fps, src_fps) {
            (Some(n), _) => f.push(format!("fps={n}")),
            (None, Some(src)) if self.rate() != 1.0 => f.push(format!("fps={src}")),
            _ => {}
        }
        f
    }

    /// Codificador de video con sus filtros.
    pub fn video_args(&self, ffmpeg: &Path, vendor: &str, cq: i32, src_fps: Option<&str>) -> Vec<String> {
        let mut args = match self.codec.as_str() {
            "prores" => {
                let n = ["0", "1", "2", "3", "4"][self.profile];
                let pix = if self.profile == 4 { "yuv444p10le" } else { "yuv422p10le" };
                strs(&["-c:v", "prores_ks", "-profile:v", n, "-vendor", "apl0", "-pix_fmt", pix])
            }
            "dnxhr" => {
                let (name, pix) = [
                    ("dnxhr_lb", "yuv422p"),
                    ("dnxhr_sq", "yuv422p"),
                    ("dnxhr_hq", "yuv422p"),
                    ("dnxhr_hqx", "yuv422p10le"),
                    ("dnxhr_444", "yuv444p10le"),
                ][self.profile];
                strs(&["-c:v", "dnxhd", "-profile:v", name, "-pix_fmt", pix])
            }
            codec => media::video_encoder_args(ffmpeg, vendor, codec, cq),
        };
        let filters = self.video_filters(src_fps).join(",");
        if !filters.is_empty() {
            // VAAPI ya trae su propio -vf: los nuestros van delante.
            match args.iter().position(|a| a == "-vf") {
                Some(i) => args[i + 1] = format!("{filters},{}", args[i + 1]),
                None => args.extend(["-vf".to_string(), filters]),
            }
        }
        // Sin esta etiqueta, los equipos de Apple no abren el H.265.
        if self.codec == "hevc" && matches!(self.container.as_str(), "mp4" | "mov") {
            args.extend(strs(&["-tag:v", "hvc1"]));
        }
        args
    }

    pub fn audio_args(&self, bitrate: &str, norm: bool) -> Vec<String> {
        let mut f = Vec::new();
        if self.rate() != 1.0 {
            f.push(format!("atempo={}", self.rate()));
        }
        if norm {
            // loudnorm sale a 192 kHz
            f.push("loudnorm,aresample=48000".to_string());
        }
        let mut args = Vec::new();
        if !f.is_empty() {
            args.extend(["-af".to_string(), f.join(",")]);
        }
        if self.pro() {
            args.extend(strs(&["-c:a", "pcm_s16le"]));
            return args;
        }
        let kbps = if !bitrate.is_empty() && bitrate.chars().all(|c| c.is_ascii_digit()) { bitrate } else { "192" };
        args.extend(["-c:a".into(), if self.container == "webm" { "libopus" } else { "aac" }.into(), "-b:a".into(), format!("{kbps}k")]);
        args
    }

    /// Se puede guardar la imagen sin convertirla: no se pide ningun cambio y
    /// la calidad es la de fabrica (mover el CQ es pedir otra).
    pub fn asks_nothing(&self, cq: i32) -> bool {
        cq == STANDARD_CQ && self.rate() == 1.0 && self.fps.is_none() && !self.pro()
    }

    /// El original ya es lo que se pidio.
    pub fn keeps_video(&self, src: &Streams, cq: i32) -> bool {
        self.asks_nothing(cq)
            && src.video == self.codec
            && self.height.is_none_or(|h| src.short > 0 && src.short <= h)
            // H.264 de 10 bits o 4:4:4: casi ningun equipo lo reproduce.
            && (self.codec != "h264" || matches!(src.pix.as_str(), "yuv420p" | "yuvj420p"))
    }

    pub fn keeps_audio(&self, codec: &str, bitrate: &str, norm: bool) -> bool {
        !norm && bitrate.is_empty() && self.rate() == 1.0 && !self.pro() && match self.container.as_str() {
            "webm" => matches!(codec, "opus" | "vorbis"),
            "mkv" => matches!(codec, "aac" | "opus"),
            _ => codec == "aac",
        }
    }

    pub fn copy_video_args(&self) -> Vec<String> {
        let mut args = strs(&["-c:v", "copy"]);
        if self.codec == "hevc" && matches!(self.container.as_str(), "mp4" | "mov") {
            args.extend(strs(&["-tag:v", "hvc1"]));
        }
        args
    }

    pub fn mux_args(&self) -> Vec<String> {
        if matches!(self.container.as_str(), "mp4" | "mov") { strs(&["-movflags", "+faststart"]) } else { vec![] }
    }
}

/// Codec de subtitulos que entiende cada contenedor.
pub fn subtitle_codec(ext: &str) -> Option<&'static str> {
    match ext {
        "mp4" | "mov" | "m4v" => Some("mov_text"),
        "mkv" => Some("srt"),
        "webm" => Some("webvtt"),
        _ => None,
    }
}

/// Ajusta los tiempos de un .srt al recorte y la velocidad del video. Lo que
/// queda fuera del recorte se quita.
pub fn retime_srt(text: &str, (start, end): (f64, Option<f64>), speed: f64) -> String {
    let secs = |t: &str| crate::jobs::parse_secs(&t.split_whitespace().next()?.replace(',', "."));
    let stamp = |t: f64| {
        let ms = ((t - start).max(0.0) * 1000.0 / speed).round() as u64;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    let (mut out, mut n) = (String::with_capacity(text.len()), 0);
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    for block in text.split("\n\n") {
        let mut lines = block.trim_matches('\n').lines().skip_while(|l| !l.contains("-->"));
        let Some((a, b)) = lines.next().and_then(|l| l.split_once("-->")).and_then(|(a, b)| Some((secs(a)?, secs(b)?))) else { continue };
        if b <= start || end.is_some_and(|e| a >= e) {
            continue;
        }
        n += 1;
        out.push_str(&format!("{n}\n{} --> {}\n", stamp(a), stamp(end.map_or(b, |e| b.min(e)))));
        lines.for_each(|l| {
            out.push_str(l);
            out.push('\n');
        });
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(container: &str, codec: &str) -> VideoOut {
        VideoOut { container: container.into(), codec: codec.into(), ..Default::default() }
    }

    #[test]
    fn invalid_combinations_are_fixed() {
        assert_eq!(out("mov", "av1").valid().codec, "h264");
        assert_eq!(out("webm", "h264").valid().codec, "vp9");
        assert_eq!(out("mkv", "vp9").valid().codec, "vp9");
        // ajustes guardados antes de elegir contenedor
        assert_eq!(out("", "vp9").valid().container, "webm");
        assert_eq!(out("", "hevc").valid().container, "mp4");
        assert_eq!(out("mov", "prores").plain().label(), "H.264, MP4");
    }

    #[test]
    fn subtitles_follow_speed_and_trim() {
        let s = "1\r\n00:00:02,000 --> 00:01:05,500\r\nHola --> mundo\r\n\r\n2\n00:02:00,000 --> 00:02:03,000\nfin\n";
        assert!(retime_srt(s, (0.0, None), 2.0).starts_with("1\n00:00:01,000 --> 00:00:32,750\nHola --> mundo\n\n2\n00:01:00,000"));
        assert_eq!(retime_srt(s, (60.0, Some(100.0)), 1.0), "1\n00:00:00,000 --> 00:00:05,500\nHola --> mundo\n\n");
        assert_eq!(retime_srt(s, (110.0, Some(121.0)), 1.0), "1\n00:00:10,000 --> 00:00:11,000\nfin\n\n");
    }

    /// Codifica de verdad cada combinacion por CPU. Necesita ffmpeg:
    /// LIQUIDCAT_FFMPEG=... LIQUIDCAT_CLIP=... cargo test -- --ignored
    #[test]
    #[ignore]
    fn every_combination_encodes() {
        let (ff, clip) = (std::env::var("LIQUIDCAT_FFMPEG").unwrap(), std::env::var("LIQUIDCAT_CLIP").unwrap());
        let vendor = std::env::var("LIQUIDCAT_VENDOR").unwrap_or("cpu".into());
        let dir = std::env::temp_dir().join(format!("liquidcat-formatos-{vendor}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bad = Vec::new();
        for c in CONTAINERS {
            for v in codecs_for(c) {
                for change in [false, true] {
                    let mut o = out(c, v);
                    o.profile = if change { 4 } else { 2 };
                    if change {
                        o.height = Some(480);
                        o.fps = (*v != "h264").then_some(25);
                        o.speed = 1.5;
                    }
                    let file = dir.join(format!("{v}-{change}.{c}"));
                    let r = std::process::Command::new(&ff)
                        .args(["-v", "error", "-y", "-i", &clip])
                        .args(o.video_args(Path::new(&ff), &vendor, 30, Some("30/1")))
                        .args(o.audio_args("128", change))
                        .args(["-sn", "-dn"])
                        .args(o.mux_args())
                        .arg(&file)
                        .output()
                        .unwrap();
                    let len = media::probe_duration(&Path::new(&ff).with_file_name(format!("ffprobe{}", crate::util::EXE)), &file).unwrap_or(0.0);
                    println!("{} {len:.2}s ok={}", file.display(), r.status.success());
                    let want = if change { 2.0 } else { 3.0 };
                    if !r.status.success() || (len - want).abs() > 0.25 {
                        bad.push(format!("{c}/{v}/{change}: {len} {}", String::from_utf8_lossy(&r.stderr)));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn nothing_is_converted_without_need() {
        let src = |v: &str, a: &str| Streams { video: v.into(), pix: "yuv420p".into(), short: 1080, audio: a.into() };
        let h264 = VideoOut { container: "mp4".into(), codec: "h264".into(), ..Default::default() };
        assert!(h264.keeps_video(&src("h264", ""), 23));
        assert!(!h264.keeps_video(&src("av1", ""), 23));
        assert!(!h264.keeps_video(&src("h264", ""), 28));
        assert!(!h264.keeps_video(&Streams { pix: "yuv420p10le".into(), ..src("h264", "") }, 23));
        for v in [VideoOut { speed: 2.0, ..h264.clone() }, VideoOut { fps: Some(30), ..h264.clone() }, VideoOut { height: Some(720), ..h264.clone() }] {
            assert!(!v.keeps_video(&src("h264", ""), 23));
        }
        assert!(VideoOut { height: Some(1080), ..h264.clone() }.keeps_video(&src("h264", ""), 23));
        assert!(h264.keeps_audio("aac", "", false) && !h264.keeps_audio("opus", "", false));
        assert!(!h264.keeps_audio("aac", "192", false) && !h264.keeps_audio("aac", "", true));
        for (v, a, ext) in [("h264", "aac", "mp4"), ("av1", "aac", "mp4"), ("av1", "opus", "webm"), ("vp9", "opus", "webm"), ("vp9", "aac", "mkv"), ("h264", "opus", "mkv")] {
            assert_eq!(container_for(&src(v, a), a), ext);
        }
    }
}
