//! Placa de vidrio del lanzador (solo Windows): una ventana aparte, con
//! transparencia por pixel, que dibuja el cristal, su canto y la sombra. La
//! ventana de la app va encima, metida en la placa y midiendo solo lo que
//! ocupa el contenido, con el mismo cristal de fondo: no se nota el empalme.
//!
//! El cristal deja ver el escritorio desenfocado y, en el canto, lo dobla como
//! una lente. Para eso se toma una imagen del escritorio justo antes de abrir;
//! vive en memoria mientras dura el lanzador y no se guarda en ningun sitio.
//!
//! Va en su propia caja para compilarla siempre optimizada: pinta cada pixel.
#![cfg(windows)]
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{POINT, SIZE};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

type Rgb = [f32; 3];
/// Aire para la sombra alrededor de la placa, en px logicos.
const MARGIN: f32 = 44.0;
/// El desenfoque trabaja a un cuarto de tamano.
const DOWN: usize = 4;

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn luma(c: Rgb) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
/// Esquina de curva continua, como las de Apple: (x^N + y^N)^(1/N). Solo
/// depende de la proporcion entre los dos, asi que sale de una tabla (con
/// potencias, las esquinas costaban mas que todo lo demas junto).
fn corner(x: f32, y: f32) -> f32 {
    const N: f32 = 2.4;
    const SIZE: usize = 256;
    static TABLE: std::sync::OnceLock<[f32; SIZE + 2]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| std::array::from_fn(|i| (1.0 + (i as f32 / SIZE as f32).powf(N)).powf(1.0 / N)));
    let (a, b) = if x > y { (x, y) } else { (y, x) };
    let r = b / a * SIZE as f32;
    let i = r as usize;
    a * (table[i] + (table[i + 1] - table[i]) * (r - i as f32))
}
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone)]
pub struct Picture {
    w: usize,
    h: usize,
    px: Vec<Rgb>,
}

impl Picture {
    pub fn from_rgba(px: &[u8], w: usize, h: usize) -> Picture {
        Picture {
            w,
            h,
            px: px.chunks_exact(4).map(|c| [c[0] as f32, c[1] as f32, c[2] as f32]).collect(),
        }
    }

    /// Color en un punto cualquiera, interpolado.
    fn at(&self, x: f32, y: f32) -> Rgb {
        let (x, y) = ((x - 0.5).clamp(0.0, self.w as f32 - 1.0), (y - 0.5).clamp(0.0, self.h as f32 - 1.0));
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |x: usize, y: usize| self.px[y * self.w + x];
        mix(mix(p(x0, y0), p(x1, y0), fx), mix(p(x0, y1), p(x1, y1), fx), fy)
    }

    /// Tres pasadas de caja en cada eje: casi un desenfoque gaussiano.
    fn blur(&mut self, r: usize) {
        for pass in 0..6 {
            let (n, lines) = if pass % 2 == 0 { (self.w, self.h) } else { (self.h, self.w) };
            let w = self.w;
            let mut out = self.px.clone();
            for l in 0..lines {
                let id = |i: isize| {
                    let i = i.clamp(0, n as isize - 1) as usize;
                    if pass % 2 == 0 {
                        l * w + i
                    } else {
                        i * w + l
                    }
                };
                let r = r as isize;
                let mut sum = [0f32; 3];
                for i in -r..=r {
                    let c = self.px[id(i)];
                    (0..3).for_each(|j| sum[j] += c[j]);
                }
                for i in 0..n as isize {
                    out[id(i)] = sum.map(|v| v / (2 * r + 1) as f32);
                    let (a, b) = (self.px[id(i + r + 1)], self.px[id(i - r)]);
                    (0..3).for_each(|j| sum[j] += a[j] - b[j]);
                }
            }
            self.px = out;
        }
    }
}

/// El escritorio al abrir: nitido (para el canto) y desenfocado.
pub struct Desk {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    sharp: Vec<u8>,
    soft: Picture,
}

fn bitmap(dc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
    unsafe {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h; // de arriba abajo
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let b = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        (!b.is_null() && !bits.is_null()).then_some((b, bits as *mut u8))
    }
}

