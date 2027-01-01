use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
};

use windows::{
    core::{w, Interface, Result, PCWSTR},
    Foundation::Numerics::Matrix3x2,
    Win32::{
        Foundation::{BOOL, D2DERR_RECREATE_TARGET},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::*,
    UI::{
        Controls::{
            BeginBufferedPaint, BufferedPaintInit, BufferedPaintSetAlpha, BufferedPaintUnInit,
            EndBufferedPaint, BPBF_TOPDOWNDIB,
        },
        HiDpi::GetDpiForWindow,
    },
};

use super::theme::{self, Color, Palette};

/// A text style: size in 96-DPI units, weight and whether lines wrap.
#[derive(Clone, Copy, PartialEq)]
pub enum Type {
    Title,
    Label,
    Status,
    /// Centred, like `Primary`.
    Button,
    Primary,
    Body,
    /// Ends at the right edge, like `Total`.
    Meta,
    /// Widely spaced capitals.
    Heading,
    Elapsed,
    Total,
}

const TYPES: [(i32, DWRITE_FONT_WEIGHT, bool); 10] = [
    (17, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, true),
    (13, DWRITE_FONT_WEIGHT_NORMAL, false),
    (14, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
    (theme::FONT_BODY, DWRITE_FONT_WEIGHT_NORMAL, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, false),
    (11, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
    (11, DWRITE_FONT_WEIGHT_NORMAL, false),
    (11, DWRITE_FONT_WEIGHT_NORMAL, false),
];
const CENTRED: [Type; 2] = [Type::Button, Type::Primary];
const RIGHT: [Type; 2] = [Type::Meta, Type::Total];
/// The space after each letter of a heading, in parts of the font size.
const HEADING_SPACING: f32 = 0.12;

/// Glyphs of Segoe Fluent Icons that Segoe MDL2 Assets has too.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u16)]
pub enum Icon {
    Heart = 0xEB51,
    HeartFilled = 0xEB52,
    Add = 0xE710,
    Trash = 0xE74D,
    Check = 0xE73E,
    Remove = 0xE738,
    Up = 0xE74A,
    Down = 0xE74B,
    Cancel = 0xE711,
    Retry = 0xE72C,
    Back = 0xF8AC,
    Next = 0xF8AD,
    Play = 0xF5B0,
    Pause = 0xF8AE,
    OpenExternal = 0xE8A7,
    Volume = 0xE767,
    Search = 0xE721,
}

#[derive(Clone)]
struct Target {
    dc: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

/// Draws the window and its child controls through one software Direct2D target, which loads no
/// GPU driver. Belongs to the thread that created it.
pub struct Painter {
    factory: ID2D1Factory,
    target: RefCell<Option<Target>>,
    write: IDWriteFactory,
    family: PCWSTR,
    formats: RefCell<Vec<IDWriteTextFormat>>,
    icon_family: PCWSTR,
    /// By size in 96-DPI units.
    icon_formats: RefCell<Vec<(i32, IDWriteTextFormat)>>,
    dpi: Cell<u32>,
    palette: Cell<Palette>,
    /// The part of the window being painted, in the coordinates of `content`.
    area: Cell<RECT>,
    /// Where to draw with GDI instead, after Direct2D failed.
    gdi: Cell<HDC>,
    _buffers: Buffers,
    /// How many of the next drawings fail.
    #[cfg(test)]
    failures: Cell<u32>,
}

impl Painter {
    pub fn new(window: HWND, palette: Palette) -> Result<Self> {
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED) }?;
        let mut fonts = None;
        let found = unsafe { write.GetSystemFontCollection(&mut fonts, false) };
        let fonts = found.ok().and(fonts);
        let painter = Self {
            factory: unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?,
            target: RefCell::default(),
            // Windows 10 has neither the variable Segoe UI nor the Fluent icons.
            family: installed(fonts.as_ref(), w!("Segoe UI Variable Text"), w!("Segoe UI")),
            icon_family: installed(
                fonts.as_ref(),
                w!("Segoe Fluent Icons"),
                w!("Segoe MDL2 Assets"),
            ),
            write,
            formats: RefCell::default(),
            icon_formats: RefCell::default(),
            dpi: Cell::new(96),
            palette: Cell::new(palette),
            area: Cell::new(unsafe { std::mem::zeroed() }),
            gdi: Cell::new(null_mut()),
            _buffers: Buffers::new(),
            #[cfg(test)]
            failures: Cell::new(0),
        };
        painter.set_dpi(unsafe { GetDpiForWindow(window) })?;
        Ok(painter)
    }

    pub fn dpi(&self) -> u32 {
        self.dpi.get()
    }

    pub fn set_dpi(&self, dpi: u32) -> Result<()> {
        let formats: Vec<IDWriteTextFormat> = TYPES
            .iter()
            .map(|&(size, weight, wrap)| {
                self.format(self.family, theme::scale(size, dpi), weight, wrap)
            })
            .collect::<Result<_>>()?;
        for (styles, alignment) in [
            (CENTRED, DWRITE_TEXT_ALIGNMENT_CENTER),
            (RIGHT, DWRITE_TEXT_ALIGNMENT_TRAILING),
        ] {
            for style in styles {
                unsafe { formats[style as usize].SetTextAlignment(alignment)? };
            }
        }
        self.formats.replace(formats);
        self.icon_formats.take();
        self.dpi.set(dpi);
        Ok(())
    }

    fn format(
        &self,
        family: PCWSTR,
        size: i32,
        weight: DWRITE_FONT_WEIGHT,
        wrap: bool,
    ) -> Result<IDWriteTextFormat> {
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        unsafe {
            let format = self.write.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size as f32,
                w!(""),
            )?;
            let ellipsis = self.write.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(&trimming, &ellipsis)?;
            if !wrap {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            Ok(format)
        }
    }

    /// The font family in use, also for the GDI font of native controls.
    pub fn family(&self) -> PCWSTR {
        self.family
    }

    pub fn palette(&self) -> Palette {
        self.palette.get()
    }

    pub fn set_palette(&self, palette: Palette) {
        self.palette.set(palette);
    }

    /// Answers WM_PAINT, or WM_PRINTCLIENT when `printed` is its device context.
    ///
    /// `content` draws in the coordinates of the top-level window. `origin` is where the client
    /// area of `window` starts in them, so a child first draws the surface behind it, then itself.
    pub fn paint(&self, window: HWND, printed: Option<HDC>, origin: POINT, content: impl Fn()) {
        if let Some(hdc) = printed {
            let mut area: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClipBox(hdc, &mut area) };
            self.draw(hdc, area, origin, content);
            return;
        }
        let mut paint: PAINTSTRUCT = unsafe { std::mem::zeroed() };
        let hdc = unsafe { BeginPaint(window, &mut paint) };
        if hdc.is_null() {
            // Windows would send WM_PAINT again without end.
            unsafe { ValidateRect(window, null()) };
            return;
        }
        self.draw(hdc, paint.rcPaint, origin, content);
        unsafe { EndPaint(window, &paint) };
    }

    fn draw(&self, hdc: HDC, area: RECT, origin: POINT, content: impl Fn()) {
        if area.right <= area.left || area.bottom <= area.top {
            return;
        }
        self.area.set(RECT {
            left: area.left + origin.x,
            top: area.top + origin.y,
            right: area.right + origin.x,
            bottom: area.bottom + origin.y,
        });
        let mut buffer = null_mut();
        let buffered =
            unsafe { BeginBufferedPaint(hdc, &area, BPBF_TOPDOWNDIB, null(), &mut buffer) };
        if buffered == 0 {
            self.draw_with_gdi(hdc, origin, &content);
            return;
        }
        let mut result = self.render(buffer, area, origin, &content);
        if matches!(&result, Err(error) if error.code() == D2DERR_RECREATE_TARGET) {
            self.target.take();
            result = self.render(buffer, area, origin, &content);
        }
        if result.is_err() {
            // The next WM_PAINT tries a new target.
            self.target.take();
            self.draw_with_gdi(buffer, origin, &content);
            // GDI leaves alpha at zero, which the backdrop would shine through.
            unsafe { BufferedPaintSetAlpha(buffered, null(), 255) };
        }
        unsafe { EndBufferedPaint(buffered, 1) };
    }

    /// Draws `content` plainly: opaque rectangles, text and icons.
    fn draw_with_gdi(&self, hdc: HDC, origin: POINT, content: &impl Fn()) {
        unsafe {
            let saved = SaveDC(hdc);
            OffsetViewportOrgEx(hdc, -origin.x, -origin.y, null_mut());
            SetBkMode(hdc, TRANSPARENT as i32);
            self.gdi.set(hdc);
            self.gdi_fill(self.area.get(), self.palette.get().window);
            content();
            self.gdi.set(null_mut());
            RestoreDC(hdc, saved);
        }
    }

    fn gdi_fill(&self, rect: RECT, color: Color) {
        let hdc = self.gdi.get();
        unsafe {
            SetDCBrushColor(hdc, color.colorref());
            FillRect(hdc, &rect, GetStockObject(DC_BRUSH));
        }
    }

    /// `size` is in 96-DPI units.
    fn gdi_text(
        &self,
        text: &[u16],
        mut rect: RECT,
        (family, size, weight): (PCWSTR, i32, DWRITE_FONT_WEIGHT),
        format: u32,
        color: Color,
    ) {
        let hdc = self.gdi.get();
        let height = -theme::scale(size, self.dpi.get());
        let charset = DEFAULT_CHARSET as u32;
        unsafe {
            let font = CreateFontW(
                height, 0, 0, 0, weight.0, 0, 0, 0, charset, 0, 0, 0, 0, family.0,
            );
            let previous = SelectObject(hdc, font);
            SetTextColor(hdc, color.colorref());
            let format = format | DT_NOPREFIX | DT_END_ELLIPSIS;
            DrawTextW(hdc, text.as_ptr(), text.len() as i32, &mut rect, format);
            SelectObject(hdc, previous);
            DeleteObject(font);
        }
    }

    fn render(&self, hdc: HDC, area: RECT, origin: POINT, content: &impl Fn()) -> Result<()> {
        let target = self.target()?;
        let bounds = windows::Win32::Foundation::RECT {
            left: area.left,
            top: area.top,
            right: area.right,
            bottom: area.bottom,
        };
        unsafe {
            target
                .dc
                .BindDC(windows::Win32::Graphics::Gdi::HDC(hdc), &bounds)?;
            target.dc.BeginDraw();
            // The target starts at the corner of `area`.
            target.dc.SetTransform(&Matrix3x2::translation(
                -(origin.x + area.left) as f32,
                -(origin.y + area.top) as f32,
            ));
            target.dc.Clear(Some(&color(self.palette.get().window)));
            content();
            #[cfg(test)]
            if self.failures.get() > 0 {
                self.failures.set(self.failures.get() - 1);
                let _ = target.dc.EndDraw(None, None);
                return Err(D2DERR_RECREATE_TARGET.into());
            }
            target.dc.EndDraw(None, None)
        }
    }

    fn target(&self) -> Result<Target> {
        if let Some(target) = &*self.target.borrow() {
            return Ok(target.clone());
        }
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            // Coordinates are physical pixels; callers scale.
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = unsafe {
            let dc = self.factory.CreateDCRenderTarget(&properties)?;
            // ClearType needs an opaque surface.
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = dc.CreateSolidColorBrush(&color(theme::TEXT_PRIMARY), None)?;
            Target { dc, brush }
        };
        self.target.replace(Some(target.clone()));
        Ok(target)
    }

    /// The target, when drawing in `rect` would change what is painted now.
    fn target_for(&self, rect: RECT) -> Option<Target> {
        let mut common = rect;
        if unsafe { IntersectRect(&mut common, &rect, &self.area.get()) } == 0 {
            return None;
        }
        self.target().ok()
    }

    /// Draws a panel. Like `bar` and `text`, only for use inside the `content` of `paint`.
    pub fn card(&self, rect: RECT) {
        let palette = self.palette.get();
        if !self.gdi.get().is_null() {
            return self.gdi_fill(rect, palette.card_control);
        }
        self.glass(
            rect,
            theme::RADIUS_CARD,
            palette.card,
            palette.card_highlight,
        );
    }

    /// Draws the floating now-playing bar.
    pub fn bar(&self, rect: RECT) {
        let palette = self.palette.get();
        if !self.gdi.get().is_null() {
            return self.gdi_fill(rect, palette.bar_control);
        }
        self.glass(rect, theme::RADIUS_BAR, palette.bar, palette.bar_highlight);
    }

    fn glass(&self, rect: RECT, radius: i32, fill: Color, highlight: Color) {
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        let radius = theme::scale(radius, self.dpi.get()) as f32;
        let shape = |top| D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                top,
                ..rect_f(rect)
            },
            radiusX: radius,
            radiusY: radius,
        };
        let top = rect.top as f32;
        unsafe {
            brush.SetColor(&color(fill));
            dc.FillRoundedRectangle(&shape(top), &brush);
            // The edge is what the shape leaves uncovered when it moves down by one unit.
            let line = theme::scale(1, self.dpi.get()).max(1) as f32;
            let edge = || -> Result<ID2D1PathGeometry> {
                let outer = self.factory.CreateRoundedRectangleGeometry(&shape(top))?;
                let inner = self
                    .factory
                    .CreateRoundedRectangleGeometry(&shape(top + line))?;
                let path = self.factory.CreatePathGeometry()?;
                let sink = path.Open()?;
                outer.CombineWithGeometry(&inner, D2D1_COMBINE_MODE_EXCLUDE, None, 0.25, &sink)?;
                sink.Close()?;
                Ok(path)
            };
            if let Ok(edge) = edge() {
                brush.SetColor(&color(highlight));
                dc.FillGeometry(&edge, &brush, None);
            }
        }
    }

    /// Fills a rounded rectangle. `radius` is in physical pixels.
    pub fn fill(&self, rect: RECT, radius: f32, color: Color) {
        if !self.gdi.get().is_null() {
            return self.gdi_fill(rect, color.over(self.palette.get().card_control));
        }
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        unsafe {
            brush.SetColor(&self::color(color));
            dc.FillRoundedRectangle(&rounded(rect_f(rect), radius), &brush);
        }
    }

    /// Draws a line of `width` along the inside of a rounded rectangle, in physical pixels.
    pub fn ring(&self, rect: RECT, radius: f32, width: f32, color: Color) {
        let hdc = self.gdi.get();
        if !hdc.is_null() {
            let color = color.over(self.palette.get().card_control);
            unsafe {
                SetDCBrushColor(hdc, color.colorref());
                FrameRect(hdc, &rect, GetStockObject(DC_BRUSH));
            }
            return;
        }
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        let (rect, half) = (rect_f(rect), width / 2.0);
        let middle = D2D_RECT_F {
            left: rect.left + half,
            top: rect.top + half,
            right: rect.right - half,
            bottom: rect.bottom - half,
        };
        unsafe {
            brush.SetColor(&self::color(color));
            dc.DrawRoundedRectangle(&rounded(middle, radius - half), &brush, width, None);
        }
    }

    /// Draws a third of a circle along the inside of the square `rect`, clockwise from `start`, a
    /// part of a full turn. `width` is in physical pixels.
    pub fn arc(&self, rect: RECT, width: f32, start: f32, color: Color) {
        if !self.gdi.get().is_null() {
            return self.ring(rect, 0.0, width, color);
        }
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        let rect = rect_f(rect);
        let radius = (rect.right - rect.left - width) / 2.0;
        let at = |part: f32| {
            let (sin, cos) = (part * std::f32::consts::TAU).sin_cos();
            D2D_POINT_2F {
                x: (rect.left + rect.right) / 2.0 + radius * sin,
                y: (rect.top + rect.bottom) / 2.0 - radius * cos,
            }
        };
        let path = || -> Result<ID2D1PathGeometry> {
            unsafe {
                let path = self.factory.CreatePathGeometry()?;
                let sink = path.Open()?;
                sink.BeginFigure(at(start), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: at(start + 1.0 / 3.0),
                    size: D2D_SIZE_F {
                        width: radius,
                        height: radius,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                Ok(path)
            }
        };
        if let Ok(path) = path() {
            unsafe {
                brush.SetColor(&self::color(color));
                dc.DrawGeometry(&path, &brush, width, None);
            }
        }
    }

    /// Draws text that ends in an ellipsis when it does not fit.
    pub fn text(&self, text: &str, rect: RECT, style: Type, fill: Color) {
        let text: Vec<u16> = text.encode_utf16().collect();
        if !self.gdi.get().is_null() {
            let (size, weight, wrap) = TYPES[style as usize];
            let lines = if wrap {
                DT_WORDBREAK
            } else {
                DT_SINGLELINE | DT_VCENTER
            };
            let side = match style {
                _ if CENTRED.contains(&style) => DT_CENTER,
                _ if RIGHT.contains(&style) => DT_RIGHT,
                _ => DT_LEFT,
            };
            return self.gdi_text(&text, rect, (self.family, size, weight), lines | side, fill);
        }
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        let format = &self.formats.borrow()[style as usize];
        let bounds = rect_f(rect);
        unsafe {
            brush.SetColor(&color(fill));
            if style == Type::Heading {
                let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
                let spaced = || -> Result<IDWriteTextLayout1> {
                    let layout = self.write.CreateTextLayout(&text, format, width, height)?;
                    let layout: IDWriteTextLayout1 = layout.cast()?;
                    let all = DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: text.len() as u32,
                    };
                    let space = HEADING_SPACING * format.GetFontSize();
                    layout.SetCharacterSpacing(0.0, space, 0.0, all)?;
                    Ok(layout)
                };
                if let Ok(layout) = spaced() {
                    let start = D2D_POINT_2F {
                        x: bounds.left,
                        y: bounds.top,
                    };
                    dc.DrawTextLayout(start, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                    return;
                }
            }
            dc.DrawText(
                &text,
                format,
                &bounds,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// The width of a line of text, rounded up.
    pub fn width(&self, text: &str, style: Type) -> i32 {
        self.measure(text, style, f32::MAX).0
    }

    /// The width and height of `text` in lines of at most `width`.
    pub fn measure(&self, text: &str, style: Type, width: f32) -> (i32, i32) {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        let format = &self.formats.borrow()[style as usize];
        let measured = unsafe {
            self.write
                .CreateTextLayout(&text, format, width, f32::MAX)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
        };
        measured.map_or((0, 0), |()| {
            (metrics.width.ceil() as i32, metrics.height.ceil() as i32)
        })
    }

    /// Draws a line of one unit just inside a rounded rectangle.
    pub fn outline(&self, rect: RECT, radius: f32, line: Color) {
        let width = theme::scale(1, self.dpi.get()).max(1) as f32;
        self.ring(rect, radius, width, line);
    }

    /// Draws an icon of `size` 96-DPI units in the middle of `rect`.
    // White symbol from discord.com/branding (64 x 48 viewBox).
    pub fn discord(&self, rect: RECT, size: i32, fill: Color) {
        if !self.gdi.get().is_null() {
            return self.text("D", rect, Type::Button, fill);
        }
        let Some(Target { dc, brush }) = self.target_for(rect) else {
            return;
        };
        let scale = theme::scale(size, self.dpi.get()) as f32 / 64.0;
        let point = |x: f32, y: f32| D2D_POINT_2F {
            x: (rect.left + rect.right) as f32 / 2.0 + (x - 32.0) * scale,
            y: (rect.top + rect.bottom) as f32 / 2.0 + (y - 24.0) * scale,
        };
        let contours: &[((f32, f32), &[[f32; 6]])] = &[
            (
                (40.575, 0.0),
                &[
                    [39.9562, 1.09866, 39.4006, 2.2352, 38.8954, 3.397],
                    [34.0967, 2.67719, 29.2096, 2.67719, 24.3982, 3.397],
                    [23.9057, 2.2352, 23.3374, 1.09866, 22.7186, 0.0],
                    [18.2104, 0.770324, 13.8157, 2.12155, 9.64839, 4.02841],
                    [1.38951, 16.2652, -0.845688, 28.1863, 0.265599, 39.9432],
                    [5.10222, 43.517, 10.5197, 46.2447, 16.2909, 47.9874],
                    [17.5916, 46.2447, 18.7407, 44.3883, 19.7257, 42.4562],
                    [17.8568, 41.7616, 16.0509, 40.8903, 14.3208, 39.88],
                    [14.7755, 39.5517, 15.2175, 39.2107, 15.6468, 38.8824],
                    [25.7873, 43.6559, 37.5316, 43.6559, 47.6847, 38.8824],
                    [48.1141, 39.236, 48.5561, 39.577, 49.0107, 39.88],
                    [47.2806, 40.9029, 45.4748, 41.7616, 43.5931, 42.4688],
                    [44.5781, 44.4009, 45.7273, 46.2573, 47.028, 48.0],
                    [52.7991, 46.2573, 58.2167, 43.5422, 63.0533, 39.9684],
                    [64.3666, 26.3299, 60.8055, 14.5099, 53.6452, 4.04104],
                    [49.4905, 2.13418, 45.0959, 0.782952, 40.5876, 0.0252565],
                ],
            ),
            (
                (21.1401, 32.7072),
                &[
                    [18.0209, 32.7072, 15.4321, 29.8785, 15.4321, 26.3804],
                    [15.4321, 22.8824, 17.9199, 20.041, 21.1275, 20.041],
                    [24.3351, 20.041, 26.886, 22.895, 26.8354, 26.3804],
                    [26.7849, 29.8658, 24.3224, 32.7072, 21.1401, 32.7072],
                ],
            ),
            (
                (42.1788, 32.7072),
                &[
                    [39.047, 32.7072, 36.4834, 29.8785, 36.4834, 26.3804],
                    [36.4834, 22.8824, 38.9712, 20.041, 42.1788, 20.041],
                    [45.3864, 20.041, 47.9246, 22.895, 47.8741, 26.3804],
                    [47.8236, 29.8658, 45.3611, 32.7072, 42.1788, 32.7072],
                ],
            ),
        ];
        unsafe {
            let Ok(path) = self.factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = path.Open() else { return };
            for &((x, y), curves) in contours {
                sink.BeginFigure(point(x, y), D2D1_FIGURE_BEGIN_FILLED);
                for &[a, b, c, d, e, f] in curves {
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: point(a, b),
                        point2: point(c, d),
                        point3: point(e, f),
                    });
                }
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            if sink.Close().is_ok() {
                brush.SetColor(&color(fill));
                dc.FillGeometry(&path, &brush, None);
            }
        }
    }

    pub fn icon(&self, icon: Icon, rect: RECT, size: i32, fill: Color) {
        if !self.gdi.get().is_null() {
            let font = (self.icon_family, size, DWRITE_FONT_WEIGHT_NORMAL);
            let middle = DT_SINGLELINE | DT_VCENTER | DT_CENTER;
            return self.gdi_text(&[icon as u16], rect, font, middle, fill);
        }
        let (Some(Target { dc, brush }), Ok(format)) =
            (self.target_for(rect), self.icon_format(size))
        else {
            return;
        };
        unsafe {
            brush.SetColor(&color(fill));
            dc.DrawText(
                &[icon as u16],
                &format,
                &rect_f(rect),
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn icon_format(&self, size: i32) -> Result<IDWriteTextFormat> {
        let mut formats = self.icon_formats.borrow_mut();
        if let Some((_, format)) = formats.iter().find(|(cached, _)| *cached == size) {
            return Ok(format.clone());
        }
        let pixels = theme::scale(size, self.dpi.get());
        let format = self.format(self.icon_family, pixels, DWRITE_FONT_WEIGHT_NORMAL, false)?;
        unsafe { format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)? };
        formats.push((size, format.clone()));
        Ok(format)
    }
}

/// The per-thread buffer cache of `BeginBufferedPaint`.
struct Buffers(bool);

impl Buffers {
    fn new() -> Self {
        Self(unsafe { BufferedPaintInit() } >= 0)
    }
}

impl Drop for Buffers {
    fn drop(&mut self) {
        if self.0 {
            unsafe { BufferedPaintUnInit() };
        }
    }
}

/// `family` when the system surely has it, otherwise `fallback`.
fn installed(fonts: Option<&IDWriteFontCollection>, family: PCWSTR, fallback: PCWSTR) -> PCWSTR {
    let (mut index, mut exists) = (0, BOOL(0));
    let found = fonts.map(|fonts| unsafe { fonts.FindFamilyName(family, &mut index, &mut exists) });
    match found {
        Some(Ok(())) if exists.as_bool() => family,
        _ => fallback,
    }
}

fn color(color: Color) -> D2D1_COLOR_F {
    let channel = |shift: u32| (color.rgb >> shift & 0xff) as f32 / 255.0;
    D2D1_COLOR_F {
        r: channel(16),
        g: channel(8),
        b: channel(0),
        a: color.alpha,
    }
}

fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}

fn rect_f(rect: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left as f32,
        top: rect.top as f32,
        right: rect.right as f32,
        bottom: rect.bottom as f32,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::ui::theme::{Backdrop, BG_TINT, CARD_OPAQUE};
    use windows::core::{IUnknown, IUnknown_Vtbl};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    /// A 32-bit bitmap that keeps the alpha of what is drawn on it.
    pub(in crate::ui) struct Bitmap {
        pub hdc: HDC,
        bitmap: HBITMAP,
        bits: *const u32,
        width: i32,
        height: i32,
    }

    impl Bitmap {
        pub fn new(width: i32, height: i32) -> Self {
            let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            unsafe {
                let hdc = CreateCompatibleDC(std::ptr::null_mut());
                let none = std::ptr::null_mut();
                let bitmap = CreateDIBSection(hdc, &info, DIB_RGB_COLORS, &mut bits, none, 0);
                assert!(!bitmap.is_null());
                SelectObject(hdc, bitmap);
                Self {
                    hdc,
                    bitmap,
                    bits: bits.cast(),
                    width,
                    height,
                }
            }
        }

        /// The premultiplied 0xAARRGGBB pixel.
        pub fn pixel(&self, x: i32, y: i32) -> u32 {
            assert!((0..self.width).contains(&x) && (0..self.height).contains(&y));
            unsafe {
                GdiFlush();
                *self.bits.add((y * self.width + x) as usize)
            }
        }
    }

    impl Drop for Bitmap {
        fn drop(&mut self) {
            unsafe {
                DeleteDC(self.hdc);
                DeleteObject(self.bitmap);
            }
        }
    }

    impl Painter {
        pub fn factories(&self) -> (ID2D1Factory, IDWriteFactory) {
            (self.factory.clone(), self.write.clone())
        }
    }

    /// The COM reference count, `object` included.
    pub(in crate::ui) fn references(object: &impl Interface) -> u32 {
        let object = object.cast::<IUnknown>().unwrap().into_raw();
        unsafe {
            let table = *object.cast::<*const IUnknown_Vtbl>();
            ((*table).Release)(object)
        }
    }

    const RECT_20_80: RECT = RECT {
        left: 20,
        top: 20,
        right: 80,
        bottom: 80,
    };

    fn painter() -> Painter {
        let solid = Palette {
            card: CARD_OPAQUE,
            ..Palette::new(Backdrop::Acrylic, false)
        };
        let painter = Painter::new(unsafe { GetDesktopWindow() }, solid).unwrap();
        painter.set_dpi(96).unwrap();
        painter
    }

    const TINT: u32 = 0xb8040607;

    #[test]
    fn recreate_target_after_device_loss() {
        let painter = painter();
        let origin = POINT { x: 0, y: 0 };
        let first = Bitmap::new(100, 100);
        painter.paint(std::ptr::null_mut(), Some(first.hdc), origin, || {
            painter.card(RECT_20_80)
        });
        assert_eq!(first.pixel(50, 50), 0xff0b1519);
        let before = painter.target().unwrap().dc;

        painter.failures.set(1);
        let second = Bitmap::new(100, 100);
        painter.paint(std::ptr::null_mut(), Some(second.hdc), origin, || {
            painter.card(RECT_20_80)
        });
        assert_eq!(second.pixel(50, 50), 0xff0b1519);
        assert!(painter.target().unwrap().dc != before);
    }

    #[test]
    fn child_paints_the_surface_behind_it_and_keeps_alpha() {
        let painter = painter();
        let bitmap = Bitmap::new(60, 60);
        // Only the lower right part of the child is dirty.
        unsafe { IntersectClipRect(bitmap.hdc, 5, 5, 60, 60) };
        painter.paint(
            std::ptr::null_mut(),
            Some(bitmap.hdc),
            POINT { x: 10, y: 10 },
            || painter.card(RECT_20_80),
        );
        assert_eq!(BG_TINT.alpha, 0.72);
        assert_eq!(bitmap.pixel(2, 30), 0);
        assert_eq!(bitmap.pixel(6, 30), TINT);
        assert_eq!(bitmap.pixel(9, 30), TINT);
        assert_eq!(bitmap.pixel(10, 30), 0xff0b1519);
        // The highlight covers the first line of the card only.
        assert!(bitmap.pixel(40, 10) & 0xff > 0x25);
        assert_eq!(bitmap.pixel(40, 11), 0xff0b1519);
    }

    #[test]
    fn plain_opaque_drawing_replaces_a_failed_direct2d() {
        let painter = painter();
        let bitmap = Bitmap::new(100, 100);
        // The first failure and the second try.
        painter.failures.set(2);
        let origin = POINT { x: 10, y: 10 };
        painter.paint(null_mut(), Some(bitmap.hdc), origin, || {
            painter.card(RECT_20_80);
            painter.text("YouRandy", RECT_20_80, Type::Title, theme::TEXT_PRIMARY);
        });
        assert_eq!(bitmap.pixel(5, 5), 0xff05080a);
        assert_eq!(bitmap.pixel(95, 95), 0xff05080a);
        assert_eq!(bitmap.pixel(12, 12), 0xff0b1519);
        assert_eq!(bitmap.pixel(68, 68), 0xff0b1519);
        let text = (10..70)
            .flat_map(|y| (10..70).map(move |x| (x, y)))
            .filter(|(x, y)| bitmap.pixel(*x, *y) & 0xff > 0xc0)
            .count();
        assert!(text > 50, "{text}");
        // The next paint is glass again.
        let next = Bitmap::new(100, 100);
        painter.paint(null_mut(), Some(next.hdc), origin, || {
            painter.card(RECT_20_80)
        });
        assert_eq!(next.pixel(5, 5), TINT);
    }

    #[test]
    fn surfaces_outside_the_painted_area_are_skipped() {
        let painter = painter();
        let bitmap = Bitmap::new(30, 30);
        painter.paint(null_mut(), Some(bitmap.hdc), POINT { x: 10, y: 10 }, || {
            // Painted are 10 to 40.
            for (left, right, drawn) in [
                (0, 10, false),
                (0, 11, true),
                (39, 50, true),
                (40, 50, false),
            ] {
                let rect = RECT {
                    left,
                    right,
                    ..RECT_20_80
                };
                assert_eq!(painter.target_for(rect).is_some(), drawn, "{left} {right}");
            }
        });
    }

    #[test]
    fn missing_font_list_or_family_gives_the_fallback() {
        let painter = painter();
        let mut fonts = None;
        unsafe { painter.write.GetSystemFontCollection(&mut fonts, false) }.unwrap();
        let name = |fonts, family| unsafe { installed(fonts, family, w!("Segoe UI")).to_string() };
        assert_eq!(name(None, w!("Arial")).unwrap(), "Segoe UI");
        assert_eq!(
            name(fonts.as_ref(), w!("No such family")).unwrap(),
            "Segoe UI"
        );
        assert_eq!(name(fonts.as_ref(), w!("Arial")).unwrap(), "Arial");
    }
}
