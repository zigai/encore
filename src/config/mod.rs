//! Layered TOML, environment and flag configuration with the origin of every value.
//!
//! Describe an application's type with a [`Loader`], which also runs the `config`
//! command. Loading creates no file, and no error or `doctor` row repeats a value.

mod command;
mod de;
mod doctor;
mod document;
mod error;
mod flags;
mod loader;
mod origin;
mod path;
mod render;
mod schema;
mod sources;
mod store;

pub use command::CommandArgs;
pub use error::{ConfigError, Problem};
pub use flags::ConfigArgs;
pub use loader::{Config, ConfigFile, Key, Loader, Setting, UnknownKey};
pub use origin::{Layer, Origin};
