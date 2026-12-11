//! Built-in themes, config overrides and theme selection. Owned by the `config` builder.

use crate::api::{Color, Theme};

/// Default dark: warm graphite and off-white, like ink on dark paper; one amber accent.
pub fn dark() -> Theme {
    Theme {
        dark: true,
        bg: Color::rgb(0x1b1a18),
        fg: Color::rgb(0xe2ddd3),
        dim: Color::rgb(0x8e877c),
        link: Color::rgb(0xe0a458),
        code_bg: Color::rgb(0x24221f),
        quote_bar: Color::rgb(0x4d4741),
        rule: Color::rgb(0x34312d),
        sel_bg: Color::rgb(0x4b3d2a),
        heading: Color::rgb(0xf4efe6),
        scrollbar: Color::rgba(0xe2ddd348),
        task_box: Color::rgb(0x9a9388),
        ui_bg: Color::rgb(0x161513),
        ui_fg: Color::rgb(0xd5cfc4),
        ui_border: Color::rgb(0x2c2a26),
        ui_hover: Color::rgb(0x262420),
        accent: Color::rgb(0xe0a458),
        overlay_dim: Color::rgba(0x00000080),
        find_bg: Color::rgba(0xd7a62a60),
        find_cur_bg: Color::rgba(0xf0b429c0),
        caret: Color::rgb(0xe0a458),
        line_no: Color::rgb(0x5f5a53),
        cur_line_bg: Color::rgb(0x201f1c),
        syn_heading: Color::rgb(0xe0a458),
        syn_marker: Color::rgb(0x7a746b),
        syn_emph: Color::rgb(0xd9bf86),
        syn_code: Color::rgb(0xa9bf8c),
        syn_link: Color::rgb(0xe0a458),
        syn_quote: Color::rgb(0xa39c90),
        spell_err: Color::rgb(0xd9695f),
        error: Color::rgb(0xd9695f),
        code_theme: "base16-eighties.dark",
    }
}

pub fn light() -> Theme {
    Theme {
        dark: false,
        bg: Color::rgb(0xfbfbfa),
        fg: Color::rgb(0x222222),
        dim: Color::rgb(0x6c6c72),
        link: Color::rgb(0x0a5fc2),
        code_bg: Color::rgb(0xeeeeeb),
        quote_bar: Color::rgb(0xcfcfca),
        rule: Color::rgb(0xdcdcd7),
        sel_bg: Color::rgb(0xb5d5fd),
        heading: Color::rgb(0x111111),
        scrollbar: Color::rgba(0x00000048),
        task_box: Color::rgb(0x7a7a82),
        ui_bg: Color::rgb(0xf0f0ee),
        ui_fg: Color::rgb(0x333333),
        ui_border: Color::rgb(0xd6d6d1),
        ui_hover: Color::rgb(0xe2e2de),
        accent: Color::rgb(0x0a5fc2),
        overlay_dim: Color::rgba(0x00000040),
        find_bg: Color::rgba(0xffd84a80),
        find_cur_bg: Color::rgba(0xff9f1ad0),
        caret: Color::rgb(0x111111),
        line_no: Color::rgb(0xa0a0a6),
        cur_line_bg: Color::rgb(0xf3f3f0),
        syn_heading: Color::rgb(0x0b4f9e),
        syn_marker: Color::rgb(0x9a9aa0),
        syn_emph: Color::rgb(0x8a5a00),
        syn_code: Color::rgb(0x2e7d32),
        syn_link: Color::rgb(0x0a5fc2),
        syn_quote: Color::rgb(0x6c6c72),
        spell_err: Color::rgb(0xd32f2f),
        error: Color::rgb(0xc62828),
        code_theme: "InspiredGitHub",
    }
}

/// Theme names for the settings (besides "system", "dark" and "light").
pub const NAMES: &[&str] = &[
    "nord",
    "dracula",
    "gruvbox-dark",
    "gruvbox-light",
    "solarized-dark",
    "solarized-light",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "rose-pine",
    "one-dark",
    "sepia",
];

