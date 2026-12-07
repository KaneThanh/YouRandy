use std::ptr::null_mut;

use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        Graphics::{
            Dwm::{
                DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_NONE,
                DWMSBT_TRANSIENTWINDOW, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT,
                DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
            },
            Gdi::{
                GetSysColor, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
                COLOR_WINDOWTEXT,
            },
        },
        System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::MARGINS,
            WindowsAndMessaging::{
                SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
            },
        },
    },
};

/// An sRGB colour with straight alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub rgb: u32,
    pub alpha: f32,
}

impl Color {
    const fn new(rgb: u32, alpha: f32) -> Self {
        Self { rgb, alpha }
    }

    /// A GDI COLORREF, which has no alpha.
    pub fn colorref(self) -> u32 {
        self.rgb.swap_bytes() >> 8
    }

    pub fn faded(self, opacity: f32) -> Self {
        Self::new(self.rgb, self.alpha * opacity)
    }

    /// The opaque colour that `self` gives on top of the opaque `below`.
    pub fn over(self, below: Self) -> Self {
        let channel = |shift: u32| {
            let value = |color: Self| (color.rgb >> shift & 0xff) as f32;
            let mixed = value(self) * self.alpha + value(below) * (1.0 - self.alpha);
            (mixed.round() as u32) << shift
        };
        Self::new(channel(16) | channel(8) | channel(0), 1.0)
    }

    /// The colour `t` of the way from `self` to `to`, weighted by alpha.
    pub fn mix(self, to: Self, t: f32) -> Self {
        let (from, to_weight) = (self.alpha * (1.0 - t), to.alpha * t);
        let alpha = from + to_weight;
        if alpha <= 0.0 {
            return Self::new(to.rgb, 0.0);
        }
        let channel = |shift: u32| {
            let value = |color: Self| (color.rgb >> shift & 0xff) as f32;
            (((value(self) * from + value(to) * to_weight) / alpha).round() as u32) << shift
        };
        Self::new(channel(16) | channel(8) | channel(0), alpha)
    }

    pub fn system(index: i32) -> Self {
        Self::new(unsafe { GetSysColor(index) }.swap_bytes() >> 8, 1.0)
    }
}

pub const BG_BASE: Color = Color::new(0x05080A, 1.0);
/// Over the acrylic backdrop.
pub const BG_TINT: Color = Color::new(0x05080A, 0.72);
pub const GLASS_CARD: Color = Color::new(0x0E1A1F, 0.78);
/// Behind native controls, and every card without a backdrop.
pub const CARD_OPAQUE: Color = Color::new(0x0B1519, 1.0);
pub const GLASS_BAR: Color = Color::new(0x10222A, 0.84);
/// `GLASS_BAR` over `BG_BASE`, behind native controls in the bar.
pub const BAR_OPAQUE: Color = Color::new(0x0E1E25, 1.0);
pub const GLASS_HIGHLIGHT: Color = Color::new(0xFFFFFF, 0.10);
pub const BAR_HIGHLIGHT: Color = Color::new(0xFFFFFF, 0.12);
pub const GLASS_HOVER: Color = Color::new(0x22D3EE, 0.08);
pub const GLASS_SELECTED: Color = Color::new(0x22D3EE, 0.16);
pub const ACCENT: Color = Color::new(0x22D3EE, 1.0);
pub const ACCENT_STRONG: Color = Color::new(0x67E8F9, 1.0);
pub const ACCENT_GLOW: Color = Color::new(0x22D3EE, 0.35);
pub const TEXT_PRIMARY: Color = Color::new(0xE6FBFF, 1.0);
pub const TEXT_SECONDARY: Color = Color::new(0x8FA9B0, 1.0);
pub const TEXT_DISABLED: Color = Color::new(0x4A5E64, 1.0);
pub const DANGER: Color = Color::new(0xFF6B81, 1.0);
/// The resting fill of a secondary button.
pub const QUIET: Color = Color::new(0xFFFFFF, 0.06);
/// The unfilled part of a slider.
pub const TRACK: Color = Color::new(0xFFFFFF, 0.12);
/// The edge of a text field.
pub const FIELD_EDGE: Color = Color::new(0xFFFFFF, 0.08);
/// The resting fill of the toggle below the queue.
pub const FOOTER: Color = Color::new(0xFFFFFF, 0.04);
/// Behind the segments of a tab bar.
pub const TAB_STRIP: Color = Color::new(0x000000, 0.35);

