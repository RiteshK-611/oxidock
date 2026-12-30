//! Optional `%APPDATA%\oxidock\settings.ini`, read once at startup and never written.
//! Lines are `key = value`, `#` starts a comment.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Resting icon size (points). The default is close to the native taskbar's.
    pub icon_size: f32,
    /// Icon size right under the cursor, as a multiple of `icon_size`.
    pub magnification: f32,
    /// Hover time on an icon before its previews open.
    pub preview_delay_ms: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { icon_size: 30.0, magnification: 2.0, preview_delay_ms: 350.0 }
    }
}

impl Settings {
    pub fn load() -> Self {
        std::env::var_os("APPDATA")
            .and_then(|dir| std::fs::read_to_string(std::path::Path::new(&dir).join("oxidock").join("settings.ini")).ok())
            .map_or_else(Self::default, |text| Self::parse(&text))
    }

    /// Unknown keys and unreadable values keep the default; numbers out of range are clamped.
    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        // Notepad may put a byte order mark before the first key.
        for line in text.trim_start_matches('\u{feff}').lines() {
            let Some((key, value)) = line.split('#').next().and_then(|l| l.split_once('=')) else { continue };
            let Some(v) = value.trim().parse::<f32>().ok().filter(|v| v.is_finite()) else { continue };
            match key.trim() {
                "icon_size" => s.icon_size = v.clamp(20.0, 40.0),
                "magnification" => s.magnification = v.clamp(1.0, 2.5),
                "preview_delay_ms" => s.preview_delay_ms = v.clamp(0.0, 2000.0),
                _ => {}
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_keys() {
        let s = Settings::parse("\u{feff}icon_size = 36\r\n# magnification = 1.1\r\nmagnification=1.5 # less\r\n  preview_delay_ms =  0\r\n");
        assert_eq!(s, Settings { icon_size: 36.0, magnification: 1.5, preview_delay_ms: 0.0 });
    }

    #[test]
    fn clamps_out_of_range() {
        let s = Settings::parse("icon_size = 5\nmagnification = 9\npreview_delay_ms = -1");
        assert_eq!(s, Settings { icon_size: 20.0, magnification: 2.5, preview_delay_ms: 0.0 });
    }

    #[test]
    fn ignores_what_it_cannot_read() {
        let s = Settings::parse("icon_size = big\nmagnification = NaN\npreview_delay_ms\nshine = 3\n=\n");
        assert_eq!(s, Settings::default());
    }
}
