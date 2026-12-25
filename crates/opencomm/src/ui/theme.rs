//! Colors, text sizes and the global look that every view reads.

use super::i18n::Lang;
use gpui::{App, FontFeatures, Global, Hsla, Pixels, Rgba, px, rgb};
use gpui_component::{Theme, ThemeMode};
use opencomm_core::{
    config::{ChannelConfig, Config, TimeFormat},
    model::ChannelIndex,
};
use std::sync::Arc;

pub const BACKGROUND: u32 = 0x0F172A;
pub const TEXT: u32 = 0xF8FAFC;
pub const CARD: u32 = 0x1B2336;
pub const SURFACE: u32 = 0x272F42;
/// A pressed neutral control.
pub const PRESSED: u32 = 0x3B475E;
pub const MUTED_TEXT: u32 = 0x94A3B8;
/// Secondary text on [`SURFACE`], where [`MUTED_TEXT`] has too little contrast at a distance.
pub const SOFT_TEXT: u32 = 0xCBD5E1;
pub const BORDER: u32 = 0x475569;
pub const ACCENT: u32 = 0x22C55E;
pub const ACCENT_PRESSED: u32 = 0x16A34A;
/// A chosen option.
pub const CHOSEN: u32 = 0x1C4532;
pub const CHOSEN_PRESSED: u32 = 0x276749;
pub const DANGER: u32 = 0xEF4444;
pub const DANGER_PRESSED: u32 = 0xF87171;
pub const WARNING: u32 = 0xFBBF24;
pub const WARNING_PRESSED: u32 = 0xF59E0B;
/// Text on accent, warning and danger fills.
pub const ON_FILL: u32 = 0x0B1120;

/// No text is smaller than this, whatever the scale.
pub const MIN_TEXT_PX: f32 = 14.;
pub const MIN_SCALE: f64 = 0.8;
pub const MAX_SCALE: f64 = 1.6;

/// Colors offered for channels, also used in this order for channels without one. All of them
/// reach a contrast of 4.5 on the card background.
pub const CHANNEL_COLORS: [u32; 10] = [
    0x38BDF8, 0xFACC15, 0x4ADE80, 0xFB923C, 0xC084FC, 0xF472B6, 0x2DD4BF, 0xA3E635, 0xF87171,
    0x93C5FD,
];

/// What the configuration says about the look. Rebuilt on every configuration change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Scale of the chat log.
    pub log: f32,
    /// Scale of bars, buttons and sheets. It follows the log less far, so the controls still fit.
    pub chrome: f32,
    pub lang: Lang,
    pub time: TimeFormat,
}

impl Global for Look {}

impl Look {
    pub fn from_config(config: &Config) -> Self {
        let log = clamp_scale(config.ui.font_scale) as f32;
        Self {
            log,
            chrome: log.clamp(0.9, 1.25),
            lang: Lang::resolve(config.ui.language),
            time: config.ui.time_format,
        }
    }

    pub fn get(cx: &App) -> Self {
        *cx.global::<Self>()
    }

    pub fn log_text(&self, base: f32) -> Pixels {
        px((base * self.log).max(MIN_TEXT_PX))
    }

    pub fn text(&self, base: f32) -> Pixels {
        px((base * self.chrome).max(MIN_TEXT_PX))
    }
}

/// The configuration allows more than the layout can show.
pub fn clamp_scale(scale: f64) -> f64 {
    scale.clamp(MIN_SCALE, MAX_SCALE)
}

/// Log text and chrome text in the current scale.
pub fn log_text(base: f32, cx: &App) -> Pixels {
    Look::get(cx).log_text(base)
}

pub fn text(base: f32, cx: &App) -> Pixels {
    Look::get(cx).text(base)
}

/// A window as low as this keeps its room for the log. With large text two messages need more.
pub fn is_low(height: Pixels, cx: &App) -> bool {
    height < px(700.) || height < log_text(500., cx)
}

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Digits of equal width, so times and levels do not wobble.
pub fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

fn parse_hex(text: &str) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    (digits.len() == 6 && digits.is_ascii()).then_some(())?;
    u32::from_str_radix(digits, 16).ok()
}

pub fn hex(color: u32) -> String {
    format!("#{color:06X}")
}

/// Color of a channel as text or fill on the dark background. A dark color from the configuration
/// is made lighter until it can be read.
pub fn channel_color(config: &Config, channel: ChannelIndex) -> Hsla {
    let position = config.channels.iter().position(|c| c.index == channel);
    let hex = position
        .and_then(|ix| config.channels.get(ix))
        .and_then(configured_color)
        .unwrap_or_else(|| automatic_color(position.unwrap_or(usize::from(channel.number()))));
    readable(hex)
}

