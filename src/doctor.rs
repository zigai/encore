//! `doctor` diagnostics: a check runner with repairs, built-in checks, a ready-made
//! command, the report model and its text and JSON renderers.
//!
//! Register checks on a [`Doctor`], then add its command to a derive CLI with
//! [`DoctorArgs`] or to a runtime-built one with [`Doctor::command`]. A run without
//! `--fix` changes nothing; a check function must keep to that too, and one marked
//! with [`CheckSpec::network`] is the only kind that may contact a server.

mod binary;
mod checks;
mod command;
mod install;
mod render;
mod report;
mod runner;

pub use binary::check_binary;
#[cfg(unix)]
pub use checks::check_socket;
pub use checks::{
    check_config_file, check_dir_writable, check_path_copies, check_path_copies_in, config_status,
};
#[cfg(feature = "testing")]
pub(crate) use command::is_own_arg;
pub use command::{DoctorArgs, Options};
#[cfg(feature = "logs")]
pub(crate) use render::escape_json;
pub use render::{RenderOptions, abbreviate_home, render_json, render_text};
pub use report::{
    BuildInfo, Check, CheckStatus, ConfigPath, ConfigStatus, DirPath, Env, EnvSecrets, Fix,
    FixResult, InstallInfo, NamedPath, Paths, Report, Summary,
};
pub use runner::{CheckSpec, Doctor, DoctorError, Outcome, Repair};
