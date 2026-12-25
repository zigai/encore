//! Full `doctor` diagnostic report model, PATH copy checker, and text/JSON renderers.

mod checks;
mod render;
mod report;

pub use checks::{check_path_copies, check_path_copies_in};
pub use render::{RenderOptions, abbreviate_home, render_json, render_text};
pub use report::{
    BuildInfo, Check, CheckStatus, ConfigPath, ConfigStatus, Env, EnvSecrets, Fix, FixResult,
    InstallInfo, Paths, Report, Summary,
};