pub fn configured_color(channel: &ChannelConfig) -> Option<u32> {
    channel.color.as_deref().and_then(parse_hex)
}

pub fn automatic_color(position: usize) -> u32 {
    CHANNEL_COLORS[position % CHANNEL_COLORS.len()]
}

fn luminance(color: Rgba) -> f32 {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// WCAG contrast ratio.
#[cfg(test)]
fn contrast(a: u32, b: u32) -> f32 {
    contrast_rgba(rgb(a), rgb(b))
}

pub fn contrast_rgba(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `part` of one color over another.
#[cfg(test)]
pub fn mix(over: u32, under: u32, part: f32) -> Rgba {
    let (over, under) = (rgb(over), rgb(under));
    let mix = |over: f32, under: f32| over * part + under * (1. - part);
    Rgba {
        r: mix(over.r, under.r),
        g: mix(over.g, under.g),
        b: mix(over.b, under.b),
        a: 1.,
    }
}

fn readable(hex: u32) -> Hsla {
    let mut color: Hsla = rgb(hex).into();
    while color.l < 0.95 && contrast_rgba(color.into(), rgb(CARD)) < 5.0 {
        color.l += 0.03;
    }
    color
}

/// Applies the look to gpui-component, which draws the text fields and menus.
pub fn install(look: Look, cx: &mut App) {
    cx.set_global(look);
    // The mode reloads every color, so it comes first.
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.background = color(BACKGROUND);
        theme.foreground = color(TEXT);
        theme.muted_foreground = color(MUTED_TEXT);
        theme.secondary = color(SURFACE);
        theme.border = color(BORDER);
        theme.input = color(BORDER);
        theme.ring = color(TEXT);
        theme.caret = color(ACCENT);
        theme.primary = color(ACCENT);
        theme.button_primary = color(ACCENT);
        theme.button_primary_hover = color(ACCENT);
        theme.button_primary_active = color(ACCENT_PRESSED);
        theme.button_primary_foreground = color(ON_FILL);
        theme.radius = px(10.);
        theme.font_size = look.text(16.);
    });
    gpui_component::set_locale(look.lang.code());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_color_is_readable_on_its_background() {
        for background in [BACKGROUND, CARD, SURFACE, CHOSEN] {
            assert!(contrast(TEXT, background) > 7.0);
            assert!(contrast(SOFT_TEXT, background) > 7.0);
        }
        assert!(contrast(MUTED_TEXT, BACKGROUND) > 4.5);
        assert!(contrast(MUTED_TEXT, CARD) > 4.5);
        for fill in [
            ACCENT,
            ACCENT_PRESSED,
            DANGER,
            DANGER_PRESSED,
            WARNING,
            WARNING_PRESSED,
        ] {
            assert!(contrast(ON_FILL, fill) > 4.5, "{fill:06X}");
        }
        for color in CHANNEL_COLORS {
            assert!(contrast(color, CARD) > 4.5, "{color:06X}");
        }
    }

    #[test]
    fn a_dark_channel_color_is_made_readable() {
        for dark in [0x000000, 0x0000FF, 0x7F1D1D, 0x1B2336] {
            let shown = readable(dark);
            assert!(contrast_rgba(shown.into(), rgb(CARD)) >= 4.5, "{dark:06X}");
        }
    }

    #[test]
    fn colors_come_from_the_configuration_or_the_palette() {
        let channel = |n| ChannelIndex::new(n).unwrap();
        let mut config = Config {
            channels: vec![
                ChannelConfig::new(channel(3), "A"),
                ChannelConfig::new(channel(9), "B"),
            ],
            ..Config::default()
        };
        assert_eq!(channel_color(&config, channel(9)), color(CHANNEL_COLORS[1]));
        config.channels[1].color = Some("#FFFFFF".into());
        assert_eq!(channel_color(&config, channel(9)), color(0xFFFFFF));
        assert_eq!(parse_hex("#12"), None);
        assert_eq!(parse_hex("#ñññ"), None);
    }

    #[test]
    fn no_text_is_smaller_than_the_minimum() {
        let mut config = Config::default();
        for scale in [0.5, 0.8, 1.0, 1.6, 4.0] {
            config.ui.font_scale = scale;
            let look = Look::from_config(&config);
            assert!(look.log_text(14.) >= px(MIN_TEXT_PX));
            assert!(look.text(14.) >= px(MIN_TEXT_PX));
            assert!((0.8..=1.6).contains(&look.log));
        }
        config.ui.font_scale = 1.6;
        assert_eq!(Look::from_config(&config).log_text(20.), px(32.));
    }
}