impl Desk {
    pub fn capture() -> Option<Desk> {
        unsafe {
            let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
            let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
            if w < 64 || h < 64 {
                return None;
            }
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let made = bitmap(screen, w, h);
            let mut sharp = Vec::new();
            if let Some((b, bits)) = made {
                let old = SelectObject(dc, b);
                if BitBlt(dc, 0, 0, w, h, screen, x, y, SRCCOPY) != 0 {
                    GdiFlush();
                    sharp = std::slice::from_raw_parts(bits, (w * h * 4) as usize).to_vec();
                }
                SelectObject(dc, old);
                DeleteObject(b);
            }
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            if sharp.is_empty() {
                return None;
            }
            let (w, h) = (w as usize, h as usize);
            let (sw, sh) = (w / DOWN, h / DOWN);
            let mut px = Vec::with_capacity(sw * sh);
            for by in 0..sh {
                for bx in 0..sw {
                    // basta una muestra de cada dos: despues se desenfoca
                    let mut s = [0u32; 3];
                    for dy in [0, 2] {
                        for dx in [0, 2] {
                            let i = ((by * DOWN + dy) * w + bx * DOWN + dx) * 4;
                            (0..3).for_each(|j| s[j] += sharp[i + 2 - j] as u32);
                        }
                    }
                    px.push(s.map(|v| v as f32 / 4.0));
                }
            }
            let mut soft = Picture { w: sw, h: sh, px };
            soft.blur(2);
            Some(Desk { x, y, w, h, sharp, soft })
        }
    }

    /// Desenfocado, en coordenadas de pantalla.
    fn soft(&self, x: f32, y: f32) -> Rgb {
        self.soft.at((x - self.x as f32) / DOWN as f32, (y - self.y as f32) / DOWN as f32)
    }

    /// Un solo color, nitido.
    fn sharp(&self, x: f32, y: f32, channel: usize) -> f32 {
        let (x, y) = (x - self.x as f32, y - self.y as f32);
        let (cx, cy) = ((x - 0.5).clamp(0.0, self.w as f32 - 1.0), (y - 0.5).clamp(0.0, self.h as f32 - 1.0));
        let (x0, y0) = (cx as usize, cy as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let p = |x: usize, y: usize| self.sharp[(y * self.w + x) * 4 + 2 - channel] as f32;
        let (fx, fy) = (cx - x0 as f32, cy - y0 as f32);
        let (a, b) = (p(x0, y0), p(x0, y1));
        let (a, b) = (a + (p(x1, y0) - a) * fx, b + (p(x1, y1) - b) * fx);
        a + (b - a) * fy
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone)]
pub struct Look {
    pub panel: Rgb,
    /// Los colores del tema, difuminados (los mismos del fondo de la app).
    pub ambient: Option<Picture>,
    /// Neo Brutalist no lleva cristal: borde (color y grosor) y sombra solida.
    pub hard: Option<(Rgb, f32, Rgb)>,
    pub light: bool,
    pub radius: f32,
    pub scale: f32,
    /// Miniatura difuminada del video y cuanto se nota (0-1).
    pub video: Option<(Picture, f32)>,
}

/// Lo que la app tiene pintado (RGBA), para fundirlo con el cristal.
pub struct Content {
    pub px: Vec<u8>,
    pub w: usize,
    pub h: usize,
}

/// El canto en un punto: hacia donde mira, cuanto dobla y cuanta luz lleva.
#[derive(Clone, Copy, Default)]
struct Edge {
    k: f32,
    nx: f32,
    ny: f32,
    bend: f32,
    blur: f32,
    shine: f32,
    dark: f32,
    shadow: f32,
    cover: f32,
}

struct Layer<'a> {
    c: &'a Content,
    /// Esquina en la placa, y pixeles del contenido por cada pixel de placa.
    x: f32,
    y: f32,
    k: f32,
    alpha: f32,
}

impl Layer<'_> {
    fn over(&self, g: Rgb, cx: f32, cy: f32) -> Rgb {
        let (x, y) = ((cx - self.x) * self.k, (cy - self.y) * self.k);
        let (w, h) = (self.c.w, self.c.h);
        if x < 0.0 || y < 0.0 || x >= w as f32 || y >= h as f32 {
            return g;
        }
        // Sin filtrar: solo se escala mientras se mueve, y al llegar encaja 1:1.
        let i = (y as usize * w + x as usize) * 4;
        let v = &self.c.px[i..i + 3];
        let c = [v[0] as f32, v[1] as f32, v[2] as f32];
        mix(g, c, self.alpha)
    }
}