// Sizes are in 96-DPI units; see `scale`.
pub const RADIUS_CARD: i32 = 14;
pub const RADIUS_BAR: i32 = 18;
pub const RADIUS_CONTROL: i32 = 10;
pub const FONT_BODY: i32 = 13;

pub fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48).div_euclid(96)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backdrop {
    Acrylic,
    Solid,
}

/// The Windows settings that decide how the window is drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Settings {
    pub transparency: bool,
    pub high_contrast: bool,
    pub animations: bool,
}

impl Settings {
    pub fn read() -> Self {
        let mut transparency = 0u32;
        let mut size = size_of::<u32>() as u32;
        let mut contrast: HIGHCONTRASTW = unsafe { std::mem::zeroed() };
        contrast.cbSize = size_of::<HIGHCONTRASTW>() as u32;
        let mut animations = 1i32;
        unsafe {
            let found = RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("EnableTransparency"),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&mut transparency as *mut u32).cast(),
                &mut size,
            ) == 0;
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&mut contrast as *mut HIGHCONTRASTW).cast(),
                0,
            );
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut animations as *mut i32).cast(),
                0,
            );
            Self {
                // Windows turns the effects on when the value is missing.
                transparency: !found || transparency != 0,
                high_contrast: contrast.dwFlags & HCF_HIGHCONTRASTON != 0,
                animations: animations != 0,
            }
        }
    }
}

/// Styles the frame, and puts the acrylic backdrop behind the client area when Windows allows it.
pub fn apply_backdrop(window: HWND, settings: Settings) -> Backdrop {
    let set = |attribute: DWMWINDOWATTRIBUTE, value: i32| unsafe {
        DwmSetWindowAttribute(
            window,
            attribute as u32,
            (&value as *const i32).cast(),
            size_of::<i32>() as u32,
        ) >= 0
    };
    let extend = |margin| unsafe {
        let margins = MARGINS {
            cxLeftWidth: margin,
            cxRightWidth: margin,
            cyTopHeight: margin,
            cyBottomHeight: margin,
        };
        DwmExtendFrameIntoClientArea(window, &margins) >= 0
    };
    set(
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (!settings.high_contrast).into(),
    );
    // Without a colour the caption shows the bare backdrop, which is bright over a bright desktop.
    let caption = if settings.high_contrast {
        DWMWA_COLOR_DEFAULT
    } else {
        BG_BASE.colorref()
    };
    set(DWMWA_CAPTION_COLOR, caption as i32);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    if settings.transparency
        && !settings.high_contrast
        && set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)
        && extend(-1)
    {
        return Backdrop::Acrylic;
    }
    set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE);
    extend(0);
    Backdrop::Solid
}

/// The colours that depend on the backdrop and on high contrast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub window: Color,
    pub card: Color,
    pub card_highlight: Color,
    pub bar: Color,
    pub bar_highlight: Color,
    /// Opaque fills behind native controls on a card and in the bar.
    pub card_control: Color,
    pub bar_control: Color,
    pub text: Color,
    pub text_secondary: Color,
    /// The primary button, slider fill and heart, then the primary button under the pointer.
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    pub quiet: Color,
    pub footer: Color,
    pub field_edge: Color,
    pub hover: Color,
    pub selected: Color,
    /// The text of a selected tab.
    pub on_selected: Color,
    pub disabled: Color,
    pub disabled_fill: Color,
    pub focus: Color,
    pub track: Color,
    pub tab_strip: Color,
    pub danger: Color,
}

