//! Vidrio al estilo Liquid Glass: linea de luz fina en el canto, cristal mas
//! claro junto al borde (ahi es donde dobla lo que tiene detras) y sombra
//! suave. Se calcula una vez por tema y escala en una textura pequena; `Glass`
//! (ui/widgets.slint) la reparte en esquinas, lados y centro, asi sirve para
//! paneles de cualquier tamano sin coste por cuadro.
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};

/// Aire alrededor del panel para la sombra, en px logicos.
pub const MARGIN: f32 = 14.0;
/// Franja central que se estira, en px fisicos.
const MIDDLE: usize = 4;

/// Distancia al borde de un rectangulo redondeado (negativa dentro). Con
/// `n` = 2 la esquina es un arco de circulo; algo mas da la curva continua de
/// Apple, que entra en el lado recto sin que se note el empalme.
fn distance(x: f32, y: f32, half: f32, r: f32, n: f32) -> f32 {
    let (qx, qy) = (x.abs() - half + r, y.abs() - half + r);
    let (ax, ay) = (qx.max(0.0), qy.max(0.0));
    let corner = if n == 2.0 { ax.hypot(ay) } else { (ax.powf(n) + ay.powf(n)).powf(1.0 / n) };
    corner + qx.max(qy).min(0.0) - r
}

pub struct Shape {
    pub radius: f32,
    /// Cuanto entra la esquina en el panel (en una pildora, su radio).
    pub inner: f32,
    /// Exponente de la curva de la esquina (ver `distance`).
    pub curve: f32,
    /// Color y opacidad del cristal; sin el, solo el canto y la sombra.
    pub fill: Option<(Color, f32)>,
}

fn pixels(shape: &Shape, scale: f32, light: bool) -> (Vec<u8>, usize) {
    let corner = ((MARGIN + shape.inner) * scale).round() as usize;
    let side = corner * 2 + MIDDLE;
    let mid = side as f32 / 2.0;
    let half = mid - (MARGIN * scale).round();
    let r = (shape.radius * scale).min(half);
    let sd = |x: f32, y: f32| distance(x, y, half, r, shape.curve);
    let mut out = Vec::with_capacity(side * side * 4);
    for py in 0..side {
        for px in 0..side {
            let (x, y) = (px as f32 + 0.5 - mid, py as f32 + 0.5 - mid);
            // La curva continua no es una distancia exacta: se corrige con su pendiente.
            let e = 0.5;
            let d = sd(x, y);
            let (nx, ny) = (sd(x + e, y) - sd(x - e, y), sd(x, y + e) - sd(x, y - e));
            let l = nx.hypot(ny).max(1e-6);
            let d = if shape.curve == 2.0 { d } else { d / l.max(0.5) };
            let inside = (0.5 - d).clamp(0.0, 1.0);
            let depth = (-d).max(0.0) / scale;

            // sombra: ancha y suave, algo caida hacia abajo
            let s = sd(x, y - 4.0 * scale).max(0.0) / scale;
            let t = (1.0 - s / (MARGIN - 4.0)).clamp(0.0, 1.0);
            let shadow = if light { 0.10 } else { 0.20 } * t * t;

            // cristal: casi transparente en el canto y con su tinte dentro
            let k = (depth / 11.0).min(1.0);
            let body = shape.fill.map_or(0.0, |(_, a)| a * (0.52 + 0.48 * k * k * (3.0 - 2.0 * k)));

            // linea de luz: viva arriba a la izquierda, su reflejo abajo a la
            // derecha, y casi nada en las otras dos esquinas
            let dot = (nx * -0.60 + ny * -0.80) / l;
            let lit = dot.abs().powi(4) * if dot > 0.0 { 1.0 } else { 0.72 };
            let line = (1.55 - depth).clamp(0.0, 1.0);
            let soft = (-depth / 2.6).exp();
            let (base, peak) = if light { (0.40, 0.55) } else { (0.10, 0.66) };
            let shine = line * (base + peak * lit) + soft * 0.07 * lit;

            // luz sobre cristal sobre sombra
            let glass = shape.fill.map_or([0.0; 3], |(c, _)| [c.red() as f32, c.green() as f32, c.blue() as f32]);
            let (white, tint) = (shine * inside, body * inside);
            let tint = tint * (1.0 - white);
            let black = shadow * (1.0 - inside);
            let alpha = white + tint + black;
            for g in glass {
                out.push(if alpha > 0.0 { ((255.0 * white + g * tint) / alpha).round() as u8 } else { 255 });
            }
            out.push((alpha * 255.0).round() as u8);
        }
    }
    (out, side)
}

pub fn plate(shape: Shape, scale: f32, light: bool) -> Image {
    let (px, side) = pixels(&shape, scale, light);
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px, side as u32, side as u32))
}

/// Fondo sin video: manchas muy suaves con los colores del tema, para que el
/// vidrio tenga algo detras. (color, centro x, centro y, tamano)
pub fn ambient(base: Color, spots: &[(Color, f32, f32, f32)]) -> Image {
    const W: usize = 96;
    const H: usize = 64;
    let mut out = Vec::with_capacity(W * H * 4);
    for y in 0..H {
        for x in 0..W {
            let (u, v) = ((x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32);
            let mut c = [base.red() as f32, base.green() as f32, base.blue() as f32];
            for (s, cx, cy, size) in spots {
                let t = (-((u - cx).powi(2) + ((v - cy) * 0.68).powi(2)) / (size * size)).exp();
                for (a, b) in c.iter_mut().zip([s.red(), s.green(), s.blue()]) {
                    *a += (b as f32 - *a) * t;
                }
            }
            out.extend([c[0].round() as u8, c[1].round() as u8, c[2].round() as u8, 255]);
        }
    }
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&out, W as u32, H as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rim_is_symmetric_and_clear_in_the_middle() {
        let (px, side) = pixels(&Shape { radius: 18.0, inner: 26.0, curve: 2.6, fill: None }, 1.25, false);
        let at = |x: usize, y: usize| px[(y * side + x) * 4 + 3];
        // el centro no tapa nada y las esquinas exteriores estan vacias
        assert_eq!(at(side / 2, side / 2), 0);
        assert_eq!(at(0, 0), 0);
        // simetrica respecto a la diagonal de la luz solo en los lados: la
        // sombra es igual a izquierda y derecha
        for y in 0..side {
            assert!(at(3, y).abs_diff(at(side - 4, y)) <= 1);
        }
        // la franja central es constante: se puede estirar
        for y in 0..side {
            assert!(at(side / 2 - 1, y).abs_diff(at(side / 2, y)) <= 1);
        }
    }
}
