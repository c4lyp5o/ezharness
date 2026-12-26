//! Colors. Truecolor when the terminal supports it, otherwise the nearest
//! xterm-256 color, so the palette looks right almost everywhere.
use ratatui::style::{Color, Modifier, Style};
use std::sync::OnceLock;

static TRUECOLOR: OnceLock<bool> = OnceLock::new();

fn detect() -> bool {
    if let Ok(v) = std::env::var("EZHARNESS_COLOR") {
        return !matches!(v.to_ascii_lowercase().as_str(), "256" | "ansi" | "basic" | "no");
    }
    let ct = std::env::var("COLORTERM").unwrap_or_default().to_lowercase();
    if ct.contains("truecolor") || ct.contains("24bit") {
        return true;
    }
    let tp = std::env::var("TERM_PROGRAM").unwrap_or_default();
    if matches!(tp.as_str(), "iTerm.app" | "WezTerm" | "vscode" | "ghostty" | "Hyper" | "Tabby" | "rio" | "WarpTerminal" | "zed") {
        return true;
    }
    for k in ["KITTY_WINDOW_ID", "WT_SESSION", "ALACRITTY_SOCKET", "ALACRITTY_LOG", "KONSOLE_VERSION", "WEZTERM_EXECUTABLE", "GHOSTTY_RESOURCES_DIR"] {
        if std::env::var_os(k).is_some() {
            return true;
        }
    }
    if std::env::var("VTE_VERSION").ok().and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v >= 3600) {
        return true;
    }
    let term = std::env::var("TERM").unwrap_or_default();
    ["truecolor", "direct", "kitty", "alacritty", "wezterm", "ghostty", "foot"].iter().any(|t| term.contains(t))
}

pub fn truecolor() -> bool {
    *TRUECOLOR.get_or_init(detect)
}

fn nearest256(r: u8, g: u8, b: u8) -> u8 {
    let level = |v: u8| -> u8 {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            ((v as u16 - 35) / 40) as u8
        }
    };
    let value = |l: u8| -> u8 { if l == 0 { 0 } else { 55 + 40 * l } };
    let (lr, lg, lb) = (level(r), level(g), level(b));
    let cube = 16 + 36 * lr + 6 * lg + lb;
    let avg = (r as u16 + g as u16 + b as u16) / 3;
    let gi = if avg > 238 { 23 } else { (avg.saturating_sub(3) / 10).min(23) as u8 };
    let gv = 8 + 10 * gi;
    let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
    let dc = d(r, value(lr)) + d(g, value(lg)) + d(b, value(lb));
    let dg = d(r, gv) + d(g, gv) + d(b, gv);
    if dg < dc { 232 + gi } else { cube }
}

static PLAIN: OnceLock<bool> = OnceLock::new();

/// `NO_COLOR` set and not empty (no-color.org) means the terminal's own
/// colors only, for light themes and readers who need them. Bold, italics and
/// the ❯ marks still show the structure.
fn plain(no_color: Option<std::ffi::OsString>) -> bool {
    no_color.is_some_and(|v| !v.is_empty())
}

pub fn rgb(r: u8, g: u8, b: u8) -> Color {
    if *PLAIN.get_or_init(|| plain(std::env::var_os("NO_COLOR"))) {
        Color::Reset
    } else if truecolor() {
        Color::Rgb(r, g, b)
    } else {
        Color::Indexed(nearest256(r, g, b))
    }
}

/// Blend two RGB triples (t in 0..=1) — used for the logo gradient.
pub fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> Color {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    rgb(l(a.0, b.0), l(a.1, b.1), l(a.2, b.2))
}

pub const GOLD: (u8, u8, u8) = (242, 184, 75);
pub const CORAL: (u8, u8, u8) = (255, 126, 95);
pub const VIOLET: (u8, u8, u8) = (178, 140, 255);

pub fn accent() -> Color { rgb(GOLD.0, GOLD.1, GOLD.2) }
pub fn soul() -> Color { rgb(VIOLET.0, VIOLET.1, VIOLET.2) }
pub fn user() -> Color { rgb(122, 170, 247) }
pub fn ok() -> Color { rgb(132, 204, 122) }
pub fn warn() -> Color { rgb(232, 182, 92) }
pub fn err() -> Color { rgb(240, 113, 120) }
pub fn info() -> Color { rgb(118, 196, 228) }
pub fn text() -> Color { rgb(222, 225, 236) }
pub fn dim() -> Color { rgb(132, 138, 160) }
pub fn faint() -> Color { rgb(84, 88, 110) }
pub fn border() -> Color { rgb(64, 68, 90) }
pub fn code_bg() -> Color { rgb(30, 32, 45) }
pub fn panel_bg() -> Color { rgb(24, 25, 36) }
pub fn sel_bg() -> Color { rgb(48, 52, 80) }
pub fn add_bg() -> Color { rgb(25, 54, 36) }
pub fn del_bg() -> Color { rgb(66, 28, 34) }
pub fn add_fg() -> Color { rgb(152, 222, 142) }
pub fn del_fg() -> Color { rgb(244, 142, 142) }
pub fn kw() -> Color { rgb(200, 146, 234) }
pub fn string() -> Color { rgb(166, 212, 130) }
pub fn number() -> Color { rgb(242, 170, 110) }
pub fn comment() -> Color { rgb(112, 120, 144) }
pub fn type_() -> Color { rgb(110, 200, 222) }
pub fn func() -> Color { rgb(130, 172, 255) }
pub fn link() -> Color { rgb(110, 180, 250) }

pub fn fg(c: Color) -> Style { Style::new().fg(c) }
pub fn bold(c: Color) -> Style { Style::new().fg(c).add_modifier(Modifier::BOLD) }
pub fn italic(c: Color) -> Style { Style::new().fg(c).add_modifier(Modifier::ITALIC) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearest_256_is_sane() {
        assert_eq!(nearest256(0, 0, 0), 16);
        assert_eq!(nearest256(255, 255, 255), 231);
        assert!((232..=255).contains(&nearest256(128, 128, 128)));
        assert_eq!(nearest256(255, 0, 0), 196);
    }

    #[test]
    fn no_color_means_the_terminals_own_colors() {
        assert!(plain(Some("1".into())));
        assert!(!plain(Some("".into())), "empty is unset, as the convention says");
        assert!(!plain(None));
    }
}