/// A named theme (None for "system", "dark", "light" and unknown names).
pub fn named(name: &str) -> Option<Theme> {
    #[rustfmt::skip]
    let p = match name {
        //                       bg        panel     fg        dim       accent    link      heading   red       green     yellow    blue
        "nord" =>             P(true,  0x2e3440, 0x292e39, 0xd8dee9, 0x8891a5, 0x88c0d0, 0x88c0d0, 0xeceff4, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, "base16-ocean.dark"),
        "dracula" =>          P(true,  0x282a36, 0x21222c, 0xf8f8f2, 0x8b93c0, 0xbd93f9, 0x8be9fd, 0xffffff, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, "base16-eighties.dark"),
        "gruvbox-dark" =>     P(true,  0x282828, 0x1d2021, 0xebdbb2, 0x928374, 0xfe8019, 0x83a598, 0xfbf1c7, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, "base16-mocha.dark"),
        "gruvbox-light" =>    P(false, 0xfbf1c7, 0xf2e5bc, 0x3c3836, 0x7c6f64, 0xaf3a03, 0x076678, 0x282828, 0x9d0006, 0x79740e, 0xb57614, 0x076678, "InspiredGitHub"),
        "solarized-dark" =>   P(true,  0x002b36, 0x00212b, 0x93a1a1, 0x6c8890, 0x268bd2, 0x268bd2, 0xeee8d5, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, "Solarized (dark)"),
        "solarized-light" =>  P(false, 0xfdf6e3, 0xeee8d5, 0x586e75, 0x839496, 0x268bd2, 0x268bd2, 0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, "Solarized (light)"),
        "catppuccin-mocha" => P(true,  0x1e1e2e, 0x181825, 0xcdd6f4, 0x8a8fa8, 0xcba6f7, 0x89b4fa, 0xe8ecff, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, "base16-ocean.dark"),
        "catppuccin-latte" => P(false, 0xeff1f5, 0xe6e9ef, 0x4c4f69, 0x8c8fa1, 0x8839ef, 0x1e66f5, 0x303446, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, "InspiredGitHub"),
        "tokyo-night" =>      P(true,  0x1a1b26, 0x16161e, 0xc0caf5, 0x737aa2, 0x7aa2f7, 0x7dcfff, 0xe0e6ff, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, "base16-ocean.dark"),
        "rose-pine" =>        P(true,  0x191724, 0x1f1d2e, 0xe0def4, 0x908caa, 0xebbcba, 0x9ccfd8, 0xf2f0ff, 0xeb6f92, 0x9ccfd8, 0xf6c177, 0xc4a7e7, "base16-eighties.dark"),
        "one-dark" =>         P(true,  0x282c34, 0x21252b, 0xabb2bf, 0x7f848e, 0x61afef, 0x61afef, 0xe6e6e6, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, "base16-ocean.dark"),
        "sepia" =>            P(false, 0xf4ecd8, 0xebe1c8, 0x433422, 0x8a7a62, 0xa0522d, 0x8b4513, 0x2e2416, 0xb03a2e, 0x5b7a2a, 0xa06a00, 0x3b5f8a, "InspiredGitHub"),
        _ => return None,
    };
    Some(build(p))
}

/// A compact palette: dark?, bg, panel, fg, dim, accent, link, heading, red, green,
/// yellow, blue, syntect code theme.
struct P(bool, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, u32, &'static str);

fn mix(a: Color, b: Color, t: f32) -> Color {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: 255 }
}

fn with_alpha(c: Color, a: u8) -> Color {
    Color { a, ..c }
}

/// Derive every theme colour from a palette.
fn build(p: P) -> Theme {
    let P(dark, bg, panel, fg, dim, accent, link, heading, red, green, yellow, blue, code) = p;
    let (bg, panel, fg, dim, accent) = (Color::rgb(bg), Color::rgb(panel), Color::rgb(fg), Color::rgb(dim), Color::rgb(accent));
    let (red, yellow) = (Color::rgb(red), Color::rgb(yellow));
    Theme {
        dark,
        bg,
        fg,
        dim,
        link: Color::rgb(link),
        code_bg: mix(bg, fg, 0.06),
        quote_bar: mix(bg, fg, 0.28),
        rule: mix(bg, fg, 0.15),
        sel_bg: mix(bg, accent, if dark { 0.32 } else { 0.25 }),
        heading: Color::rgb(heading),
        scrollbar: with_alpha(fg, 0x48),
        task_box: dim,
        ui_bg: panel,
        ui_fg: mix(panel, fg, 0.92),
        ui_border: mix(panel, fg, 0.13),
        ui_hover: mix(panel, fg, 0.08),
        accent,
        overlay_dim: Color::rgba(if dark { 0x00000080 } else { 0x00000040 }),
        find_bg: with_alpha(yellow, 0x60),
        find_cur_bg: with_alpha(yellow, 0xc0),
        caret: Color::rgb(heading),
        line_no: mix(bg, fg, 0.35),
        cur_line_bg: mix(bg, fg, 0.035),
        syn_heading: Color::rgb(blue),
        syn_marker: dim,
        syn_emph: yellow,
        syn_code: Color::rgb(green),
        syn_link: Color::rgb(link),
        syn_quote: dim,
        spell_err: red,
        error: red,
        code_theme: code,
    }
}

/// The theme for a config: `cfg.theme` is "system", "dark" or "light". For "system",
/// `system_dark` is the portal color-scheme (None = unknown, falls back to dark).
/// Color overrides from `[colors.dark]` / `[colors.light]` ("#rrggbb" or "#rrggbbaa",
/// keyed by Theme field name) are applied on top. Unknown keys and bad values are ignored.
#[allow(dead_code, unused_variables)] // SKELETON (config builder)
pub fn resolve(cfg: &crate::config::Config, system_dark: Option<bool>) -> Theme {
    let _ = (cfg, system_dark);
    todo!("config builder")
}
