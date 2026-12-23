//! Where a profile lives on each OS, and what it holds.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;

use crate::{Db, Settings};

/// A profile ties together the settings file, the database and the webview's
/// own data directory (cookies, localStorage, cache).
pub struct Profile {
    pub dir: PathBuf,
    pub settings: Settings,
    pub db: Db,
    /// Private windows keep nothing on disk.
    pub private: bool,
}

impl Profile {
    /// Standard location per platform:
    /// Linux `~/.local/share/lightbrowser`, macOS
    /// `~/Library/Application Support/org.LightBrowser.LightBrowser`,
    /// Windows `%APPDATA%\LightBrowser\LightBrowser\data`.
    pub fn default_dir() -> Result<PathBuf> {
        if let Ok(custom) = std::env::var("LIGHTBROWSER_PROFILE") {
            return Ok(PathBuf::from(custom));
        }
        let dirs = ProjectDirs::from("org", "LightBrowser", "LightBrowser")
            .context("could not determine a profile directory for this platform")?;
        Ok(dirs.data_dir().to_path_buf())
    }

    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating profile directory {}", dir.display()))?;
        let settings = Settings::load(&dir.join("settings.json"));
        let db = Db::open(&dir.join("profile.sqlite"))?;
        Ok(Self {
            dir,
            settings,
            db,
            private: false,
        })
    }

    /// A private session: settings are read, nothing is written back, and
    /// history lives only in memory.
    pub fn open_private(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let settings = Settings::load(&dir.join("settings.json"));
        Ok(Self {
            dir,
            settings,
            db: Db::open_memory()?,
            private: true,
        })
    }

    pub fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    pub fn filter_cache_dir(&self) -> PathBuf {
        self.dir.join("filters")
    }

    /// Where the webview keeps cookies and local storage.
    pub fn webview_data_dir(&self) -> PathBuf {
        self.dir.join("webview")
    }

    pub fn download_dir(&self) -> PathBuf {
        self.settings.download_dir.clone().unwrap_or_else(|| {
            directories::UserDirs::new()
                .and_then(|u| u.download_dir().map(Path::to_path_buf))
                .unwrap_or_else(|| self.dir.join("downloads"))
        })
    }

    pub fn save_settings(&self) -> Result<()> {
        if self.private {
            return Ok(()); // a private window never writes settings back
        }
        self.settings.save(&self.settings_path())
    }
}
