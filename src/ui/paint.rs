use std::{
    cell::{Cell, RefCell},
    ptr::null,
};

use windows::{
    core::{w, Error, Result, PCWSTR},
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
    Graphics::Gdi::{BeginPaint, EndPaint, GetClipBox, HDC, PAINTSTRUCT},
    UI::{
        Controls::{
            BeginBufferedPaint, BufferedPaintInit, BufferedPaintUnInit, EndBufferedPaint,
            BPBF_TOPDOWNDIB,
        },
        HiDpi::GetDpiForWindow,
    },
};

use super::theme::{self, Color, Palette};

/// A text style: size in 96-DPI units, weight and whether lines wrap.
#[derive(Clone, Copy)]
pub enum Type {
    Title,
    Label,
    Status,
    /// Centred, like `Primary`.
    Button,
    Primary,
    Body,
    /// Ends at the right edge.
    Meta,
}

const TYPES: [(i32, DWRITE_FONT_WEIGHT, bool); 7] = [
    (17, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, true),
    (13, DWRITE_FONT_WEIGHT_NORMAL, false),
    (14, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
    (theme::FONT_BODY, DWRITE_FONT_WEIGHT_NORMAL, false),
    (12, DWRITE_FONT_WEIGHT_NORMAL, false),
];

/// Glyphs of Segoe Fluent Icons that Segoe MDL2 Assets has too.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u16)]
pub enum Icon {
    Heart = 0xEB51,
    HeartFilled = 0xEB52,
    Add = 0xE710,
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
    _buffers: Buffers,
    #[cfg(test)]
    lose_device: Cell<bool>,
}

impl Painter {
    pub fn new(window: HWND, palette: Palette) -> Result<Self> {
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED) }?;
        let mut fonts = None;
        unsafe { write.GetSystemFontCollection(&mut fonts, false) }?;
        let fonts = fonts.ok_or_else(Error::empty)?;
        let painter = Self {
            factory: unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?,
            target: RefCell::default(),
            // Windows 10 has neither the variable Segoe UI nor the Fluent icons.
            family: installed(&fonts, w!("Segoe UI Variable Text"), w!("Segoe UI"))?,
            icon_family: installed(&fonts, w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets"))?,
            write,
            formats: RefCell::default(),
            icon_formats: RefCell::default(),
            dpi: Cell::new(96),
            palette: Cell::new(palette),
            _buffers: Buffers::new(),
            #[cfg(test)]
            lose_device: Cell::new(false),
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
        for style in [Type::Button, Type::Primary] {
            unsafe {
                formats[style as usize].SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
        }
        unsafe { formats[Type::Meta as usize].SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)? };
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
        if !hdc.is_null() {
            self.draw(hdc, paint.rcPaint, origin, content);
            unsafe { EndPaint(window, &paint) };
        }
    }

    fn draw(&self, hdc: HDC, area: RECT, origin: POINT, content: impl Fn()) {
        if area.right <= area.left || area.bottom <= area.top {
            return;
        }
        let mut buffer = std::ptr::null_mut();
        let buffered =
            unsafe { BeginBufferedPaint(hdc, &area, BPBF_TOPDOWNDIB, null(), &mut buffer) };
        if buffered == 0 {
            return;
        }
        let mut result = self.render(buffer, area, origin, &content);
        if matches!(&result, Err(error) if error.code() == D2DERR_RECREATE_TARGET) {
            self.target.take();
            result = self.render(buffer, area, origin, &content);
        }
        unsafe { EndBufferedPaint(buffered, result.is_ok().into()) };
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
            if self.lose_device.take() {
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

    /// Draws a panel. Like `bar` and `text`, only for use inside the `content` of `paint`.
    pub fn card(&self, rect: RECT) {
        let palette = self.palette.get();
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
        self.glass(rect, theme::RADIUS_BAR, palette.bar, palette.bar_highlight);
    }

    fn glass(&self, rect: RECT, radius: i32, fill: Color, highlight: Color) {
        let Ok(Target { dc, brush }) = self.target() else {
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
        let Ok(Target { dc, brush }) = self.target() else {
            return;
        };
        unsafe {
            brush.SetColor(&self::color(color));
            dc.FillRoundedRectangle(&rounded(rect_f(rect), radius), &brush);
        }
    }

    /// Draws a line of `width` along the inside of a rounded rectangle, in physical pixels.
    pub fn ring(&self, rect: RECT, radius: f32, width: f32, color: Color) {
        let Ok(Target { dc, brush }) = self.target() else {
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

    /// Draws text that ends in an ellipsis when it does not fit.
    pub fn text(&self, text: &str, rect: RECT, style: Type, fill: Color) {
        let Ok(Target { dc, brush }) = self.target() else {
            return;
        };
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            brush.SetColor(&color(fill));
            dc.DrawText(
                &text,
                &self.formats.borrow()[style as usize],
                &rect_f(rect),
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// The width of a line of text, rounded up.
    pub fn width(&self, text: &str, style: Type) -> i32 {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut metrics = DWRITE_TEXT_METRICS::default();
        let format = &self.formats.borrow()[style as usize];
        let measured = unsafe {
            self.write
                .CreateTextLayout(&text, format, f32::MAX, f32::MAX)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
        };
        measured.map_or(0, |()| metrics.width.ceil() as i32)
    }

    /// Draws a line of one unit just inside a rounded rectangle.
    pub fn outline(&self, rect: RECT, radius: f32, line: Color) {
        let width = theme::scale(1, self.dpi.get()).max(1) as f32;
        self.ring(rect, radius, width, line);
    }

    /// Draws an icon of `size` 96-DPI units in the middle of `rect`.
    pub fn icon(&self, icon: Icon, rect: RECT, size: i32, fill: Color) {
        let (Ok(Target { dc, brush }), Ok(format)) = (self.target(), self.icon_format(size)) else {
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

/// `family` when the system has it, otherwise `fallback`.
fn installed(fonts: &IDWriteFontCollection, family: PCWSTR, fallback: PCWSTR) -> Result<PCWSTR> {
    let (mut index, mut exists) = (0, BOOL(0));
    unsafe { fonts.FindFamilyName(family, &mut index, &mut exists) }?;
    Ok(if exists.as_bool() { family } else { fallback })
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
    use windows::core::{IUnknown, IUnknown_Vtbl, Interface};
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::GetDesktopWindow};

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

        painter.lose_device.set(true);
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
}