impl Palette {
    pub fn new(backdrop: Backdrop, high_contrast: bool) -> Self {
        if high_contrast {
            let window = Color::system(COLOR_WINDOW);
            let text = Color::system(COLOR_WINDOWTEXT);
            let highlight = Color::system(COLOR_HIGHLIGHT);
            let on_highlight = Color::system(COLOR_HIGHLIGHTTEXT);
            return Self {
                window,
                card: window,
                card_highlight: text,
                bar: window,
                bar_highlight: text,
                card_control: window,
                bar_control: window,
                text,
                text_secondary: text,
                accent: highlight,
                accent_hover: highlight,
                on_accent: on_highlight,
                quiet: window,
                footer: window,
                field_edge: text,
                hover: highlight,
                selected: highlight,
                on_selected: on_highlight,
                disabled: Color::system(COLOR_GRAYTEXT),
                disabled_fill: window,
                focus: text,
                track: text,
                tab_strip: window,
                danger: text,
            };
        }
        let acrylic = backdrop == Backdrop::Acrylic;
        Self {
            window: if acrylic { BG_TINT } else { BG_BASE },
            card: if acrylic { GLASS_CARD } else { CARD_OPAQUE },
            card_highlight: GLASS_HIGHLIGHT,
            bar: if acrylic { GLASS_BAR } else { BAR_OPAQUE },
            bar_highlight: BAR_HIGHLIGHT,
            card_control: CARD_OPAQUE,
            bar_control: BAR_OPAQUE,
            text: TEXT_PRIMARY,
            text_secondary: TEXT_SECONDARY,
            accent: ACCENT,
            accent_hover: ACCENT_STRONG,
            on_accent: BG_BASE,
            quiet: QUIET,
            footer: FOOTER,
            field_edge: FIELD_EDGE,
            hover: GLASS_HOVER,
            selected: GLASS_SELECTED,
            on_selected: ACCENT_STRONG,
            disabled: TEXT_DISABLED,
            disabled_fill: TEXT_DISABLED.faded(0.4),
            focus: ACCENT_STRONG,
            track: TRACK,
            tab_strip: TAB_STRIP,
            danger: DANGER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WCAG contrast ratio of two opaque colours.
    fn contrast(a: Color, b: Color) -> f32 {
        let luminance = |color: Color| {
            let channel = |shift: u32| {
                let value = (color.rgb >> shift & 0xff) as f32 / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn token_pairs_are_readable() {
        let white = Color::new(0xFFFFFF, 1.0);
        assert!((contrast(white, Color::new(0, 1.0)) - 21.0).abs() < 0.01);
        assert!((contrast(Color::new(0x767676, 1.0), white) - 4.54).abs() < 0.01);

        // Glass lets the desktop through: the darkest and the brightest one.
        for desktop in [BG_BASE, white] {
            let window = BG_TINT.over(desktop);
            let (card, bar) = (GLASS_CARD.over(window), GLASS_BAR.over(window));
            for surface in [card, bar, CARD_OPAQUE, BAR_OPAQUE] {
                for state in [
                    surface,
                    GLASS_HOVER.over(surface),
                    GLASS_SELECTED.over(surface),
                ] {
                    for text in [TEXT_PRIMARY, TEXT_SECONDARY, ACCENT_STRONG] {
                        // Selected rows lie on an opaque list; a selected tab has accent text.
                        let glass = surface == card || surface == bar;
                        let selected = state == GLASS_SELECTED.over(surface);
                        if text == TEXT_SECONDARY && glass && selected {
                            continue;
                        }
                        let ratio = contrast(text, state);
                        assert!(ratio >= 4.5, "{text:x?} on {state:x?}: {ratio}");
                    }
                }
                for mark in [ACCENT, DANGER] {
                    let ratio = contrast(mark, surface);
                    assert!(ratio >= 3.0, "{mark:x?} on {surface:x?}: {ratio}");
                }
            }
            assert!(contrast(TEXT_SECONDARY, FOOTER.over(card)) >= 4.5);
            assert!(contrast(TEXT_SECONDARY, TAB_STRIP.over(card)) >= 4.5);
            assert!(contrast(TEXT_PRIMARY, QUIET.over(card)) >= 4.5);
        }
        for pill in [ACCENT, ACCENT_STRONG] {
            assert!(contrast(BG_BASE, pill) >= 4.5);
        }
    }
}
