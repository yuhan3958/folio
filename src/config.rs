use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub font: String,
    pub font_size: f32,
    pub tab_size: usize,
    pub spaces: bool,
    pub wrap: bool,
    pub autosave: bool,
    pub auto_compile: bool,
    pub debounce_ms: u64,
    pub zoom: f32,
    pub dark: bool,
    pub explorer: bool,
    pub preview: bool,
    pub language: bool,
    pub window_size: [f32; 2],
    pub window_pos: Option<[f32; 2]>,
    pub recent_files: Vec<PathBuf>,
    pub recent_projects: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font: String::new(),
            font_size: 15.,
            tab_size: 4,
            spaces: true,
            wrap: false,
            autosave: false,
            auto_compile: true,
            debounce_ms: 200,
            zoom: 1.,
            dark: true,
            explorer: true,
            preview: true,
            language: true,
            window_size: [1200., 760.],
            window_pos: None,
            recent_files: Vec::new(),
            recent_projects: Vec::new(),
        }
    }
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Folio")
}

impl Config {
    pub fn load() -> Self {
        let Ok(text) = fs::read_to_string(data_dir().join("settings.toml")) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        let mut config = Self::default();
        let Ok(table) = text.parse::<toml::Table>() else {
            return config;
        };
        macro_rules! fields {
            ($($field:ident),*) => {$(
                if let Some(value) = table.get(stringify!($field))
                    && let Ok(value) = value.clone().try_into() { config.$field = value; }
            )*};
        }
        fields!(
            font,
            font_size,
            tab_size,
            spaces,
            wrap,
            autosave,
            auto_compile,
            debounce_ms,
            zoom,
            dark,
            explorer,
            preview,
            language,
            window_size,
            window_pos,
            recent_files,
            recent_projects
        );
        config.font_size = finite(config.font_size, 15., 9., 36.);
        config.zoom = finite(config.zoom, 1., 0.2, 4.);
        config.tab_size = config.tab_size.clamp(1, 8);
        config.debounce_ms = config.debounce_ms.clamp(50, 2000);
        config.window_size[0] = finite(config.window_size[0], 1200., 520., 8000.);
        config.window_size[1] = finite(config.window_size[1], 760., 340., 8000.);
        config.window_pos = config
            .window_pos
            .filter(|p| p.iter().all(|v| v.is_finite()));
        config
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = data_dir();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        crate::document::write_atomic(&dir.join("settings.toml"), text.as_bytes())
            .map_err(|e| e.to_string())
    }
}

fn finite(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovers_invalid_fields() {
        let config = super::Config::parse("wrap = true\nfont_size = 'broken'\ntab_size = 100");
        assert!(config.wrap);
        assert_eq!(config.font_size, 15.);
        assert_eq!(config.tab_size, 8);
    }
}
