//! Placa de vidrio del lanzador (solo Windows): una ventana aparte, con
//! transparencia por pixel, que dibuja el cristal, su canto y la sombra. La
//! ventana de la app va encima, metida en la placa y midiendo solo lo que
//! ocupa el contenido, con el mismo cristal de fondo: no se nota el empalme.
//!
//! El cristal deja ver el escritorio desenfocado y, en el canto, lo dobla como
//! una lente. Para eso se toma una imagen del escritorio justo antes de abrir;
//! vive en memoria mientras dura el lanzador y no se guarda en ningun sitio.
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{POINT, SIZE};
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
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub struct Picture {
    w: usize,
    h: usize,
    px: Vec<Rgb>,
}

impl Picture {
    pub fn from_rgba(px: &[u8], w: usize, h: usize) -> Picture {
        Picture { w, h, px: px.chunks_exact(4).map(|c| [c[0] as f32, c[1] as f32, c[2] as f32]).collect() }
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
                    if pass % 2 == 0 { l * w + i } else { i * w + l }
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

    fn at(&self, x: f32, y: f32, blur: f32) -> Rgb {
        let (x, y) = (x - self.x as f32, y - self.y as f32);
        let soft = self.soft.at(x / DOWN as f32, y / DOWN as f32);
        if blur >= 1.0 {
            return soft;
        }
        let (cx, cy) = ((x - 0.5).clamp(0.0, self.w as f32 - 1.0), (y - 0.5).clamp(0.0, self.h as f32 - 1.0));
        let (x0, y0) = (cx as usize, cy as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let p = |x: usize, y: usize| {
            let i = (y * self.w + x) * 4;
            [self.sharp[i + 2] as f32, self.sharp[i + 1] as f32, self.sharp[i] as f32]
        };
        let (fx, fy) = (cx - x0 as f32, cy - y0 as f32);
        let sharp = mix(mix(p(x0, y0), p(x1, y0), fx), mix(p(x0, y1), p(x1, y1), fx), fy);
        mix(sharp, soft, blur)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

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

/// Imagen de la placa (BGRA premultiplicado) y su tamano, con la sombra.
pub struct Frame {
    pub px: Vec<u8>,
    pub w: usize,
    pub h: usize,
    pub x: i32,
    pub y: i32,
    pad: usize,
}

/// `open`: 0 lanzador, 1 ventana completa (el cristal se vuelve opaco).
pub fn draw(desk: &Desk, look: &Look, r: Rect, open: f32) -> Frame {
    let s = look.scale;
    let pad = (MARGIN * s).round() as usize;
    let (iw, ih) = (r.w.round() as usize, r.h.round() as usize);
    let (w, h) = (iw + 2 * pad, ih + 2 * pad);
    let (ox, oy) = (r.x.round() as i32, r.y.round() as i32);
    let (hx, hy) = (iw as f32 / 2.0, ih as f32 / 2.0);
    let radius = (look.radius + (8.0 - look.radius) * open) * s;
    let radius = if look.hard.is_some() { 0.0 } else { radius.min(hx).min(hy) };
    // Esquina de curva continua, como las de Apple.
    const N: f32 = 2.4;
    let sd = move |x: f32, y: f32| {
        let (qx, qy) = (x.abs() - hx + radius, y.abs() - hy + radius);
        let c = if qx > 0.0 && qy > 0.0 { (qx.powf(N) + qy.powf(N)).powf(1.0 / N) } else { qx.max(qy) };
        c - radius
    };
    let bevel = (24.0 * s).min(hy * 0.8);
    let mut px = vec![0u8; w * h * 4];
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
    let rows = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (t, chunk) in px.chunks_mut(rows * w * 4).enumerate() {
            scope.spawn(move || {
                for (i, out) in chunk.chunks_exact_mut(4).enumerate() {
                    let (cx, cy) = ((i % w) as f32 + 0.5 - pad as f32, (t * rows + i / w) as f32 + 0.5 - pad as f32);
                    let (x, y) = (cx - hx, cy - hy);
                    let d = sd(x, y);
                    if let Some((line, width, shade)) = look.hard {
                        let c = if d < 0.0 {
                            Some(if d > -width * s { line } else { look.panel })
                        } else {
                            (sd(x - 5.0 * s, y - 5.0 * s) < 0.0).then_some(shade)
                        };
                        if let Some(c) = c {
                            out.copy_from_slice(&[c[2] as u8, c[1] as u8, c[0] as u8, 255]);
                        }
                        continue;
                    }
                    // ---- sombra: una de contacto y otra ancha, caida
                    let shadow = if d > -1.0 {
                        let (near, far) = (sd(x, y - 2.0 * s).max(0.0) / s, sd(x, y - 10.0 * s).max(0.0) / s);
                        let fall = |v: f32, r: f32| smooth(1.0 - v / r).powi(2);
                        (0.20 * fall(near, 10.0) + 0.34 * fall(far, 33.0)) * if look.light { 0.6 } else { 1.0 }
                    } else {
                        0.0
                    };
                    if d >= 1.0 {
                        out[3] = (shadow * 255.0) as u8;
                        continue;
                    }
                    // ---- cristal
                    let k = (-d / bevel).clamp(0.0, 1.0);
                    let (mut nx, mut ny, mut slope) = (0.0, 0.0, 1.0);
                    if k < 1.0 {
                        nx = sd(x + 0.5, y) - sd(x - 0.5, y);
                        ny = sd(x, y + 0.5) - sd(x, y - 0.5);
                        slope = nx.hypot(ny).max(1e-3);
                        nx /= slope;
                        ny /= slope;
                    }
                    let (gx, gy) = (ox as f32 + cx, oy as f32 + cy);
                    let mut g = if k < 1.0 {
                        // La lente: junto al canto se ve lo de mas adentro,
                        // comprimido; cada color se dobla un poco distinto.
                        let bend = (1.0 - (1.0 - (1.0 - k).powi(2)).max(0.0).sqrt()) * bevel * 2.4;
                        let blur = 0.72 + 0.28 * smooth(k * 1.6);
                        let see = |f: f32, c: usize| desk.at(gx - nx * bend * f, gy - ny * bend * f, blur)[c];
                        [see(0.96, 0), see(1.0, 1), see(1.04, 2)]
                    } else {
                        desk.at(gx, gy, 1.0)
                    };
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
                    g = mix(g, full, open);

                    // ---- luz en el canto: fina y nitida, viva en dos esquinas
                    let depth = (-d / slope).max(0.0) / s;
                    if k < 1.0 {
                        let dot = nx * -0.60 + ny * -0.80;
                        let lit = dot.abs().powi(3) * if dot > 0.0 { 1.0 } else { 0.75 };
                        let line = (1.5 - depth).clamp(0.0, 1.0);
                        let inner = (-((depth - 2.6) / 1.6).powi(2)).exp();
                        let wash = (-depth / 5.0).exp();
                        let shine = line * (0.16 + 0.74 * lit) + 0.10 * inner * lit + 0.10 * wash * lit;
                        // el lado contrario a la luz se oscurece un poco por dentro
                        let dark = 0.16 * wash * (1.0 - lit) * (1.0 - line);
                        g = mix(g, [0.0; 3], dark * (1.0 - open));
                        g = mix(g, [255.0; 3], (shine * (1.0 - 0.7 * open)).min(0.95));
                    }
                    let cover = (0.5 - d / slope).clamp(0.0, 1.0);
                    let alpha = cover + shadow * (1.0 - cover);
                    // tramado: sin el, los degradados suaves salen a bandas
                    let n = ((i % w * 7 + (t * rows + i / w) * 13) % 16) as f32 / 16.0 - 0.5;
                    for (o, c) in out.iter_mut().zip([g[2], g[1], g[0]]) {
                        *o = ((c + n) * cover).clamp(0.0, alpha * 255.0) as u8;
                    }
                    out[3] = (alpha * 255.0).round() as u8;
                }
            });
        }
    });
    Frame { px, w, h, x: ox - pad as i32, y: oy - pad as i32, pad }
}

impl Frame {
    /// El trozo de cristal que queda debajo de la ventana de la app.
    pub fn inside(&self, inset: usize) -> slint::Image {
        let o = self.pad + inset;
        let (w, h) = (self.w - 2 * o, self.h - 2 * o);
        let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(w as u32, h as u32);
        for (y, row) in buf.make_mut_slice().chunks_exact_mut(w).enumerate() {
            let from = ((y + o) * self.w + o) * 4;
            for (p, c) in row.iter_mut().zip(self.px[from..].chunks_exact(4)) {
                *p = slint::Rgb8Pixel::new(c[2], c[1], c[0]);
            }
        }
        slint::Image::from_rgb8(buf)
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
                class.as_ptr(), class.as_ptr().add(6), WS_POPUP, 0, 0, 1, 1,
                std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(),
            )
        };
        (!h.is_null()).then_some(Window(h))
    }

