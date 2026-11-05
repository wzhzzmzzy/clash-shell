use crate::{
    app::SourceState,
    config::{ColorScheme, LogLevel},
};
use ratatui::style::{Color, Style, Stylize};

// Only this module knows theme hues. Views use the semantic roles in Theme.
#[derive(Clone, Copy)]
struct Palette {
    base: Color,
    text: Color,
    muted: Color,
    surface: Color,
    red: Color,
    orange: Color,
    yellow: Color,
    green: Color,
    cyan: Color,
    purple: Color,
}
impl From<ColorScheme> for Palette {
    fn from(scheme: ColorScheme) -> Self {
        use Color::Rgb;
        match scheme {
            // https://github.com/catppuccin/palette/blob/main/palette.json (Mocha)
            ColorScheme::Catppuccin => Self {
                base: Rgb(30, 30, 46),
                text: Rgb(205, 214, 244),
                muted: Rgb(147, 153, 178),
                surface: Rgb(49, 50, 68),
                red: Rgb(243, 139, 168),
                orange: Rgb(250, 179, 135),
                yellow: Rgb(249, 226, 175),
                green: Rgb(166, 227, 161),
                cyan: Rgb(137, 220, 235),
                purple: Rgb(203, 166, 247),
            },
            // https://github.com/microsoft/vscode/blob/main/extensions/theme-monokai/themes/monokai-color-theme.json
            ColorScheme::Monokai => Self {
                base: Rgb(39, 40, 34),
                text: Rgb(248, 248, 242),
                muted: Rgb(144, 144, 138),
                surface: Rgb(62, 61, 50),
                red: Rgb(249, 38, 114),
                orange: Rgb(253, 151, 31),
                yellow: Rgb(230, 219, 116),
                green: Rgb(166, 226, 46),
                cyan: Rgb(102, 217, 239),
                purple: Rgb(174, 129, 255),
            },
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub canvas: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub focus: Color,
    pub shortcut: Color,
    pub selection_fg: Color,
    pub selection_bg: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    pub download: Color,
    pub upload: Color,
    pub memory: Color,
}
impl From<ColorScheme> for Theme {
    fn from(scheme: ColorScheme) -> Self {
        let p = Palette::from(scheme);
        let focus = match scheme {
            ColorScheme::Catppuccin => p.purple,
            ColorScheme::Monokai => p.green,
        };
        Self {
            canvas: p.base,
            text: p.text,
            muted: p.muted,
            border: mix(p.surface, p.muted, 55),
            focus,
            shortcut: p.orange,
            selection_fg: p.base,
            selection_bg: focus,
            success: p.green,
            warning: p.yellow,
            // Classic Monokai pink needs a little foreground tint for small status text.
            error: if scheme == ColorScheme::Monokai {
                mix(p.red, p.text, 20)
            } else {
                p.red
            },
            info: p.cyan,
            download: p.cyan,
            upload: p.purple,
            memory: p.green,
        }
    }
}
impl Theme {
    pub fn selected(self) -> Style {
        Style::default()
            .fg(self.selection_fg)
            .bg(self.selection_bg)
            .bold()
    }
    pub fn status(self, color: Color) -> Style {
        // A status badge keeps its meaning and contrast inside a selected row.
        Style::default().fg(color).bg(self.canvas).bold()
    }
    pub fn source(self, state: &SourceState) -> Color {
        match state {
            SourceState::Stale(_) => self.warning,
            SourceState::Loading => self.info,
            SourceState::Live | SourceState::Unsupported => self.muted,
        }
    }
    pub fn log_level(self, level: LogLevel) -> Color {
        match level {
            LogLevel::Error => self.error,
            LogLevel::Warning => self.warning,
            LogLevel::Info => self.info,
            LogLevel::Debug | LogLevel::Silent => self.muted,
        }
    }
    pub fn gradient(self, color: Color) -> colorgrad::LinearGradient {
        let colors = [mix(self.canvas, color, 55), color].map(|c| {
            let [r, g, b] = rgb(c);
            colorgrad::Color::from_rgba8(r, g, b, 255)
        });
        colorgrad::GradientBuilder::new()
            .colors(&colors)
            .build::<colorgrad::LinearGradient>()
            .expect("valid theme gradient")
    }
}
fn rgb(color: Color) -> [u8; 3] {
    let Color::Rgb(r, g, b) = color else {
        unreachable!("palettes use RGB colors")
    };
    [r, g, b]
}
fn mix(base: Color, tint: Color, percent: u16) -> Color {
    let b = rgb(base);
    let t = rgb(tint);
    let c = std::array::from_fn::<_, 3, _>(|i| {
        ((u16::from(b[i]) * (100 - percent) + u16::from(t[i]) * percent) / 100) as u8
    });
    Color::Rgb(c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Color) -> f64 {
        rgb(color)
            .into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(c, weight)| {
                let c = f64::from(c) / 255.0;
                weight
                    * if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
            })
            .sum()
    }
    fn contrast(a: Color, b: Color) -> f64 {
        let a = luminance(a);
        let b = luminance(b);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    #[test]
    fn theme_text_and_selection_remain_readable() {
        for scheme in ColorScheme::ALL {
            let t = Theme::from(scheme);
            for color in [
                t.text, t.muted, t.focus, t.shortcut, t.success, t.warning, t.error, t.info,
            ] {
                assert!(
                    contrast(color, t.canvas) >= 4.5,
                    "{scheme:?}: {color:?} is hard to read"
                );
            }
            assert!(contrast(t.selection_fg, t.selection_bg) >= 4.5);
            assert!(
                contrast(t.selection_bg, t.canvas) >= 3.0,
                "selection must stand out"
            );
        }
    }
}