/// Mapa de bits donde se pinta la placa (BGRA premultiplicado). Se reserva una
/// vez con el tamano mayor y se reutiliza en cada cuadro.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    /// Capacidad.
    cw: usize,
    ch: usize,
    /// Lo pintado: tamano con la sombra, posicion y aire.
    w: usize,
    h: usize,
    x: i32,
    y: i32,
    pad: usize,
}

impl Canvas {
    /// Para placas de hasta `w` x `h` px.
    pub fn new(w: f32, h: f32, scale: f32) -> Option<Canvas> {
        let pad = 2 * (MARGIN * scale).round() as usize;
        let (cw, ch) = (w.round() as usize + pad, h.round() as usize + pad);
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let Some((bmp, bits)) = bitmap(dc, cw as i32, ch as i32) else {
                DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bmp);
            Some(Canvas {
                dc,
                bmp,
                old,
                bits,
                cw,
                ch,
                w: 0,
                h: 0,
                x: 0,
                y: 0,
                pad: 0,
            })
        }
    }

    /// Caben placas de `w` x `h` px con esta escala.
    pub fn fits(&self, w: f32, h: f32, scale: f32) -> bool {
        let pad = 2 * (MARGIN * scale).round() as usize;
        w.round() as usize + pad <= self.cw && h.round() as usize + pad <= self.ch
    }

    fn px(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.cw * self.ch * 4) }
    }

    /// Copia en `out` (RGB) el cristal que queda debajo de la ventana de la
    /// app, metida `inset` px. Las medidas las da `inside_size`.
    pub fn inside(&self, inset: usize, out: &mut [u8]) {
        let o = self.pad + inset;
        let (w, _) = self.inside_size(inset);
        for (y, row) in out.chunks_exact_mut(w * 3).enumerate() {
            let from = ((y + o) * self.cw + o) * 4;
            for (p, c) in row.chunks_exact_mut(3).zip(self.px()[from..].chunks_exact(4)) {
                p.copy_from_slice(&[c[2], c[1], c[0]]);
            }
        }
    }

    pub fn inside_size(&self, inset: usize) -> (usize, usize) {
        let o = 2 * (self.pad + inset);
        (self.w - o, self.h - o)
    }

    pub fn draw(&mut self, desk: &Desk, look: &Look, r: Rect) {
        self.paint(desk, look, r, 0.0, &[]);
    }

    /// `open`: 0 lanzador, 1 ventana completa (el cristal se vuelve opaco).
    fn paint(&mut self, desk: &Desk, look: &Look, r: Rect, open: f32, layers: &[Layer]) {
        let s = look.scale;
        let pad = (MARGIN * s).round() as usize;
        // Nunca mas grande que el lienzo, pase lo que pase con las medidas.
        let (iw, ih) = ((r.w.round() as usize).min(self.cw.saturating_sub(2 * pad)), (r.h.round() as usize).min(self.ch.saturating_sub(2 * pad)));
        let (w, h) = ((iw + 2 * pad).min(self.cw), (ih + 2 * pad).min(self.ch));
        let (ox, oy) = (r.x.round() as i32, r.y.round() as i32);
        let (hx, hy) = (iw as f32 / 2.0, ih as f32 / 2.0);
        let radius = (look.radius + (8.0 - look.radius) * open) * s;
        let radius = if look.hard.is_some() { 0.0 } else { radius.min(hx).min(hy) };
        // Esquina de curva continua, como las de Apple.
        let sd = move |x: f32, y: f32| {
            let (qx, qy) = (x.abs() - hx + radius, y.abs() - hy + radius);
            let c = if qx > 0.0 && qy > 0.0 { corner(qx, qy) } else { qx.max(qy) };
            c - radius
        };
        let bevel = (24.0 * s).min(hy * 0.8);
        // Dentro del canto todo es suave: se calcula cada GRID px y se interpola.
        const GRID: usize = 8;
        let glass = move |mut g: Rgb, cx: f32, cy: f32, k: f32| {
            let l = luma(g);
            g = g.map(|v| (l + (v - l) * 1.2).clamp(0.0, 255.0));
            let spot = |v: &Picture| v.at(cx / iw as f32 * v.w as f32, cy / ih as f32 * v.h as f32);
            let (mut tint, mut full) = (look.panel, look.panel);
            if let Some(v) = &look.ambient {
                let c = spot(v);
                tint = mix(tint, c, 0.50);
                full = mix(full, c, 0.34);
            }
            if let Some((v, a)) = &look.video {
                let c = spot(v);
                g = mix(g, c, 0.34 * a);
                full = mix(full, c, 0.46 * a);
            }
            // Que el texto se lea sobre cualquier escritorio: en temas
            // oscuros se contiene lo claro, y en los claros lo oscuro.
            let l = if look.light { 255.0 - luma(g) } else { luma(g) };
            let q = 1.0 / (1.0 + (l / 105.0).powi(2)).sqrt();
            let held = if look.light { g.map(|v| 255.0 - (255.0 - v) * q) } else { g.map(|v| v * q) };
            g = mix(g, held, 0.45 + 0.35 * smooth(k));
            // El mismo tinte en toda la pieza: cargado en el centro parecia una
            // mancha solida flotando dentro del canto.
            g = mix(g, tint, 0.24);
            // brillo suave del cristal, mas vivo arriba
            let top = 1.0 - (cy / ih as f32).clamp(0.0, 1.0);
            g = mix(g, [255.0; 3], if look.light { 0.10 } else { 0.035 + 0.055 * top * top });
            mix(g, full, open)
        };
        // Geometria y luz del canto en un punto.
        let edge = move |x: f32, y: f32| {
            let d = sd(x, y);
            // sombra: una de contacto y otra ancha, caida
            let shadow = if d > -1.0 {
                let (near, far) = (sd(x, y - 2.0 * s).max(0.0) / s, sd(x, y - 10.0 * s).max(0.0) / s);
                let fall = |v: f32, r: f32| smooth(1.0 - v / r).powi(2);
                (0.20 * fall(near, 10.0) + 0.34 * fall(far, 33.0)) * if look.light { 0.6 } else { 1.0 }
            } else {
                0.0
            };
            let k = (-d / bevel).clamp(0.0, 1.0);
            let mut e = Edge {
                k,
                shadow,
                cover: 1.0,
                ..Edge::default()
            };
            if d >= 1.0 {
                e.cover = 0.0;
            } else if k < 1.0 {
                let (nx, ny) = (sd(x + 0.5, y) - sd(x - 0.5, y), sd(x, y + 0.5) - sd(x, y - 0.5));
                let slope = nx.hypot(ny).max(1e-3);
                (e.nx, e.ny) = (nx / slope, ny / slope);
                e.cover = (0.5 - d / slope).clamp(0.0, 1.0);
                e.bend = (1.0 - (1.0 - (1.0 - k).powi(2)).max(0.0).sqrt()) * bevel * 2.4;
                e.blur = 0.72 + 0.28 * smooth(k * 1.6);
                // luz en el canto: fina y nitida, viva en dos esquinas
                let depth = (-d / slope).max(0.0) / s;
                let dot = e.nx * -0.60 + e.ny * -0.80;
                let lit = dot.abs().powi(3) * if dot > 0.0 { 1.0 } else { 0.75 };
                let line = (1.5 - depth).clamp(0.0, 1.0);
                let inner = (-((depth - 2.6) / 1.6).powi(2)).exp();
                let wash = (-depth / 5.0).exp();
                e.shine = line * (0.16 + 0.74 * lit) + 0.10 * inner * lit + 0.10 * wash * lit;
                // el lado contrario a la luz se oscurece un poco por dentro
                e.dark = 0.16 * wash * (1.0 - lit) * (1.0 - line);
            }
            e
        };
        // Creciendo ya no se dobla nada en el canto: no se llega a ver y es lo mas caro.
        let moving = open > 0.02;
        let mixed_at = |m: &[Rgb], cx: f32| {
            let u = cx.max(0.0) / GRID as f32;
            let c = (u as usize).min(m.len() - 2);
            mix(m[c], m[c + 1], u - c as f32)
        };
        let core = move |cx: f32, cy: f32| glass(desk.soft(ox as f32 + cx, oy as f32 + cy), cx, cy, 1.0);
        let cw = self.cw;
        let px = unsafe { std::slice::from_raw_parts_mut(self.bits, cw * h * 4) };
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
        // Por franjas y a demanda: las del canto cuestan mucho mas que las del centro.
        const ROWS: usize = 24;
        let work = std::sync::Mutex::new(px.chunks_mut(ROWS * cw * 4).enumerate());
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let columns = iw / GRID + 2;
                    // Dos filas de la rejilla, y cual es la de arriba.
                    let line = |j: usize| (0..columns).map(|i| core((i * GRID) as f32, (j * GRID) as f32)).collect::<Vec<Rgb>>();
                    let mut sides: Vec<Option<Edge>> = Vec::new();
                    let mut band = (usize::MAX, Vec::new(), Vec::new());
                    let mut mixed = vec![[0f32; 3]; columns];
                    loop {
                        let Some((t, chunk)) = work.lock().unwrap().next() else { break };
                        for (ly, row) in chunk.chunks_exact_mut(cw * 4).enumerate() {
                            let py = t * ROWS + ly;
                            let mut row_edge: Option<Edge> = None;
                            let cy = py as f32 + 0.5 - pad as f32;
                            let y = cy - hy;
                            // Tramo de la fila que esta dentro del canto.
                            let flat = if look.hard.is_some() || y.abs() > hy - bevel {
                                0.0
                            } else if y.abs() <= hy - radius {
                                hx - bevel
                            } else {
                                hx - radius.max(bevel)
                            };
                            let (from, to) = if flat > 1.0 {
                                ((pad as f32 + hx - flat).ceil() as usize, (pad as f32 + hx + flat).floor() as usize)
                            } else {
                                (0, 0)
                            };
                            if to > from || moving {
                                let j = cy.clamp(0.0, ih as f32) as usize / GRID;
                                if band.0 != j {
                                    let top = if band.0.wrapping_add(1) == j { std::mem::take(&mut band.2) } else { line(j) };
                                    band = (j, top, line(j + 1));
                                }
                                let f = (cy.max(0.0) / GRID as f32 - j as f32).min(1.0);
                                for (m, (a, b)) in mixed.iter_mut().zip(band.1.iter().zip(&band.2)) {
                                    *m = mix(*a, *b, f);
                                }
                            }
                            // El centro, por celdas de la rejilla: el compilador lo hace de varios en varios.
                            let mut i = from;
                            while i < to {
                                let c = (i - pad) / GRID;
                                let end = ((c + 1) * GRID + pad).min(to);
                                let (a, b) = (mixed[c], mixed[c + 1]);
                                let step = [0, 1, 2].map(|j| (b[j] - a[j]) / GRID as f32);
                                let base = (i - pad - c * GRID) as f32 + 0.5;
                                for (n, out) in row[i * 4..end * 4].chunks_exact_mut(4).enumerate() {
                                    let u = base + n as f32;
                                    let mut g = [a[0] + step[0] * u, a[1] + step[1] * u, a[2] + step[2] * u];
                                    for l in layers {
                                        g = l.over(g, (i + n - pad) as f32 + 0.5, cy);
                                    }
                                    let d = (((i + n) * 7 + py * 13) % 16) as f32 / 16.0;
                                    // En rango por construccion: colores de 0 a 255.
                                    let v = g.map(|v| unsafe { (v + d).min(255.0).to_int_unchecked::<i32>() as u8 });
                                    out.copy_from_slice(&[v[2], v[1], v[0], 255]);
                                }
                                i = end;
                            }
                            for i in (0..from).chain(to.max(from)..w) {
                                let out: &mut [u8] = &mut row[i * 4..i * 4 + 4];
                                let cx = i as f32 + 0.5 - pad as f32;
                                let n = ((i * 7 + py * 13) % 16) as f32 / 16.0 - 0.5;

                                let x = cx - hx;
                                let d = sd(x, y);
                                if let Some((line, width, shade)) = look.hard {
                                    let c = if d < 0.0 {
                                        Some(if d > -width * s { line } else { layers.iter().fold(look.panel, |g, l| l.over(g, cx, cy)) })
                                    } else {
                                        (sd(x - 5.0 * s, y - 5.0 * s) < 0.0).then_some(shade)
                                    };
                                    out.copy_from_slice(&c.map_or([0; 4], |c| [c[2] as u8, c[1] as u8, c[0] as u8, 255]));
                                    continue;
                                }
                                // En los tramos rectos el canto solo depende de la fila
                                // o de la columna: se calcula una vez.
                                let e = if x.abs() <= hx - radius {
                                    *row_edge.get_or_insert_with(|| edge(x, y))
                                } else if y.abs() + 11.0 * s <= hy - radius {
                                    if sides.is_empty() {
                                        sides = vec![None; w];
                                    }
                                    *sides[i].get_or_insert_with(|| edge(x, y))
                                } else {
                                    edge(x, y)
                                };
                                let Edge { k, nx, ny, shadow, cover, .. } = e;
                                if cover <= 0.0 {
                                    out.copy_from_slice(&[0, 0, 0, (shadow * 255.0) as u8]);
                                    continue;
                                }
                                // ---- cristal
                                let (gx, gy) = (ox as f32 + cx, oy as f32 + cy);
                                let g = if moving {
                                    mixed_at(&mixed, cx)
                                } else if k < 1.0 {
                                    // La lente: junto al canto se ve lo de mas adentro,
                                    // comprimido; cada color se dobla un poco distinto.
                                    let soft = desk.soft(gx - nx * e.bend, gy - ny * e.bend);
                                    let see = |f: f32, c: usize| {
                                        let v = desk.sharp(gx - nx * e.bend * f, gy - ny * e.bend * f, c);
                                        v + (soft[c] - v) * e.blur
                                    };
                                    [see(0.96, 0), see(1.0, 1), see(1.04, 2)]
                                } else {
                                    desk.soft(gx, gy)
                                };
                                let g = if moving { g } else { glass(g, cx, cy, k) };
                                let mut g = layers.iter().fold(g, |g, l| l.over(g, cx, cy));
                                g = mix(g, [0.0; 3], e.dark * (1.0 - open));
                                g = mix(g, [255.0; 3], (e.shine * (1.0 - open)).min(0.95));
                                let alpha = cover + shadow * (1.0 - cover);
                                // tramado (n): sin el, los degradados suaves salen a bandas
                                for (o, c) in out.iter_mut().zip([g[2], g[1], g[0]]) {
                                    *o = ((c + n) * cover).clamp(0.0, alpha * 255.0) as u8;
                                }
                                out[3] = (alpha * 255.0).round() as u8;
                            }
                        }
                    }
                });
            }
        });
        (self.w, self.h, self.x, self.y, self.pad) = (w, h, ox - pad as i32, oy - pad as i32, pad);
    }
}

