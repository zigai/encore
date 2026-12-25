//! Layered TOML, environment and flag configuration with the origin of every value.
//!
//! Describe an application's type with a [`Loader`]. Loading creates no file, and no
//! error or `doctor` row repeats a configured value.

mod de;
mod doctor;
mod error;
mod flags;
mod loader;
mod origin;
mod path;
mod schema;
mod sources;

pub use error::{ConfigError, Problem};
pub use flags::ConfigArgs;
pub use loader::{Config, ConfigFile, Key, Loader, Setting, UnknownKey};
pub use origin::{Layer, Origin};
