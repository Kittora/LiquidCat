//! Tamano de la ventana y lanzador: en Windows la app abre como una barra
//! pequena para pegar el enlace, que crece hasta la ventana completa.
//!
//! Mientras es barra, la ventana de la app mide solo lo que ocupa su contenido
//! y descansa sobre una placa de vidrio (plate.rs), que pone la forma, el canto
//! y la sombra. Antes se recortaba la ventana completa con SetWindowRgn: los
//! bordes salian dentados y Windows a veces pintaba gris lo recortado.
//! En Linux y macOS la app abre directamente completa.
use crate::{App, S};
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::ComponentHandle;
use std::time::Duration;

pub const SUPPORTED: bool = cfg!(windows);

const FULL_W: f64 = 1180.0;
const FULL_H: f64 = 800.0;

/// Posicion y tamano de la ventana completa, centrada en la pantalla.
fn full_rect(app: &App) -> Option<(winit::dpi::PhysicalPosition<i32>, winit::dpi::PhysicalSize<u32>)> {
    app.window()
        .with_winit_window(|w| {
            let m = w.primary_monitor().or_else(|| w.current_monitor())?;
            let (scale, screen, origin) = (m.scale_factor(), m.size(), m.position());
            let fw = (FULL_W * scale).min(screen.width as f64 * 0.94).round();
            let fh = (FULL_H * scale).min(screen.height as f64 * 0.93).round();
            // En vertical se centra en el area que deja libre la barra de tareas.
            let x = origin.x as f64 + (screen.width as f64 - fw) / 2.0;
            let y = origin.y as f64 + ((screen.height as f64 - 48.0 * scale - fh) / 2.0).max(0.0);
            Some((winit::dpi::PhysicalPosition::new(x.round() as i32, y.round() as i32), winit::dpi::PhysicalSize::new(fw as u32, fh as u32)))
        })
        .flatten()
}

/// Ventana completa desde el principio, sin lanzador.
fn open_full(app: &App) {
    app.set_grown(true);
    if let Some((pos, size)) = full_rect(app) {
        app.window().with_winit_window(|w| {
            let _ = w.request_inner_size(size);
            w.set_outer_position(pos);
        });
    }
}

#[cfg(windows)]
mod bar {
    use super::*;
    use crate::plate::{self, Desk, Look, Picture, Rect};
    use crate::Pal;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Cuanto entra la ventana de la app en la placa, en px logicos: lo justo
    /// para que sus esquinas rectas queden dentro de la curva.
    const INSET: f32 = 11.0;
    /// Media altura de la barra: capsula, como el buscador de Apple.
    const RADIUS: f32 = 34.0;
    const CARD_MS: f32 = 260.0;
    const GROW_MS: f32 = 340.0;
    const FADE_MS: f32 = 150.0;

    #[derive(Clone, Copy, PartialEq)]
    enum Step {
        Still,
        /// De barra a tarjeta (o al reves).
        Card,
        Grow,
        Fade,
    }

    struct Bar {
        desk: Desk,
        plate: plate::Window,
        main: *mut c_void,
        rect: Rect,
        from: Rect,
        to: Rect,
        step: Step,
        since: Instant,
        video: f32,
        timer: slint::Timer,
    }

    thread_local! {
        static DESK: RefCell<Option<Desk>> = const { RefCell::new(None) };
        static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    }

