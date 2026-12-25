use std::error::Error;
use std::ffi::OsStr;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::loader::{ConfigFile, Loader};
use super::sources::{self, ReadError};
use crate::doctor::{CheckSpec, ConfigPath, ConfigStatus, Doctor, Fix, Outcome};

const FILE_CHECK: &str = "config.file";
const KEYS_CHECK: &str = "config.keys";
const GROUP: &str = "Config";

impl<T> Loader<T>
where
    T: DeserializeOwned + Serialize + Default + 'static,
{
    /// Adds the checks `config.file`, for unreadable and invalid configuration, and
    /// `config.keys`, for unknown keys, and shows the variables that are set.
    ///
    /// Secret variables are shown by name only, and so is every variable while the
    /// configuration does not load, as one may hold a value in the wrong place.
    #[must_use]
    pub fn register(&self, mut doctor: Doctor) -> Doctor {
        let loads = self.inspect().is_ok();
        let set = self.variables();

        for key in self.keys() {
            let Some(variable) = key.variable else {
                continue;
            };
            if !set.contains_key(OsStr::new(&variable)) {
                continue;
            }
            doctor = if loads && !key.secret {
                doctor.env(variable)
            } else {
                doctor.secret_env(variable)
            };
        }
        doctor = doctor.env(self.config_variable());

        let loader = self.clone();
        let file = CheckSpec::new(FILE_CHECK, GROUP, move || {
            return Ok::<_, Box<dyn Error + Send + Sync>>(loader.file_check());
        });
        let loader = self.clone();
        let keys = CheckSpec::new(KEYS_CHECK, GROUP, move || {
            let config = loader.inspect()?;
            let unknown = config.unknown_keys();
            if unknown.is_empty() {
                return Ok(Outcome::ok("no unknown keys"));
            }
            let noun = if unknown.len() == 1 { "key" } else { "keys" };
            let outcome = Outcome::warn(format!("{} unknown {noun}", unknown.len()))
                .fix(Fix::manual("Remove or rename the unknown keys"));

            return Ok(unknown.iter().fold(outcome, |outcome, key| {
                return outcome.detail(key.to_string());
            }));
        })
        .needs(FILE_CHECK);

        return doctor.check(file).check(keys);
    }

    fn file_check(&self) -> Outcome {
        if self.skips_files() {
            return Outcome::skip("--no-config");
        }
        return match self.inspect() {
            Ok(config) if config.files().is_empty() => {
                Outcome::info("no config file; using defaults")
            }
            Ok(config) => {
                let names: Vec<String> = config
                    .files()
                    .iter()
                    .map(|file| return file.path.display().to_string())
                    .collect();
                Outcome::ok(format!("loaded {}", names.join(", ")))
            }
            Err(error) => {
                let outcome = Outcome::fail("the configuration cannot be loaded")
                    .fix(Fix::manual("Correct the problems listed"));
                error.problems().iter().fold(outcome, |outcome, problem| {
                    return outcome.detail(problem.to_string());
                })
            }
        };
    }

    /// Returns the state of each file, for [`Paths::config`](crate::doctor::Paths).
    ///
    /// Each file is judged alone, over the defaults. With `--no-config`, the user
    /// file is listed as skipped.
    #[must_use]
    pub fn config_paths(&self) -> Vec<ConfigPath> {
        if self.skips_files() {
            return self
                .user_file()
                .ok()
                .flatten()
                .map(|path| {
                    return ConfigPath {
                        path: path.display().to_string(),
                        status: ConfigStatus::Skipped,
                        source: Some("--no-config".to_owned()),
                    };
                })
                .into_iter()
                .collect();
        }
        return self
            .files()
            .unwrap_or_default()
            .iter()
            .map(|file| {
                return ConfigPath {
                    path: file.path.display().to_string(),
                    status: self.status(file),
                    source: file.selected_by.clone(),
                };
            })
            .collect();
    }

    fn status(&self, file: &ConfigFile) -> ConfigStatus {
        return match sources::read_text(&self.resolve_path(&file.path)) {
            Err(ReadError::Missing) => ConfigStatus::NotFound,
            Err(ReadError::Unreadable(_)) => ConfigStatus::Unreadable,
            Ok(text) => match self.validate(&file.path, &text) {
                Ok(_) => ConfigStatus::Loaded,
                Err(_) => ConfigStatus::Invalid,
            },
        };
    }
}