    /// Pinta un cuadro y coloca la ventana, todo de una vez.
    pub fn show(&self, f: &Frame, opacity: u8) {
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            if let Some((b, bits)) = bitmap(screen, f.w as i32, f.h as i32) {
                std::ptr::copy_nonoverlapping(f.px.as_ptr(), bits, f.px.len());
                let old = SelectObject(dc, b);
                let (at, size, zero) = (POINT { x: f.x, y: f.y }, SIZE { cx: f.w as i32, cy: f.h as i32 }, POINT { x: 0, y: 0 });
                let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: opacity, AlphaFormat: AC_SRC_ALPHA as u8 };
                UpdateLayeredWindow(self.0, screen, &at, &size, dc, &zero, 0, &blend, ULW_ALPHA);
                SelectObject(dc, old);
                DeleteObject(b);
            }
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
    }

    /// Solo cambia la opacidad (barato: no se vuelve a pintar).
    pub fn fade(&self, opacity: u8) {
        unsafe {
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: opacity, AlphaFormat: AC_SRC_ALPHA as u8 };
            UpdateLayeredWindow(self.0, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null(), 0, &blend, ULW_ALPHA);
        }
    }

    pub fn hide(&self) {
        unsafe { ShowWindow(self.0, SW_HIDE) };
    }

    /// Se coloca justo detras de `after` (o delante de todo con null).
    pub fn stack(&self, after: *mut c_void) {
        unsafe { SetWindowPos(self.0, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}