// Se pinta desde un solo hilo a la vez: pasa de uno a otro, no se comparte.
unsafe impl Send for Canvas {}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// La ventana que muestra la placa. No recibe clics ni foco.
pub struct Window(*mut c_void);

impl Window {
    pub fn new() -> Option<Window> {
        let class: Vec<u16> = "Static\0".encode_utf16().collect();
        let h = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                class.as_ptr().add(6),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        (!h.is_null()).then_some(Window(h))
    }

    /// Pinta un cuadro y coloca la ventana, todo de una vez.
    pub fn show(&self, f: &Canvas) {
        self.show_at(f, 255);
    }

    fn show_at(&self, f: &Canvas, opacity: u8) {
        unsafe {
            GdiFlush();
            let (at, size, zero) = (POINT { x: f.x, y: f.y }, SIZE { cx: f.w as i32, cy: f.h as i32 }, POINT { x: 0, y: 0 });
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: opacity,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(self.0, std::ptr::null_mut(), &at, &size, f.dc, &zero, 0, &blend, ULW_ALPHA);
        }
    }

    /// Solo cambia la opacidad (barato: no se vuelve a pintar).
    pub fn fade(&self, opacity: u8) {
        unsafe {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: opacity,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                0,
                &blend,
                ULW_ALPHA,
            );
        }
    }

    pub fn hide(&self) {
        unsafe { ShowWindow(self.0, SW_HIDE) };
    }

    /// Se coloca justo detras de `after` (o delante de todo con null).
    // Es un identificador de ventana: Windows lo comprueba, aqui no se lee.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn stack(&self, after: *mut c_void) {
        unsafe { SetWindowPos(self.0, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

enum Msg {
    Content(Option<Content>),
    Placed,
}

/// Placa que crece hasta la ventana completa. Va en su propio hilo, con su
/// propia ventana: montar la interfaz grande ocupa el de la app y la
/// animacion se trababa justo al empezar.
pub struct Growth(Sender<Msg>);

/// Pantalla principal: ancho, alto y escala (empieza siempre en 0, 0).
pub fn screen() -> (f32, f32, f32) {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut dx, mut dy) = (96, 96);
        GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (GetSystemMetrics(SM_CXSCREEN) as f32, GetSystemMetrics(SM_CYSCREEN) as f32, dx as f32 / 96.0)
    }
}