    fn hwnd(app: &App) -> Option<*mut c_void> {
        let h = app.window().window_handle();
        match h.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get() as *mut _),
            _ => None,
        }
    }

    pub fn capture() {
        DESK.with(|d| *d.borrow_mut() = Desk::capture());
    }

    /// winit conserva el marco del sistema aunque no se vea (sirve para la
    /// sombra y para acoplar la ventana). Como barra no debe haber ninguno.
    fn frame(hwnd: *mut c_void, on: bool) {
        const FRAME: isize = (WS_CAPTION | WS_THICKFRAME) as isize;
        unsafe {
            let old = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, if on { old | FRAME } else { old & !FRAME });
            // DWMWA_NCRENDERING_POLICY (2): 1 = sin marco de DWM, 0 = segun el
            // estilo. DWMWA_WINDOW_CORNER_PREFERENCE (33): 1 = rectas, 2 = redondas.
            for (key, value) in [(2, if on { 0i32 } else { 1 }), (33, if on { 2 } else { 1 })] {
                DwmSetWindowAttribute(hwnd, key, &value as *const _ as *const _, 4);
            }
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn look(app: &App, video: f32) -> Look {
        let (p, s) = (app.global::<Pal>(), app.global::<S>());
        let rgb = |c: slint::Color| [c.red() as f32, c.green() as f32, c.blue() as f32];
        let brutal = p.get_brutal();
        let panel = rgb(p.get_bg());
        let hard = brutal.then(|| (rgb(p.get_line_strong()), p.get_border_w().max(1.0), rgb(p.get_hard_panel())));
        let shows = s.get_bg_on() && s.get_pref_tint() && !brutal;
        let video = if shows { s.get_bg_image().to_rgba8().map(|b| (Picture::from_rgba(b.as_bytes(), b.width() as usize, b.height() as usize), video)) } else { None };
        let ambient = if brutal { None } else { p.get_ambient().to_rgba8().map(|b| Picture::from_rgba(b.as_bytes(), b.width() as usize, b.height() as usize)) };
        Look { panel, ambient, hard, light: panel.iter().sum::<f32>() > 3.0 * 140.0, radius: RADIUS, scale: app.window().scale_factor(), video }
    }

    impl Bar {
        fn inset(&self, app: &App) -> i32 {
            (INSET * app.window().scale_factor()).round() as i32
        }

        /// Placa y ventana juntas en `rect`.
        fn paint(&mut self, app: &App) {
            let f = plate::draw(&self.desk, &look(app, self.video), self.rect, 0.0);
            let i = self.inset(app);
            app.set_glass_bg(f.inside(i as usize));
            self.plate.show(&f, 255);
            let r = self.rect;
            unsafe {
                SetWindowPos(self.main, std::ptr::null_mut(), r.x.round() as i32 + i, r.y.round() as i32 + i, r.w.round() as i32 - 2 * i, r.h.round() as i32 - 2 * i, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }

        fn begin(&mut self, step: Step, to: Rect) {
            self.from = self.rect;
            self.to = to;
            self.step = step;
            self.since = Instant::now();
        }

        /// Un paso de la animacion. Devuelve true al terminar del todo.
        fn tick(&mut self, app: &App) -> bool {
            let ms = self.since.elapsed().as_secs_f32() * 1000.0;
            let ease = |t: f32| 1.0 - (1.0 - t.min(1.0)).powi(4);
            let between = |a: Rect, b: Rect, t: f32| Rect { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, w: a.w + (b.w - a.w) * t, h: a.h + (b.h - a.h) * t };
            match self.step {
                Step::Still => self.timer.stop(),
                Step::Card => {
                    let t = ms / CARD_MS;
                    self.rect = if t >= 1.0 { self.to } else { between(self.from, self.to, ease(t)) };
                    self.video = if app.global::<S>().get_bg_on() { ease(t) } else { 0.0 };
                    self.paint(app);
                    if t >= 1.0 {
                        self.step = Step::Still;
                    }
                }
                Step::Grow => {
                    let t = ms / GROW_MS;
                    self.rect = if t >= 1.0 { self.to } else { between(self.from, self.to, ease(t)) };
                    let f = plate::draw(&self.desk, &look(app, self.video), self.rect, ease(t).powi(2).min(1.0));
                    self.plate.show(&f, 255);
                    if t >= 1.0 {
                        // La ventana entra debajo de la placa, que se desvanece.
                        let r = self.to;
                        unsafe { SetWindowPos(self.main, std::ptr::null_mut(), r.x as i32, r.y as i32, r.w as i32, r.h as i32, SWP_NOZORDER | SWP_NOACTIVATE) };
                        self.plate.stack(std::ptr::null_mut());
                        self.step = Step::Fade;
                        self.since = Instant::now();
                    }
                }
                Step::Fade => {
                    // Unos milisegundos de margen: la ventana acaba de llegar.
                    let t = (ms - 30.0) / FADE_MS;
                    self.plate.fade((255.0 * (1.0 - t.clamp(0.0, 1.0))) as u8);
                    return t >= 1.0;
                }
            }
            false
        }
    }

    fn animate(app: &App) {
        let weak = app.as_weak();
        BAR.with(|b| {
            if let Some(bar) = b.borrow().as_ref() {
                bar.timer.start(slint::TimerMode::Repeated, Duration::from_millis(6), move || {
                    let Some(app) = weak.upgrade() else { return };
                    // Fuera del RefCell mientras trabaja: mover la ventana puede
                    // volver a entrar aqui con sus eventos.
                    let Some(mut bar) = BAR.with(|b| b.borrow_mut().take()) else { return };
                    if bar.tick(&app) {
                        // Se suelta en el siguiente giro: su temporizador es este.
                        bar.timer.stop();
                        slint::Timer::single_shot(Duration::ZERO, move || drop(bar));
                        app.invoke_grown_done();
                    } else {
                        BAR.with(|b| *b.borrow_mut() = Some(bar));
                    }
                });
            }
        });
    }

    fn centered(app: &App, around: (f32, f32), h: f32) -> Rect {
        let k = app.window().scale_factor();
        let (w, h) = ((app.get_bar_w() * k).round(), (h * k).round());
        Rect { x: (around.0 - w / 2.0).round(), y: (around.1 - h / 2.0).round(), w, h }
    }

    /// Muestra la barra. Devuelve false si aun no existe la ventana.
    pub fn open(app: &App) -> bool {
        let (Some(main), Some((pos, size))) = (hwnd(app), full_rect(app)) else { return false };
        let (Some(desk), Some(plate)) = (DESK.with(|d| d.borrow_mut().take()), plate::Window::new()) else {
            // Sin escritorio que mostrar no hay cristal: ventana completa.
            app.global::<S>().set_launch(2);
            open_full(app);
            return true;
        };
        frame(main, false);
        let mid = (pos.x as f32 + size.width as f32 / 2.0, pos.y as f32 + size.height as f32 / 2.0);
        let rect = centered(app, mid, app.get_bar_h());
        let mut bar = Bar { desk, plate, main, rect, from: rect, to: rect, step: Step::Still, since: Instant::now(), video: 0.0, timer: slint::Timer::default() };
        let i = bar.inset(app);
        // Primero toma su tamano fuera de la pantalla; entra ya dibujada.
        unsafe { SetWindowPos(main, std::ptr::null_mut(), 0, 0, rect.w as i32 - 2 * i, rect.h as i32 - 2 * i, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
        app.set_glass_bg(plate::draw(&bar.desk, &look(app, 0.0), rect, 0.0).inside(i as usize));
        let w = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(50), move || {
            if let Some(a) = w.upgrade() {
                bar.paint(&a);
                bar.plate.stack(bar.main);
                BAR.with(|b| *b.borrow_mut() = Some(bar));
                a.invoke_focus_link();
                changed(&a);
            }
        });
        true
    }

    /// La interfaz cambio de estado: barra, tarjeta o ventana completa.
    pub fn changed(app: &App) {
        let full = app.global::<S>().get_launch() == 2;
        let Some(mut bar) = BAR.with(|b| b.borrow_mut().take()) else { return };
        if !matches!(bar.step, Step::Grow | Step::Fade) {
            if full {
                if let Some((pos, size)) = full_rect(app) {
                    app.set_grown(true);
                    bar.begin(Step::Grow, Rect { x: pos.x as f32, y: pos.y as f32, w: size.width as f32, h: size.height as f32 });
                    // La ventana se prepara fuera de la pantalla mientras la
                    // placa crece hasta su sitio.
                    unsafe { SetWindowPos(bar.main, std::ptr::null_mut(), -20_000, -20_000, size.width as i32, size.height as i32, SWP_NOZORDER | SWP_NOACTIVATE) };
                    frame(bar.main, true);
                }
            } else {
                let mid = (bar.rect.x + bar.rect.w / 2.0, bar.rect.y + bar.rect.h / 2.0);
                let to = centered(app, mid, app.get_bar_h());
                bar.begin(Step::Card, to);
            }
        }
        BAR.with(|b| *b.borrow_mut() = Some(bar));
        animate(app);
    }

    /// El usuario arrastro la barra: la placa la sigue y muestra lo que hay
    /// debajo en el sitio nuevo.
    pub fn moved(app: &App) {
        let Some(mut bar) = BAR.with(|b| b.borrow_mut().take()) else { return };
        if bar.step == Step::Still {
            let i = bar.inset(app);
            let mut r: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetWindowRect(bar.main, &mut r) };
            let (x, y) = ((r.left - i) as f32, (r.top - i) as f32);
            if r.left > -10_000 && (x != bar.rect.x || y != bar.rect.y) {
                (bar.rect.x, bar.rect.y) = (x, y);
                bar.paint(app);
            }
        }
        BAR.with(|b| *b.borrow_mut() = Some(bar));
    }

    /// Al volver a la app, la placa sube con ella.
    /// Minimizada, se esconde: si no, se quedaria sola en la pantalla.
    pub fn raise() {
        BAR.with(|b| {
            if let Some(bar) = b.borrow().as_ref() {
                if unsafe { IsIconic(bar.main) } != 0 {
                    bar.plate.hide();
                } else if matches!(bar.step, Step::Still | Step::Card) {
                    bar.plate.stack(bar.main);
                }
            }
        });
    }
}

/// La ventana nace fuera de la pantalla y entra ya con su tamano y dibujada.
pub fn prepare(app: &App) {
    #[cfg(windows)]
    {
        app.window().set_position(slint::PhysicalPosition::new(-20_000, -20_000));
        if app.global::<S>().get_launch() != 2 {
            bar::capture();
        }
    }
    #[cfg(not(windows))]
    {
        app.global::<S>().set_launch(2);
        app.set_grown(true);
    }
}

/// La ventana se movio o recupero el foco.
pub fn window_event(app: &App, ev: &winit::event::WindowEvent) {
    #[cfg(windows)]
    match ev {
        winit::event::WindowEvent::Moved(_) => bar::moved(app),
        winit::event::WindowEvent::Focused(_) | winit::event::WindowEvent::Resized(_) => bar::raise(),
        _ => {}
    }
    #[cfg(not(windows))]
    let _ = (app, ev);
}

/// Prepara la ventana al arrancar. El identificador nativo no existe hasta que
/// corre el bucle de eventos, asi que se reintenta cada pocos milisegundos.
pub fn start(app: &App, ready: impl Fn(&App) + 'static) {
    #[cfg(windows)]
    app.on_launch_changed({
        let w = app.as_weak();
        move || {
            if let Some(a) = w.upgrade() {
                bar::changed(&a);
            }
        }
    });
    let timer = std::rc::Rc::new(slint::Timer::default());
    let (weak, t) = (app.as_weak(), timer.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1), move || {
        let Some(a) = weak.upgrade() else { return t.stop() };
        if full_rect(&a).is_none() {
            return;
        }
        t.stop();
        ready(&a);
        #[cfg(windows)]
        if a.global::<S>().get_launch() != 2 && bar::open(&a) {
            return;
        }
        open_full(&a);
    });
}
