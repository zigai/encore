use std::fmt;
use std::path::PathBuf;

use serde::Serialize;

use crate::term;

/// A layer of configuration, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The type's `Default`.
    Default,
    /// The machine-wide file.
    System,
    /// The file in the user's config directory.
    User,
    /// The file found from the current directory upward.
    Project,
    /// The file named by `--config` or `APP_CONFIG`, which replaces the other files.
    Explicit,
    /// Environment variables.
    Env,
    /// Command-line flags.
    Flag,
}

/// Where a value came from.
///
/// `Display` gives a short text such as `/etc/app/config.toml:3` or
/// `environment variable APP_PORT`, with control characters escaped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Origin {
    /// The layer that supplied the value.
    pub layer: Layer,
    /// The file, for a file layer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The line in the file, counted from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// The environment variable or the flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Origin {
    pub(super) const fn new(layer: Layer) -> Self {
        return Self {
            layer,
            path: None,
            line: None,
            name: None,
        };
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = term::escape_controls(self.name.as_deref().unwrap_or_default());
        if let Some(path) = &self.path {
            let shown = path.display().to_string();
            f.write_str(&term::escape_controls(&shown))?;
            if let Some(line) = self.line {
                write!(f, ":{line}")?;
            }
            return Ok(());
        }

        return match self.layer {
            Layer::Env => write!(f, "environment variable {name}"),
            Layer::Flag => write!(f, "flag {name}"),
            _ => f.write_str("default"),
        };
    }
}