/// Cuanto dura la entrada de la barra, en ms.
const ENTER: f32 = 340.0;
/// Lo que se pasa de largo en el rebote.
const OVER: f32 = 0.018;

/// La barra entra con un rebote en su propio hilo, mientras la app prepara la
/// tarjeta grafica (medio segundo en el que no se veia nada).
pub struct Entrance {
    window: Window,
    work: std::thread::JoinHandle<(Desk, Canvas)>,
}

impl Entrance {
    /// `room`: ancho y alto mayores que tendra la placa.
    pub fn start(desk: Desk, look: Look, to: Rect, room: (f32, f32)) -> Option<Entrance> {
        let window = Window::new()?;
        let mut canvas = Canvas::new(room.0 * (1.0 + OVER) + 4.0, room.1 * (1.0 + OVER) + 4.0, look.scale)?;
        let at = move |t: f32| {
            // sube, se pasa un poco y vuelve
            let k = 1.0 - (1.0 - t).powi(3) * (1.0 - 0.12 * t) + OVER * (t * std::f32::consts::PI).sin() * t;
            let k = 0.90 + 0.10 * k;
            let (w, h) = (to.w * k, to.h * k);
            Rect { x: to.x + (to.w - w) / 2.0, y: to.y + (to.h - h) / 2.0, w, h }
        };
        canvas.draw(&desk, &look, at(0.0));
        window.show_at(&canvas, 0);
        unsafe { SetWindowPos(window.0, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
        // Solo UpdateLayeredWindow desde el otro hilo: no espera a este, que
        // estara ocupado.
        let handle = window.0 as usize;
        let work = std::thread::spawn(move || {
            let window = std::mem::ManuallyDrop::new(Window(handle as *mut c_void));
            let since = Instant::now();
            loop {
                let t = (since.elapsed().as_secs_f32() * 1000.0 / ENTER).min(1.0);
                canvas.draw(&desk, &look, if t < 1.0 { at(t) } else { to });
                window.show_at(&canvas, (255.0 * smooth(t * 2.6)) as u8);
                if t >= 1.0 {
                    return (desk, canvas);
                }
                unsafe { DwmFlush() };
            }
        });
        Some(Entrance { window, work })
    }

    /// Espera a que termine de entrar y devuelve todo para seguir.
    pub fn finish(self) -> Option<(Desk, Canvas, Window)> {
        let (desk, canvas) = self.work.join().ok()?;
        Some((desk, canvas, self.window))
    }
}

const GROW: f32 = 420.0;

impl Growth {
    /// Lo que se vera en la ventana completa: aparece mientras crece.
    pub fn content(&self, c: Option<Content>) {
        let _ = self.0.send(Msg::Content(c));
    }

    /// La ventana ya esta debajo: la placa se desvanece y termina.
    pub fn placed(&self) {
        let _ = self.0.send(Msg::Placed);
    }
}

/// Empieza a crecer de `from` a `to`. Vuelve cuando el primer cuadro ya esta en
/// pantalla. `old` es el contenido de la barra, metido `inset` px; `arrived`
/// avisa de que la ventana puede ocupar su sitio.
pub fn grow(desk: Desk, look: Look, from: Rect, to: Rect, old: Option<Content>, inset: f32, arrived: impl FnOnce() + Send + 'static) -> Growth {
    let (tx, rx) = std::sync::mpsc::channel();
    let (ready, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let big = (from.w.max(to.w), from.h.max(to.h));
        let (Some(win), Some(mut canvas)) = (Window::new(), Canvas::new(big.0, big.1, look.scale)) else {
            return arrived();
        };
        let mut fresh: Option<(Content, Instant)> = None;
        let mut answered = false;
        let mut start = Instant::now();
        let mut first = true;
        loop {
            pump();
            if let Ok(Msg::Content(c)) = rx.try_recv() {
                answered = true;
                fresh = c.map(|c| (c, Instant::now()));
            }
            let ms = start.elapsed().as_secs_f32() * 1000.0;
            let t = spring(ms / GROW);
            let l = |a: f32, b: f32| a + (b - a) * t;
            let rect = Rect {
                x: l(from.x, to.x),
                y: l(from.y, to.y),
                w: l(from.w, to.w),
                h: l(from.h, to.h),
            };
            let shown = fresh.as_ref().map_or(0.0, |(_, at)| smooth(at.elapsed().as_secs_f32() / 0.20));
            let gone = smooth(ms / 150.0);
            let mut layers = Vec::new();
            if let (Some(c), true) = (&old, gone < 1.0) {
                layers.push(Layer {
                    c,
                    x: ((rect.w - c.w as f32) / 2.0).round(),
                    y: inset,
                    k: 1.0,
                    alpha: 1.0 - gone,
                });
            }
            if let (Some((c, _)), true) = (&fresh, shown > 0.0) {
                let k = c.w as f32 / rect.w.round();
                layers.push(Layer { c, x: 0.0, y: 0.0, k, alpha: shown });
            }
            canvas.paint(&desk, &look, rect, t * t, &layers);
            win.show(&canvas);
            if first {
                first = false;
                unsafe { SetWindowPos(win.0, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
                let _ = ready.send(());
                start = Instant::now();
            }
            unsafe { DwmFlush() };
            let settled = if fresh.is_some() { shown >= 1.0 } else { answered || ms > 1500.0 };
            if ms >= GROW && settled {
                break;
            }
        }
        arrived();
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(2) {
            pump();
            match rx.recv_timeout(Duration::from_millis(4)) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) | Ok(Msg::Content(_)) => {}
                _ => break,
            }
        }
        // Un respiro para que la ventana salga ya pintada debajo.
        (0..3).for_each(|_| unsafe {
            DwmFlush();
        });
        let since = Instant::now();
        loop {
            let t = since.elapsed().as_secs_f32() / 0.12;
            win.fade((255.0 * (1.0 - t.min(1.0))) as u8);
            if t >= 1.0 {
                break;
            }
            pump();
            unsafe { DwmFlush() };
        }
    });
    let _ = wait.recv_timeout(Duration::from_millis(500));
    Growth(tx)
}

/// Muelle sin rebote: arranca suave y se posa despacio.
pub fn spring(t: f32) -> f32 {
    const W: f32 = 8.0;
    let at = |t: f32| 1.0 - (1.0 + W * t) * (-W * t).exp();
    at(t.clamp(0.0, 1.0)) / at(1.0)
}

/// Atiende los mensajes de las ventanas de este hilo.
fn pump() {
    unsafe {
        let mut m: MSG = std::mem::zeroed();
        while PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lo que tarda un cuadro de la animacion: `cargo test -- --ignored --nocapture frame_time`
    #[test]
    #[ignore]
    fn frame_time() {
        let t = std::time::Instant::now();
        let desk = Desk::capture().unwrap();
        println!("escritorio {:?}", t.elapsed());
        let pic = || Picture {
            w: 96,
            h: 64,
            px: vec![[90.0, 80.0, 120.0]; 96 * 64],
        };
        let look = Look {
            panel: [30.0; 3],
            ambient: Some(pic()),
            hard: None,
            light: false,
            radius: 34.0,
            scale: 1.25,
            video: Some((pic(), 1.0)),
        };
        let ui = Content {
            px: vec![120; 1475 * 1000 * 4],
            w: 1475,
            h: 1000,
        };
        let mut canvas = Canvas::new(1475.0, 1000.0, 1.25).unwrap();
        for (w, h) in [(800.0, 85.0), (800.0, 440.0), (1180.0, 800.0), (1475.0, 1000.0)] {
            let layers = [Layer {
                c: &ui,
                x: 0.0,
                y: 0.0,
                k: 1475.0 / w,
                alpha: 0.5,
            }];
            for l in [&layers[..0], &layers[..]] {
                let t = std::time::Instant::now();
                for _ in 0..20 {
                    canvas.paint(&desk, &look, Rect { x: 200.0, y: 40.0, w, h }, 0.5, l);
                }
                println!("{w}x{h} capas {}: {:?}", l.len(), t.elapsed() / 20);
            }
        }
    }
}
