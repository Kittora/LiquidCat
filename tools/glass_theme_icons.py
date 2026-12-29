"""Acabado Liquid Glass para los gatos de cada tema.

El cuerpo oscuro pasa a ser cristal tenido (deja ver el fondo), con el canto
iluminado desde arriba a la izquierda, un reflejo curvo en la cabeza y las
patas, y el contorno alisado. Ojos, boca y bigotes no se tocan.

Uso: python tools/glass_theme_icons.py <carpeta con los originales> assets/theme-icons
Los originales son los assets/theme-icons de la version 0.4.7.
Requiere Pillow y numpy.
"""
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np
from PIL import Image

SRC, DST = Path(sys.argv[1]), Path(sys.argv[2])
LIGHT = {"catppuccin-latte", "light", "neo-brutalist-light"}
K = 3  # se trabaja al triple y se reduce al final


def blur(a, r):
    """Desenfoque gaussiano separable (Pillow no lo hace con decimales)."""
    s = r * K
    n = int(s * 3) + 1
    k = np.exp(-np.arange(-n, n + 1) ** 2 / (2 * s * s))
    size = a.shape[0] + 2 * n
    f = np.fft.rfft(k / k.sum(), size)
    for _ in range(2):  # filas y luego columnas
        a = np.fft.irfft(np.fft.rfft(a, size, axis=1) * f, size, axis=1)[:, n:n + a.shape[1]].T
    return np.float32(a)


def step(a, lo, hi):
    t = np.clip((a - lo) / (hi - lo), 0, 1)
    return t * t * (3 - 2 * t)


def glass(path):
    src = Image.open(path).convert("RGBA")
    n = src.width
    big = np.asarray(src.resize((n * K, n * K), Image.LANCZOS), np.float32) / 255
    rgb, a = big[..., :3], big[..., 3]
    # contorno sin dientes: se suaviza y se vuelve a cortar
    shape = step(blur(a, 1.3), 0.34, 0.66)
    lum = rgb @ np.float32([0.2126, 0.7152, 0.0722])
    # interior oscuro = el cristal
    body = step(blur(1 - step(lum, 0.16, 0.42), 1.2), 0.25, 0.9) * shape
    # solo la cabeza: lo oscuro de patas, ojos y bolitas se queda como esta
    body *= step(blur(body, 13), 0.34, 0.62)
    # sobre fondo claro el cristal muy transparente se ve gris sucio
    light = path.stem in LIGHT
    see, lo, hi = (0.06, 0.20, 0.42) if light else (0.24, 0.12, 0.50)
    # color del propio borde, llevado hacia dentro
    w = a * step(lum, 0.25, 0.6)
    wide = np.maximum(blur(w, 34), 1e-9)
    hue = np.clip(np.stack([blur(rgb[..., i] * w, 34) / wide for i in range(3)], -1), 0, 1)
    grey = hue.mean(-1, keepdims=True)
    hue = np.clip(grey + (hue - grey) * 1.7, 0, 1)

    def facing(mask, r):
        """1 donde el canto mira a la luz (arriba a la izquierda), -1 al lado contrario."""
        gy, gx = np.gradient(blur(mask, r))
        return (gx * 0.45 + gy * 0.89) / (np.hypot(gx, gy) + 1e-6)

    # canto exterior: brillo nitido arriba, mas tenue abajo
    soft = blur(shape, 4)
    rim = np.clip(1 - np.abs(soft - 0.70) / 0.24, 0, 1) * shape
    lit = facing(shape, 6)
    # canto interior del cristal: la luz que entra y se dobla por dentro
    near = body * np.clip(1 - blur(body, 7), 0, 0.5) * 2
    lit_in = facing(body, 7)

    yy = np.linspace(0, 1, n * K)[:, None]
    tint = hue * (lo + hi * step(yy, 0.25, 0.85))[..., None]
    out = rgb * (1 - body[..., None] * 0.8) + tint * (body * 0.8)[..., None]
    # el contorno de color, mas vivo: a 40 px es lo que se ve
    out = out + (1 - out) * hue * ((0 if light else 0.30) * shape * (1 - body))[..., None]
    out = out + hue * (0.55 * near * np.clip(-lit_in, 0, 1))[..., None]
    shine = 0.92 * rim * np.clip(lit, 0, 1) ** 1.5 + 0.45 * rim * np.clip(-lit, 0, 1) ** 2
    shine = np.clip(shine + 0.42 * near * np.clip(lit_in, 0, 1) ** 1.5, 0, 1)
    out = np.clip(out, 0, 1)
    out = out + (1 - out) * shine[..., None]
    alpha = shape * (1 - see * body * (1 - near))
    # fuera de la silueta, el color vecino: asi al reducir no sale un halo
    out = np.where((shape > 0.02)[..., None], out, hue)
    res = np.dstack([out, alpha])
    res[..., :3] *= res[..., 3:]
    im = [Image.fromarray(np.float32(res[..., i]), "F").resize((n, n), Image.LANCZOS) for i in range(4)]
    res = np.stack([np.asarray(i) for i in im], -1)
    res[..., :3] /= np.maximum(res[..., 3:], 1e-3)
    return Image.fromarray((np.clip(res, 0, 1) * 255 + 0.5).astype(np.uint8), "RGBA")


def one(p):
    glass(p).save(DST / p.name, optimize=True)
    return p.name


if __name__ == "__main__":
    DST.mkdir(parents=True, exist_ok=True)
    with ProcessPoolExecutor(4) as pool:
        for name in pool.map(one, sorted(SRC.glob("*.png"))):
            print(name)
