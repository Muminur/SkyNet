//! The overlay on Windows: the model's drawings and the companion, drawn
//! with Direct2D into layered, click-through, topmost windows that never
//! take focus. One window spans the virtual desktop for the drawings
//! (redrawn on a change and while something fades or inks); a small one
//! carries the companion beside the pointer. A thread of its own owns them.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use skynet_client_core::draw::{Companion, Overlay, Placed, Scene, Shape};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory,
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, DestroyWindow, DispatchMessageW, GetCursorPos, GetSystemMetrics, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Result as WinResult, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::overlay_geom::{Flight, answer_spot, arrow_bend, arrow_head, ink_points, to_layer};

enum Msg {
    Update { scene: Scene, now: f64, companion: Companion, target: Option<(f64, f64)> },
    Quit,
}

/// The overlay the session draws on (`Client::set_overlay`).
pub struct WinOverlay {
    tx: Sender<Msg>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WinOverlay {
    pub fn start() -> Result<WinOverlay, String> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let thread = std::thread::Builder::new()
            .name("skynet-overlay".into())
            .spawn(move || match Painter::new() {
                Ok(p) => {
                    let _ = ready_tx.send(Ok(()));
                    p.run(rx);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        ready_rx.recv().map_err(|_| "the overlay did not start".to_string())??;
        Ok(WinOverlay { tx, thread: Some(thread) })
    }
}

impl Overlay for WinOverlay {
    fn update(&mut self, scene: &Scene, now: f64, companion: Companion, target: Option<(f64, f64)>) {
        let _ = self.tx.send(Msg::Update { scene: scene.clone(), now, companion, target });
    }
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Draw `scene` offscreen, `w` x `h` pixels from screen point (x, y), as
/// RGBA over a neutral backdrop (screenshots: nothing of the real screen).
pub fn render_rgba(scene: &Scene, now: f64, x: i32, y: i32, w: i32, h: i32) -> Result<Vec<u8>, String> {
    offscreen(x, y, w, h, |p, rt| {
        for item in &scene.items {
            draw_one(rt, &p.factory, &p.dwrite, &p.text, &p.bold, &p.round, item, now, x as f64, y as f64);
        }
    })
}

/// The badge beside the pointer, drawn offscreen like [`render_rgba`]:
/// [`BADGE`] pixels.
pub fn render_badge_rgba(companion: Companion) -> Result<Vec<u8>, String> {
    offscreen(0, 0, BADGE.0, BADGE.1, |p, rt| draw_badge(rt, &p.factory, &p.dwrite, &p.bold, companion))
}

fn offscreen(x: i32, y: i32, w: i32, h: i32, draw: impl Fn(&Painter, &ID2D1RenderTarget)) -> Result<Vec<u8>, String> {
    let p = Painter::new().map_err(|e| e.to_string())?;
    let mut layer = Layer::new(&p.factory, x, y, w, h).map_err(|e| e.to_string())?;
    // SAFETY: drawing into our own offscreen bitmap; nothing is shown.
    unsafe {
        let rt: &ID2D1RenderTarget = &layer.rt;
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.93, g: 0.94, b: 0.96, a: 1.0 }));
        draw(&p, rt);
        rt.EndDraw(None, None).map_err(|e| e.to_string())?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut info = info;
        let canvas = &mut layer.canvas;
        SelectObject(canvas.dc, canvas.old);
        let lines = windows::Win32::Graphics::Gdi::GetDIBits(canvas.dc, canvas.bitmap, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        canvas.old = SelectObject(canvas.dc, canvas.bitmap.into());
        if lines == 0 {
            return Err("no pixels".into());
        }
        for c in px.chunks_exact_mut(4) {
            c.swap(0, 2);
            c[3] = 255;
        }
        Ok(px)
    }
}

/// A window and what it is painted from, released when dropped, half made too.
#[derive(Default)]
struct Canvas {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: releasing what `Layer::new` made; what it did not is null.
        unsafe {
            if !self.old.is_invalid() {
                SelectObject(self.dc, self.old);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// A Direct2D target that draws into `dc`, whose bitmap is `w` x `h`.
fn target_for(factory: &ID2D1Factory, dc: HDC, w: i32, h: i32) -> WinResult<ID2D1DCRenderTarget> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    // SAFETY: a valid factory, DC and rectangle.
    unsafe {
        let rt = factory.CreateDCRenderTarget(&props)?;
        rt.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h })?;
        Ok(rt)
    }
}

/// Not in any picture of the screen: the model must see the app under the
/// badge, and the badge's own way across the screen is no change of it. For a
/// window that is not layered yet: Windows 10 and Server 2022 refuse it (error
/// 8) for one that gets its pixels from UpdateLayeredWindow, and keep what was
/// set before that. Windows before 10 2004 refuses it for any: the layer is
/// then in the pictures, as it always was.
fn keep_out_of_pictures(hwnd: HWND) {
    // SAFETY: our own window.
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
}

/// A layered window with its own bitmap and Direct2D target.
struct Layer {
    /// Dropped before the canvas it draws into.
    rt: ID2D1DCRenderTarget,
    canvas: Canvas,
    factory: ID2D1Factory,
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    shown: bool,
}

impl Layer {
    fn new(factory: &ID2D1Factory, x: i32, y: i32, w: i32, h: i32) -> WinResult<Layer> {
        // SAFETY: creating our own window, DC and bitmap; all released when
        // the canvas is dropped, on an error here too.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = w!("SkyNetOverlay");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc); // a second registration fails harmlessly
            let hwnd = CreateWindowExW(
                WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("SkyNet overlay"),
                WS_POPUP,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            let mut canvas = Canvas { hwnd, ..Default::default() };
            keep_out_of_pictures(hwnd);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
            let screen = GetDC(None);
            canvas.dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            canvas.bitmap = CreateDIBSection(Some(canvas.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            canvas.old = SelectObject(canvas.dc, canvas.bitmap.into());
            let rt = target_for(factory, canvas.dc, w, h)?;
            Ok(Layer { rt, canvas, factory: factory.clone(), w, h, x, y, shown: false })
        }
    }

    /// Paint with `f`, then put the bitmap on screen at (x, y). After a GPU
    /// reset Direct2D draws nothing with the old target (EndDraw says so): a
    /// new one is made and `f` painted again. False when that failed too: the
    /// screen keeps what it shows, and the caller tries again.
    fn paint(&mut self, x: i32, y: i32, f: impl Fn(&ID2D1RenderTarget)) -> bool {
        let draw = |rt: &ID2D1RenderTarget| {
            // SAFETY: drawing with a target bound to our own DC.
            unsafe {
                rt.BeginDraw();
                rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                f(rt);
                rt.EndDraw(None, None).is_ok()
            }
        };
        if !draw(&self.rt) {
            match target_for(&self.factory, self.canvas.dc, self.w, self.h) {
                Ok(rt) => self.rt = rt,
                Err(_) => return false,
            }
            if !draw(&self.rt) {
                return false;
            }
        }
        // SAFETY: our own DC and window.
        unsafe {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let pos = POINT { x, y };
            let size = SIZE { cx: self.w, cy: self.h };
            let src = POINT { x: 0, y: 0 };
            let put = UpdateLayeredWindow(
                self.canvas.hwnd,
                None,
                Some(&pos),
                Some(&size),
                Some(self.canvas.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if put.is_err() {
                return false;
            }
            if !self.shown {
                let _ = ShowWindow(self.canvas.hwnd, SW_SHOWNOACTIVATE);
                self.shown = true;
            }
            self.x = x;
            self.y = y;
        }
        true
    }

    /// Put what it shows already at (x, y).
    fn put(&mut self, x: i32, y: i32) {
        if (x, y) != (self.x, self.y) {
            // SAFETY: our own window.
            let moved =
                unsafe { SetWindowPos(self.canvas.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
            if moved.is_ok() {
                (self.x, self.y) = (x, y);
            }
        }
    }

    fn hide(&mut self) {
        if self.shown {
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(self.canvas.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    // SAFETY: the default handling for our plain popup windows.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The virtual desktop, `[x, y, w, h]` in physical pixels.
fn virtual_screen() -> [i32; 4] {
    // SAFETY: plain metrics.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        ]
    }
}

fn rgba(c: [u8; 4], alpha: f64) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c[0] as f32 / 255.0, g: c[1] as f32 / 255.0, b: c[2] as f32 / 255.0, a: (c[3] as f64 / 255.0 * alpha) as f32 }
}

fn pt(x: f64, y: f64) -> Vector2 {
    Vector2 { X: x as f32, Y: y as f32 }
}

struct Painter {
    factory: ID2D1Factory,
    text: IDWriteTextFormat,
    bold: IDWriteTextFormat,
    round: ID2D1StrokeStyle,
    dwrite: IDWriteFactory,
    drawings: Layer,
    buddy: Layer,
    /// What the badge's layer holds now.
    badge: Option<Companion>,
    #[cfg(test)]
    badges_painted: u32,
}

impl Painter {
    fn new() -> Result<Painter, String> {
        let e = |e: windows::core::Error| e.to_string();
        // SAFETY: factory creation and plain metrics.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(e)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(e)?;
            let format = |weight, size: f32| {
                dwrite.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
            };
            let text = format(DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0).map_err(e)?;
            text.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP).map_err(e)?;
            let bold = format(DWRITE_FONT_WEIGHT_BOLD, 13.0).map_err(e)?;
            let round = factory
                .CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES {
                        startCap: D2D1_CAP_STYLE_ROUND,
                        endCap: D2D1_CAP_STYLE_ROUND,
                        dashCap: D2D1_CAP_STYLE_ROUND,
                        lineJoin: D2D1_LINE_JOIN_ROUND,
                        ..Default::default()
                    },
                    None,
                )
                .map_err(e)?;
            let [vx, vy, vw, vh] = virtual_screen();
            let drawings = Layer::new(&factory, vx, vy, vw, vh).map_err(e)?;
            let buddy = Layer::new(&factory, 0, 0, BADGE.0, BADGE.1).map_err(e)?;
            Ok(Painter {
                factory,
                text,
                bold,
                round,
                dwrite,
                drawings,
                buddy,
                badge: None,
                #[cfg(test)]
                badges_painted: 0,
            })
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        let start = Instant::now();
        let clock = || start.elapsed().as_secs_f64();
        let (mut scene, mut offset) = (Scene::default(), 0.0);
        let mut companion = Companion::Idle;
        let mut flight = Flight::default();
        let mut dirty = true;
        loop {
            // SAFETY: a standard message pump for this thread's windows.
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            match rx.recv_timeout(Duration::from_millis(33)) {
                Ok(Msg::Quit) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(Msg::Update { scene: s, now, companion: c, target }) => {
                    scene = s;
                    offset = now - clock(); // session clock = ours + offset
                    companion = c;
                    if let Some(t) = target {
                        flight.go(t, clock());
                    }
                    dirty = true;
                }
                Err(_) => {}
            }
            let now = clock() + offset;
            let animating = scene.items.iter().any(|p| !p.drawing.keep && now - p.born > 5.0)
                || scene.items.iter().any(|p| matches!(p.drawing.shape, Shape::Pen { .. }) && now - p.born < 10.0);
            if dirty || animating {
                scene.prune(now);
                dirty = !self.paint_drawings(&scene, now);
            }
            self.paint_buddy(companion, &mut flight, clock());
        }
    }

    /// Whether the screen shows `scene` now ([`Layer::paint`]).
    fn paint_drawings(&mut self, scene: &Scene, now: f64) -> bool {
        if scene.items.is_empty() {
            self.drawings.hide();
            return true;
        }
        // A monitor came, went or moved: the layer follows the virtual
        // desktop, so drawings on any monitor (negative origins too) show.
        let v = virtual_screen();
        if [self.drawings.x, self.drawings.y, self.drawings.w, self.drawings.h] != v
            && let Ok(layer) = Layer::new(&self.factory, v[0], v[1], v[2], v[3])
        {
            self.drawings = layer;
        }
        let (ox, oy) = (self.drawings.x as f64, self.drawings.y as f64);
        let (x, y) = (self.drawings.x, self.drawings.y);
        let (factory, dwrite, text, bold, round) = (&self.factory, &self.dwrite, &self.text, &self.bold, &self.round);
        self.drawings.paint(x, y, |rt| {
            for p in &scene.items {
                draw_one(rt, factory, dwrite, text, bold, round, p, now, ox, oy);
            }
        })
    }

    fn paint_buddy(&mut self, companion: Companion, flight: &mut Flight, now: f64) {
        if companion == Companion::Idle && !flight.flying() {
            self.buddy.hide();
            return;
        }
        let mut cur = POINT::default();
        // SAFETY: reads the pointer position.
        unsafe {
            let _ = GetCursorPos(&mut cur);
        }
        let (bx, by) = flight.step((cur.x as f64, cur.y as f64), now);
        let (x, y) = (bx as i32 - 4, by as i32 - 4);
        // Looked at 30 times a second: painted only when it looks different.
        if self.buddy.shown && self.badge == Some(companion) {
            self.buddy.put(x, y);
            return;
        }
        let (factory, dwrite, bold) = (&self.factory, &self.dwrite, &self.bold);
        let painted = self.buddy.paint(x, y, |rt| draw_badge(rt, factory, dwrite, bold, companion));
        self.badge = painted.then_some(companion);
        #[cfg(test)]
        {
            self.badges_painted += 1;
        }
    }
}

/// The badge's layer, in pixels.
pub const BADGE: (i32, i32) = (260, 48);

/// The badge beside the pointer: the SkyNet logo, a dot on it for a state
/// worth a look, and the state in words.
fn draw_badge(rt: &ID2D1RenderTarget, factory: &ID2D1Factory, dwrite: &IDWriteFactory, bold: &IDWriteTextFormat, companion: Companion) {
    // SAFETY: drawing between BeginDraw and EndDraw on our target.
    unsafe {
        let _ = draw_mark(rt, factory, 4.0, 4.0, 28.0);
        let white = rt.CreateSolidColorBrush(&rgba([255, 255, 255, 255], 1.0), None);
        let Ok(white) = white else { return };
        if let Some(color) = companion.dot()
            && let Ok(fill) = rt.CreateSolidColorBrush(&rgba(color, 1.0), None)
        {
            let dot = |r| D2D1_ELLIPSE { point: pt(30.0, 30.0), radiusX: r, radiusY: r };
            rt.FillEllipse(&dot(6.5), &white);
            rt.FillEllipse(&dot(5.0), &fill);
        }
        let word = companion.word();
        if word.is_empty() {
            return;
        }
        let wide: Vec<u16> = word.encode_utf16().collect();
        let Ok(layout) = dwrite.CreateTextLayout(&wide, bold, 200.0, 24.0) else { return };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        if let Ok(bg) = rt.CreateSolidColorBrush(&rgba([29, 31, 38, 230], 1.0), None) {
            // Beside the logo, on its middle line.
            let h = m.height + 8.0;
            let r = D2D_RECT_F { left: 40.0, top: 18.0 - h / 2.0, right: 40.0 + m.width + 20.0, bottom: 18.0 + h / 2.0 };
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &bg);
        }
        rt.DrawTextLayout(pt(50.0, 18.0 - m.height as f64 / 2.0), &layout, &white, D2D1_DRAW_TEXT_OPTIONS_NONE);
    }
}

/// The SkyNet logo, `size` pixels wide at (x, y): the shapes of
/// `assets/brand/skynet-mark-small.svg`, on its 512 x 512 canvas.
///
/// # Safety
/// `rt` is between BeginDraw and EndDraw.
unsafe fn draw_mark(rt: &ID2D1RenderTarget, factory: &ID2D1Factory, x: f32, y: f32, size: f32) -> WinResult<()> {
    // SAFETY: the caller's render target is drawing.
    unsafe {
        let k = size / 512.0;
        let stop = |position, c: [u8; 4]| D2D1_GRADIENT_STOP { position, color: rgba(c, 1.0) };
        let stops = rt.CreateGradientStopCollection(
            &[stop(0.0, [0xFF, 0x9A, 0x3D, 255]), stop(0.55, [0xFF, 0x6A, 0x13, 255]), stop(1.0, [0xE8, 0x43, 0x0A, 255])],
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        let ends = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: pt(0.0, 0.0), endPoint: pt(512.0, 512.0) };
        let orange = rt.CreateLinearGradientBrush(&ends, None, &stops)?;
        let white = rt.CreateSolidColorBrush(&rgba([255, 255, 255, 255], 1.0), None)?;
        let round = factory.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            },
            None,
        )?;
        let arc = factory.CreatePathGeometry()?;
        let sink = arc.Open()?;
        sink.BeginFigure(pt(300.0, 128.0), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: pt(396.0, 224.0),
            size: D2D_SIZE_F { width: 96.0, height: 96.0 },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        let pointer = factory.CreatePathGeometry()?;
        let sink = pointer.Open()?;
        sink.BeginFigure(pt(108.0, 92.0), D2D1_FIGURE_BEGIN_FILLED);
        for (px, py) in [(108.0, 400.0), (186.0, 330.0), (236.0, 434.0), (290.0, 410.0), (240.0, 306.0), (344.0, 300.0)] {
            sink.AddLine(pt(px, py));
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        let mut before = Matrix3x2::default();
        rt.GetTransform(&mut before);
        rt.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y });
        let tile = D2D_RECT_F { left: 0.0, top: 0.0, right: 512.0, bottom: 512.0 };
        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tile, radiusX: 104.0, radiusY: 104.0 }, &orange);
        rt.DrawGeometry(&arc, &white, 44.0, &round);
        rt.FillGeometry(&pointer, &white, None);
        rt.DrawGeometry(&pointer, &white, 22.0, &round);
        rt.SetTransform(&before);
    }
    Ok(())
}

/// Text in a rounded box with an outline in the drawing's color.
#[allow(clippy::too_many_arguments)]
unsafe fn boxed_text(
    rt: &ID2D1RenderTarget,
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    s: &str,
    x: f32,
    y: f32,
    max_w: f32,
    color: [u8; 4],
    alpha: f64,
) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    // SAFETY: the caller's render target is drawing.
    unsafe {
        let Ok(layout) = dwrite.CreateTextLayout(&wide, format, max_w, 2000.0) else { return };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        let r = D2D_RECT_F { left: x, top: y, right: x + m.width + 20.0, bottom: y + m.height + 14.0 };
        let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: 10.0, radiusY: 10.0 };
        if let Ok(bg) = rt.CreateSolidColorBrush(&rgba([255, 255, 255, 240], alpha), None) {
            rt.FillRoundedRectangle(&rr, &bg);
        }
        if let Ok(edge) = rt.CreateSolidColorBrush(&rgba(color, alpha), None) {
            rt.DrawRoundedRectangle(&rr, &edge, 1.5, None);
        }
        if let Ok(ink) = rt.CreateSolidColorBrush(&rgba([21, 23, 28, 255], alpha), None) {
            rt.DrawTextLayout(pt(x as f64 + 10.0, y as f64 + 7.0), &layout, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_one(
    rt: &ID2D1RenderTarget,
    factory: &ID2D1Factory,
    dwrite: &IDWriteFactory,
    text: &IDWriteTextFormat,
    bold: &IDWriteTextFormat,
    round: &ID2D1StrokeStyle,
    p: &Placed,
    now: f64,
    ox: f64,
    oy: f64,
) {
    let d = &p.drawing;
    let alpha = p.alpha(now);
    let w = d.width as f32;
    let q = |x: f64, y: f64| {
        let (lx, ly) = to_layer(x, y, [ox as i32, oy as i32]);
        pt(lx, ly)
    };
    // SAFETY: drawing between BeginDraw and EndDraw on our target.
    unsafe {
        let Ok(brush) = rt.CreateSolidColorBrush(&rgba(d.color, alpha), None) else { return };
        let soft = rt.CreateSolidColorBrush(&rgba(d.color, alpha * 0.12), None).ok();
        let path = |points: &[(f64, f64)], curve: Option<(f64, f64)>| -> Option<windows::Win32::Graphics::Direct2D::ID2D1PathGeometry> {
            let g = factory.CreatePathGeometry().ok()?;
            let sink = g.Open().ok()?;
            let (x0, y0) = *points.first()?;
            sink.BeginFigure(q(x0, y0), D2D1_FIGURE_BEGIN_HOLLOW);
            match curve {
                Some((cx, cy)) if points.len() == 2 => {
                    let (x1, y1) = points[1];
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: q(cx, cy), point2: q(cx, cy), point3: q(x1, y1) });
                }
                _ => {
                    for (x, y) in &points[1..] {
                        sink.AddLine(q(*x, *y));
                    }
                }
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(g)
        };
        let label_at = |x: f64, y: f64| {
            if let Some(t) = &d.text {
                boxed_text(rt, dwrite, text, t, (x - ox) as f32, (y - oy) as f32, 320.0, d.color, alpha);
            }
        };
        match &d.shape {
            Shape::Box { x, y, w: bw, h } => {
                let r = D2D_RECT_F { left: (x - ox) as f32, top: (y - oy) as f32, right: (x - ox + bw) as f32, bottom: (y - oy + h) as f32 };
                let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0, radiusY: 6.0 };
                if let Some(s) = &soft {
                    rt.FillRoundedRectangle(&rr, s);
                }
                rt.DrawRoundedRectangle(&rr, &brush, w, Some(round));
                label_at(*x, y + h + 6.0);
            }
            Shape::Ellipse { x, y, w: ew, h } => {
                let e = D2D1_ELLIPSE { point: q(x + ew / 2.0, y + h / 2.0), radiusX: (*ew / 2.0) as f32, radiusY: (*h / 2.0) as f32 };
                rt.DrawEllipse(&e, &brush, w, Some(round));
                label_at(*x, y + h + 6.0);
            }
            Shape::Circle { x, y, r } => {
                let e = D2D1_ELLIPSE { point: q(*x, *y), radiusX: *r as f32, radiusY: *r as f32 };
                if let Some(s) = &soft {
                    rt.FillEllipse(&e, s);
                }
                rt.DrawEllipse(&e, &brush, w, Some(round));
                label_at(x - r, y + r + 6.0);
            }
            Shape::Line { x1, y1, x2, y2 } => rt.DrawLine(q(*x1, *y1), q(*x2, *y2), &brush, w, Some(round)),
            Shape::Arrow { x1, y1, x2, y2, straight } => {
                let curve = (!straight).then(|| arrow_bend(*x1, *y1, *x2, *y2));
                if let Some(g) = path(&[(*x1, *y1), (*x2, *y2)], curve) {
                    rt.DrawGeometry(&g, &brush, w, Some(round));
                }
                let (fx, fy) = curve.unwrap_or((*x1, *y1));
                let [a, b] = arrow_head(fx, fy, *x2, *y2, 12.0 + d.width * 2.0);
                rt.DrawLine(q(a.0, a.1), q(*x2, *y2), &brush, w, Some(round));
                rt.DrawLine(q(b.0, b.1), q(*x2, *y2), &brush, w, Some(round));
                label_at(*x1, *y1 - 34.0);
            }
            Shape::Stroke { points } => {
                if let Some(g) = path(points, None) {
                    rt.DrawGeometry(&g, &brush, w, Some(round));
                }
            }
            Shape::Pen { x, y, moves, marker } => {
                let pts = ink_points(*x, *y, moves, d.speed, now - p.born);
                let (b, width) = if *marker {
                    (rt.CreateSolidColorBrush(&rgba(d.color, alpha * 0.35), None).ok(), w * 4.0)
                } else {
                    (None, w)
                };
                if let Some(g) = path(&pts, None) {
                    rt.DrawGeometry(&g, b.as_ref().unwrap_or(&brush), width, Some(round));
                }
            }
            Shape::Step { k, x, y } => {
                let e = D2D1_ELLIPSE { point: q(*x, *y), radiusX: 14.0, radiusY: 14.0 };
                rt.FillEllipse(&e, &brush);
                let wide: Vec<u16> = k.to_string().encode_utf16().collect();
                if let (Ok(layout), Ok(white)) =
                    (dwrite.CreateTextLayout(&wide, bold, 28.0, 28.0), rt.CreateSolidColorBrush(&rgba([255, 255, 255, 255], alpha), None))
                {
                    let mut m = DWRITE_TEXT_METRICS::default();
                    let _ = layout.GetMetrics(&mut m);
                    rt.DrawTextLayout(q(x - m.width as f64 / 2.0, y - m.height as f64 / 2.0), &layout, &white, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
                label_at(x + 20.0, y - 14.0);
            }
            Shape::Label { x, y } | Shape::Text { x, y } => label_at(*x, *y),
            Shape::Card { x, y } => {
                if let Some(t) = &d.text {
                    boxed_text(rt, dwrite, text, t, (x - ox) as f32, (y - oy) as f32, 300.0, d.color, alpha);
                }
            }
            Shape::Answer { at } => {
                // Without a place: near the top right of the main screen
                // (the primary monitor; its top left is (0, 0)).
                let (x, y) = at.unwrap_or_else(|| {
                    answer_spot([0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)])
                });
                if let Some(t) = &d.text {
                    boxed_text(rt, dwrite, text, t, (x - ox) as f32, (y - oy) as f32, 380.0, d.color, alpha);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The affinity Windows has for the window now.
    fn affinity(h: HWND) -> u32 {
        let mut now = 0;
        // SAFETY: a valid out pointer and this test's own window.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity(h, &mut now) }.unwrap();
        now
    }

    /// TEMPORARY: what this Windows says, step by step.
    #[test]
    fn diagnose_the_affinity() {
        use windows::Win32::UI::WindowsAndMessaging::{
            LWA_ALPHA, SetLayeredWindowAttributes, WDA_MONITOR, WINDOW_EX_STYLE,
        };
        let set = |h, a| unsafe { SetWindowDisplayAffinity(h, a) }.map_err(|e| e.to_string());
        let make = |ex| unsafe {
            CreateWindowExW(ex, w!("STATIC"), w!("x"), WS_POPUP, 0, 0, 50, 50, None, None, None, None).unwrap()
        };
        let plain = make(WINDOW_EX_STYLE(0));
        println!("DIAG plain hidden: exclude {:?} monitor {:?}", set(plain, WDA_EXCLUDEFROMCAPTURE), set(plain, WDA_MONITOR));
        let layered = make(WS_EX_LAYERED);
        println!("DIAG layered, no look: exclude {:?} monitor {:?}", set(layered, WDA_EXCLUDEFROMCAPTURE), set(layered, WDA_MONITOR));
        let _ = unsafe { SetLayeredWindowAttributes(layered, COLORREF(0), 255, LWA_ALPHA) };
        println!("DIAG layered, attributes: exclude {:?}", set(layered, WDA_EXCLUDEFROMCAPTURE));
        let _ = unsafe { ShowWindow(layered, SW_SHOWNOACTIVATE) };
        println!("DIAG layered, attributes, shown: exclude {:?}", set(layered, WDA_EXCLUDEFROMCAPTURE));
        let mut p = Painter::new().unwrap();
        let h = p.buddy.canvas.hwnd;
        let toggled = make(WS_EX_LAYERED);
        unsafe {
            let _ = SetLayeredWindowAttributes(toggled, COLORREF(0), 255, LWA_ALPHA);
            println!("DIAG toggled, attributes: {:?}", set(toggled, WDA_EXCLUDEFROMCAPTURE));
            let ex = GetWindowLongPtrW(toggled, GWL_EXSTYLE);
            SetWindowLongPtrW(toggled, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
            println!("DIAG toggled, not layered: {}", affinity(toggled));
            SetWindowLongPtrW(toggled, GWL_EXSTYLE, ex);
            println!("DIAG toggled, layered again: {}", affinity(toggled));
            let _ = DestroyWindow(toggled);
        }
        println!("DIAG badge, made: {}", affinity(h));
        println!("DIAG badge, painted {}", p.buddy.paint(10, 10, |_| {}));
        println!("DIAG badge, after the paint: {}", affinity(h));
        println!("DIAG badge, shown: {} exclude {:?} monitor {:?}", affinity(h), set(h, WDA_EXCLUDEFROMCAPTURE), set(h, WDA_MONITOR));
        std::thread::sleep(Duration::from_millis(500));
        println!("DIAG badge, later {}", affinity(h));
        println!("DIAG badge, later: exclude {:?}", set(h, WDA_EXCLUDEFROMCAPTURE));
        unsafe {
            let _ = DestroyWindow(plain);
            let _ = DestroyWindow(layered);
        }
    }

    #[test]
    fn neither_layer_is_in_pictures_of_the_screen() {
        let mut p = Painter::new().unwrap();
        let [x, y, ..] = virtual_screen();
        assert!(p.drawings.paint(x, y, |_| {}) && p.buddy.paint(x, y, |_| {}));
        for (what, layer) in [("the drawings", &p.drawings), ("the badge", &p.buddy)] {
            assert_eq!(
                affinity(layer.canvas.hwnd),
                WDA_EXCLUDEFROMCAPTURE.0,
                "{what}: this Windows did not take WDA_EXCLUDEFROMCAPTURE (10 version 2004 and later do)"
            );
        }
    }

    #[test]
    fn the_badge_is_painted_again_only_when_it_looks_different() {
        let mut p = Painter::new().unwrap();
        let mut flight = Flight::default();
        for i in 0..30 {
            p.paint_buddy(Companion::Working, &mut flight, i as f64 / 30.0);
        }
        assert_eq!(p.badges_painted, 1);
        // On its way to a click it moves, with the same picture.
        flight.go((400.0, 300.0), 1.0);
        for i in 0..30 {
            p.paint_buddy(Companion::Working, &mut flight, 1.0 + i as f64 / 30.0);
        }
        assert_eq!(p.badges_painted, 1);
        assert_eq!((p.buddy.x, p.buddy.y), (flight.at.0 as i32 - 4, flight.at.1 as i32 - 4));
        let mut r = RECT::default();
        // SAFETY: a valid out pointer and this test's own window.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(p.buddy.canvas.hwnd, &mut r) }.unwrap();
        assert_eq!((r.left, r.top), (p.buddy.x, p.buddy.y), "the window went along");
        p.paint_buddy(Companion::Error, &mut flight, 2.0);
        assert_eq!(p.badges_painted, 2, "another state");
        p.paint_buddy(Companion::Idle, &mut Flight::default(), 9.0);
        assert!(!p.buddy.shown);
        p.paint_buddy(Companion::Error, &mut flight, 9.1);
        assert_eq!(p.badges_painted, 3, "shown again");
    }

    /// The badge was a plain orange drop: it is the logo now, white pointer
    /// on an orange tile, with a dot only for a state worth a look.
    #[test]
    fn the_badge_shows_the_logo_and_the_state() {
        let ready = render_badge_rgba(Companion::Listening).unwrap();
        let error = render_badge_rgba(Companion::Error).unwrap();
        if let Ok(dir) = std::env::var("SKYNET_TEST_BADGE_DIR") {
            std::fs::write(format!("{dir}/ready.rgba"), &ready).unwrap();
            std::fs::write(format!("{dir}/error.rgba"), &error).unwrap();
            std::fs::write(format!("{dir}/working.rgba"), render_badge_rgba(Companion::Working).unwrap()).unwrap();
        }
        let at = |px: &[u8], x: usize, y: usize| {
            let i = (y * BADGE.0 as usize + x) * 4;
            [px[i], px[i + 1], px[i + 2]]
        };
        assert!(at(&ready, 12, 18).iter().all(|c| *c > 235), "the pointer is white: {:?}", at(&ready, 12, 18));
        let [r, g, b] = at(&ready, 20, 7);
        assert!(r > 230 && (90..170).contains(&g) && b < 90, "the tile is orange: {:?}", [r, g, b]);
        assert_eq!(at(&ready, 34, 32), [237, 240, 245], "no dot when it is ready");
        assert_eq!(at(&error, 30, 30), [227, 54, 90], "a red dot after an error");
    }
}
