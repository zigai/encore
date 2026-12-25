use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use clap::{ArgMatches, Args, Command};
use figment::value::{Dict, Tag, Value};
use figment::{Figment, Provider};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use super::de::{self, DeError, Failure};
use super::error::{ConfigError, Problem};
use super::flags::{self, ConfigArgs, Flag};
use super::origin::{Layer, Origin};
use super::path::{self, KeyPath, Segment};
use super::render;
use super::schema::{self, Kind, Node};
use super::sources::{self, Provided, ReadError, Source};
use crate::term;
use crate::xdg::{Dirs, Platform};

const FILE_NAME: &str = "config.toml";
const REDACTED: &str = "[redacted]";

/// One configuration file that applies to a run, whether or not it exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigFile {
    /// The layer the file supplies.
    pub layer: Layer,
    /// Where it is.
    pub path: PathBuf,
    /// The flag or variable that named it, for [`Layer::Explicit`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_by: Option<String>,
}

/// A key of the configuration type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Key {
    /// The dotted key, with `*` for the entries of a map or list of tables.
    pub name: String,
    /// Whether the key is secret or holds a secret key.
    pub secret: bool,
    /// The environment variable that sets it, unless it has a `*`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variable: Option<String>,
}

/// One effective value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Setting {
    /// The dotted key, with parts quoted as TOML quotes them where needed.
    pub key: String,
    /// The value, with every secret in it replaced by `[redacted]`. An unset secret
    /// stays `null` or empty.
    pub value: Json,
    /// Where the value came from.
    pub origin: Origin,
    /// Whether the key is secret or holds a secret key.
    pub secret: bool,
}

/// A key in a file that the type does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnknownKey {
    /// The dotted key.
    pub key: String,
    /// The file and line.
    pub origin: Origin,
    /// The known key it most resembles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

impl fmt::Display for UnknownKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = term::escape_controls(&self.key);
        write!(f, "{}: unknown key `{key}`", self.origin)?;
        if let Some(suggestion) = &self.suggestion {
            write!(f, " (did you mean `{suggestion}`?)")?;
        }
        return Ok(());
    }
}

/// A loaded configuration: the value, and where each part of it came from.
///
/// `Debug` shows the settings with secrets redacted, never the value.
pub struct Config<T> {
    value: T,
    settings: Vec<Setting>,
    unknown: Vec<UnknownKey>,
    files: Vec<ConfigFile>,
    // The value with its secrets redacted.
    redacted: Json,
}

impl<T> Config<T> {
    pub(super) const fn redacted(&self) -> &Json {
        return &self.redacted;
    }

    /// Returns the configuration.
    #[must_use]
    pub const fn value(&self) -> &T {
        return &self.value;
    }

    /// Returns the configuration, dropping the origins.
    #[must_use]
    pub fn into_value(self) -> T {
        return self.value;
    }

    /// Returns every effective value, the defaults included.
    #[must_use]
    pub fn settings(&self) -> &[Setting] {
        return &self.settings;
    }

    /// Returns the keys in files that the type does not have.
    #[must_use]
    pub fn unknown_keys(&self) -> &[UnknownKey] {
        return &self.unknown;
    }

    /// Returns the files that were read.
    #[must_use]
    pub fn files(&self) -> &[ConfigFile] {
        return &self.files;
    }
}

impl<T> fmt::Debug for Config<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Config")
            .field("settings", &self.settings)
            .field("unknown", &self.unknown)
            .field("files", &self.files)
            .finish_non_exhaustive();
    }
}

/// How one application's configuration is found and read into `T`.
///
/// Keys are dotted, such as `server.port`. A file that does not exist is skipped,
/// except one named by `--config` or `APP_CONFIG`. `Debug` shows no values.
pub struct Loader<T> {
    app: String,
    prefix: String,
    own_names: BTreeMap<String, String>,
    secrets: Vec<Vec<String>>,
    system_file: Option<PathBuf>,
    project_file: Option<PathBuf>,
    current_dir: Option<PathBuf>,
    env: Option<BTreeMap<OsString, OsString>>,
    args: ConfigArgs,
    flags: Vec<Flag>,
    mistake: Option<String>,
    quiet: bool,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Loader<T> {
    fn clone(&self) -> Self {
        return Self {
            app: self.app.clone(),
            prefix: self.prefix.clone(),
            own_names: self.own_names.clone(),
            secrets: self.secrets.clone(),
            system_file: self.system_file.clone(),
            project_file: self.project_file.clone(),
            current_dir: self.current_dir.clone(),
            env: self.env.clone(),
            args: self.args.clone(),
            flags: self.flags.clone(),
            mistake: self.mistake.clone(),
            quiet: self.quiet,
            marker: PhantomData,
        };
    }
}

impl<T> fmt::Debug for Loader<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Loader")
            .field("app", &self.app)
            .field("prefix", &self.prefix)
            .field("args", &self.args)
            .finish_non_exhaustive();
    }
}

// A trial result: the value and the paths `serde` ignored.
type Parsed<T> = (T, BTreeSet<KeyPath>);

struct Merged {
    sources: Vec<Source>,
    figment: Figment,
    root: Value,
    defaults: Value,
    schema: Node,
}

impl Merged {
    // The position of the layer that supplied a value.
    fn index(&self, tag: Tag) -> Option<usize> {
        return self.figment.get_metadata(tag)?.name.parse().ok();
    }

    fn layer(&self, tag: Tag) -> Layer {
        return self
            .index(tag)
            .and_then(|index| return self.sources.get(index))
            .map_or(Layer::Default, |source| return source.layer);
    }

    fn origin(&self, at: &[Segment]) -> Origin {
        let mut current = at;
        loop {
            if let Some(value) = path::get(&self.root, current) {
                return self
                    .index(value.tag())
                    .and_then(|index| return self.sources.get(index))
                    .map_or_else(
                        || return Origin::new(Layer::Default),
                        |source| return source.origin(at),
                    );
            }
            let Some((_, parent)) = current.split_last() else {
                return Origin::new(Layer::Default);
            };
            current = parent;
        }
    }

    fn parse<T: DeserializeOwned>(&self, root: &Value) -> Result<Parsed<T>, DeError> {
        let textual = |tag: Tag| return matches!(self.layer(tag), Layer::Env | Layer::Flag);
        let settings = de::Settings {
            textual: &textual,
            infer: false,
        };

        let first = de::deserialize(root, &self.schema, &settings);
        if first.is_ok() {
            return first;
        }
        let inferred = de::Settings {
            textual: &textual,
            infer: true,
        };
        return de::deserialize(root, &self.schema, &inferred).or(first);
    }

    // The values under `at` that do not come from the defaults.
    fn overrides(&self, value: &Value, at: &[Segment], out: &mut Vec<KeyPath>) {
        match value {
            Value::Dict(_, dict) => {
                for (name, value) in dict {
                    self.overrides(value, &path::key(at, name), out);
                }
            }
            _ if self.layer(value.tag()) != Layer::Default => out.push(at.to_vec()),
            _ => {}
        }
    }

    // A flattened field is read from a buffer that forgets the key. Finds the value
    // whose replacement by its default changes the error.
    fn blame<T: DeserializeOwned>(&self, root: &Value, error: &DeError) -> Option<KeyPath> {
        if !matches!(error.failure, Failure::Type | Failure::Variant(_)) {
            return None;
        }
        let at = error.path.as_deref().unwrap_or_default();
        let table = path::get(root, at)?;
        if !matches!(table, Value::Dict(..)) || !matches!(self.schema.at(at), Some(Node::Table(_)))
        {
            return None;
        }
        let mut candidates = Vec::new();
        self.overrides(table, at, &mut candidates);

        return candidates.into_iter().find(|candidate| {
            let mut trial = root.clone();
            path::set(
                &mut trial,
                candidate,
                path::get(&self.defaults, candidate).cloned(),
            );
            return self
                .parse::<T>(&trial)
                .map_or_else(|after| return after != *error, |_| return true);
        });
    }
}

impl<T> Loader<T>
where
    T: DeserializeOwned + Serialize + Default,
{
    /// Describes the configuration of `app`.
    ///
    /// The user file is `config.toml` in the XDG config directory of `app`, the
    /// system file is `/etc/<app>/config.toml` on Unix, and variables start with the
    /// name in capitals, with `-` as `_`.
    #[must_use]
    pub fn new(app: impl Into<String>) -> Self {
        let app = app.into();
        let system_file = cfg!(unix).then(|| return Path::new("/etc").join(&app).join(FILE_NAME));
        return Self {
            prefix: app.replace(['-', '.'], "_").to_ascii_uppercase(),
            app,
            own_names: BTreeMap::new(),
            secrets: Vec::new(),
            system_file,
            project_file: None,
            current_dir: None,
            env: None,
            args: ConfigArgs::default(),
            flags: Vec::new(),
            mistake: None,
            quiet: false,
            marker: PhantomData,
        };
    }

    /// Sets what variables start with, without the `_` that follows it.
    #[must_use]
    pub fn env_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        return self;
    }

    /// Reads `key` from `variable` instead of the derived name.
    #[must_use]
    pub fn env_name(mut self, key: impl Into<String>, variable: impl Into<String>) -> Self {
        self.own_names.insert(key.into(), variable.into());
        return self;
    }

    /// Marks `key`, and everything below it, as secret. A `*` part matches any map
    /// entry or list element.
    #[must_use]
    pub fn secret(mut self, key: &str) -> Self {
        self.secrets
            .push(key.split('.').map(str::to_owned).collect());
        return self;
    }

    /// Sets where the system file is.
    #[must_use]
    pub fn system_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.system_file = Some(path.into());
        return self;
    }

    /// Also reads the nearest file called `name`, such as `.app.toml`, in the current
    /// directory or above it.
    #[must_use]
    pub fn project_file(mut self, name: impl Into<PathBuf>) -> Self {
        self.project_file = Some(name.into());
        return self;
    }

    /// Sets the directory that the project file search and relative `--config` paths
    /// start from, instead of the process's.
    #[must_use]
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        return self;
    }

    /// Reads `variables` instead of the process environment, for the config
    /// directory too.
    #[must_use]
    pub fn environment<I, K, V>(mut self, variables: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.env = Some(
            variables
                .into_iter()
                .map(|(name, value)| return (name.into(), value.into()))
                .collect(),
        );
        return self;
    }

    /// Applies `--config` and `--no-config`.
    #[must_use]
    pub fn args(mut self, args: &ConfigArgs) -> Self {
        self.args = args.clone();
        return self;
    }

    /// Adds the top layer from a derive CLI's flag struct.
    ///
    /// Each serialized field is the key of the same name, so use
    /// `#[serde(rename = "server.port")]` for a nested one. Fields must be `Option`s,
    /// `Vec`s or plain switches without a clap default: `None`, an empty list and an
    /// unpassed switch set nothing. A boolean that a file can set needs
    /// `Option<bool>`, so that `--name=false` can turn it off.
    #[must_use]
    pub fn flags<F: Args + Serialize>(mut self, flags: &F) -> Self {
        match flags::from_args(flags) {
            Ok(found) => self.flags.extend(found),
            Err(mistake) => self.mistake = Some(mistake),
        }
        return self;
    }

    /// Adds the top layer from the matches of a runtime-built command, binding each
    /// key to an argument id. `command` defines the arguments and `matches` are those
    /// of the command that has them. Only values typed on the command line count.
    #[must_use]
    pub fn matches(
        mut self,
        command: &Command,
        matches: &ArgMatches,
        bindings: &[(&str, &str)],
    ) -> Self {
        match flags::from_matches(command, matches, bindings) {
            Ok(found) => self.flags.extend(found),
            Err(mistake) => self.mistake = Some(mistake),
        }
        return self;
    }

    /// Adds `--config` and `--no-config` to a runtime-built command.
    #[must_use]
    pub fn augment(&self, command: Command) -> Command {
        let help = format!(
            "Read this config file instead of the default ones, also set by {}_CONFIG",
            self.prefix
        );
        return ConfigArgs::augment_args(command).mut_arg("config", |arg| return arg.help(help));
    }

    /// Stops [`Loader::load`] from warning about unknown keys on standard error.
    #[must_use]
    pub const fn quiet(mut self) -> Self {
        self.quiet = true;
        return self;
    }

    /// Reads every layer, and warns on standard error about each unknown key.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] with every problem found: a file that cannot be read
    /// or parsed, a missing `--config` file, or a value the type rejects.
    pub fn load(&self) -> Result<Config<T>, ConfigError> {
        let config = self.inspect()?;
        if !self.quiet {
            let mut stderr = io::stderr().lock();
            for unknown in &config.unknown {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a lost warning does not fail the load"
                )]
                let _ = writeln!(stderr, "warning: {unknown}");
            }
        }

        return Ok(config);
    }

    /// Returns the files that apply to this run, lowest layer first, without reading
    /// them. The system and user files are listed whether or not they exist, and the
    /// project file only when the search finds one. `--config` replaces all three,
    /// and `--no-config` leaves none.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the app name is invalid or the current directory
    /// is needed and cannot be read.
    pub fn files(&self) -> Result<Vec<ConfigFile>, ConfigError> {
        if self.args.no_config {
            return Ok(Vec::new());
        }
        let env = self.variables();
        let variable = format!("{}_CONFIG", self.prefix);
        let explicit = self.args.config.clone().map(|path| {
            return (path, "--config".to_owned());
        });
        let explicit = explicit.or_else(|| {
            let value = env.get(&OsString::from(&variable))?;
            return (!value.is_empty()).then(|| return (PathBuf::from(value), variable));
        });
        if let Some((path, selected_by)) = explicit {
            return Ok(vec![ConfigFile {
                layer: Layer::Explicit,
                path,
                selected_by: Some(selected_by),
            }]);
        }

        let file = |layer, path| {
            return ConfigFile {
                layer,
                path,
                selected_by: None,
            };
        };

        let mut files = Vec::new();

        if let Some(path) = &self.system_file {
            files.push(file(Layer::System, path.clone()));
        }
        if let Some(path) = self.user_file()? {
            files.push(file(Layer::User, path));
        }

        if let Some(name) = &self.project_file {
            let start = self.directory()?;
            let found = start
                .ancestors()
                .map(|dir| return dir.join(name))
                .find(|path| return path.exists());
            if let Some(path) = found {
                if files.iter().all(|other| return other.path != path) {
                    files.push(file(Layer::Project, path));
                }
            }
        }

        return Ok(files);
    }

    /// Returns where the user file is or would be, or `None` when neither a home nor
    /// a config directory is set.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the app name is not a single path component.
    pub fn user_file(&self) -> Result<Option<PathBuf>, ConfigError> {
        let env = self.variables();
        let dirs = Dirs::from_env(&self.app, Platform::current(), |name| {
            return env.get(&OsString::from(name)).cloned();
        })
        .map_err(|error| return ConfigError::message(error.to_string()))?;
        return Ok(dirs
            .config()
            .ok()
            .map(|dir| return dir.path.join(FILE_NAME)));
    }

    /// Returns every key of `T`.
    ///
    /// The keys come from the serialized default and from the fields `T` declares. A
    /// flattened struct or an enum may hide keys that its default leaves out.
    #[must_use]
    pub fn keys(&self) -> Vec<Key> {
        let schema = self.default_value().map_or_else(
            |_| return Node::Open,
            |defaults| return schema::build::<T>(&defaults),
        );
        return self.keys_of(&schema);
    }

    /// Returns whether `key` is secret or holds a secret key.
    #[must_use]
    pub fn is_secret(&self, key: &str) -> bool {
        return self.holds_secret(&path::parse(key));
    }

    /// Checks `text` as the content of the file at `path`, over the defaults alone,
    /// and returns its unknown keys. Nothing is read or written.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when `text` is not TOML or `T` rejects a value.
    pub fn validate(&self, path: &Path, text: &str) -> Result<Vec<UnknownKey>, ConfigError> {
        let source = sources::parse_toml(Layer::Explicit, path, text)
            .map_err(|problem| return ConfigError::new(vec![problem]))?;
        return Ok(self.resolve(vec![source])?.unknown);
    }

    // Loads without printing anything.
    pub(super) fn inspect(&self) -> Result<Config<T>, ConfigError> {
        if let Some(mistake) = &self.mistake {
            return Err(ConfigError::message(mistake.clone()));
        }

        let mut sources = Vec::new();
        let mut read = Vec::new();
        let mut problems = Vec::new();
        for file in self.files()? {
            match self.read(&file) {
                Ok(Some(source)) => {
                    sources.push(source);
                    read.push(file);
                }
                Ok(None) => {}
                Err(problem) => problems.push(problem),
            }
        }
        if !problems.is_empty() {
            return Err(ConfigError::new(problems));
        }

        let defaults = self.default_value()?;
        let schema = schema::build::<T>(&defaults);
        let env = sources::environment(&self.variables(), &self.prefix, &self.own_names, &schema)
            .map_err(ConfigError::new)?;
        sources.push(env);

        sources.push(self.flag_source());

        let mut config = self.resolve(sources)?;
        config.files = read;
        return Ok(config);
    }

    pub(super) fn read(&self, file: &ConfigFile) -> Result<Option<Source>, Problem> {
        let shown = self.resolve_path(&file.path);
        let mut origin = Origin::new(file.layer);
        origin.path = Some(file.path.clone());

        return match sources::read_text(&shown) {
            Ok(text) => sources::parse_toml(file.layer, &file.path, &text).map(Some),
            Err(ReadError::Missing) if file.layer != Layer::Explicit => Ok(None),
            Err(ReadError::Missing) => {
                let selected_by = file.selected_by.as_deref().unwrap_or("--config");
                let message = format!("the file named by {selected_by} does not exist");
                Err(Problem::new(message).at(origin))
            }
            Err(ReadError::Unreadable(reason)) => {
                Err(Problem::new(format!("cannot read the file: {reason}")).at(origin))
            }
        };
    }

    // `path` as this process opens it.
    pub(super) fn resolve_path(&self, path: &Path) -> PathBuf {
        return match &self.current_dir {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path.to_path_buf(),
        };
    }

    pub(super) fn variables(&self) -> BTreeMap<OsString, OsString> {
        return self
            .env
            .clone()
            .unwrap_or_else(|| return env::vars_os().collect());
    }

    pub(super) const fn skips_files(&self) -> bool {
        return self.args.no_config;
    }

    pub(super) fn config_variable(&self) -> String {
        return format!("{}_CONFIG", self.prefix);
    }

    fn directory(&self) -> Result<PathBuf, ConfigError> {
        if let Some(dir) = &self.current_dir {
            return Ok(dir.clone());
        }
        return env::current_dir().map_err(|error| {
            return ConfigError::message(format!("cannot read the current directory: {error}"));
        });
    }

    fn default_value(&self) -> Result<Value, ConfigError> {
        return match Value::serialize(T::default()) {
            Ok(value @ Value::Dict(..)) => Ok(value),
            _ => Err(ConfigError::message(
                "the default configuration does not serialize to a table",
            )),
        };
    }

    pub(super) fn holds_secret(&self, at: &[Segment]) -> bool {
        return self.secrets.iter().any(|pattern| {
            let shared = pattern.len().min(at.len());
            return pattern
                .get(..shared)
                .is_some_and(|start| return path::covers(start, at));
        });
    }

    pub(super) fn keys_of(&self, schema: &Node) -> Vec<Key> {
        let mut names = Vec::new();
        schema.keys("", &mut names);
        return names
            .into_iter()
            .map(|name| {
                let variable = (!name.contains('*')).then(|| {
                    return self.own_names.get(&name).cloned().unwrap_or_else(|| {
                        return sources::variable_name(&self.prefix, &name);
                    });
                });
                return Key {
                    secret: self.is_secret(&name),
                    name,
                    variable,
                };
            })
            .collect();
    }

    pub(super) fn app(&self) -> &str {
        return &self.app;
    }

    pub(super) fn prefix(&self) -> &str {
        return &self.prefix;
    }

    pub(super) const fn own_names(&self) -> &BTreeMap<String, String> {
        return &self.own_names;
    }

    pub(super) fn schema(&self) -> Result<Node, ConfigError> {
        return Ok(schema::build::<T>(&self.default_value()?));
    }

    pub(super) fn flag_source(&self) -> Source {
        let mut source = Source::new(Layer::Flag);
        for flag in &self.flags {
            sources::insert(&mut source.data, &flag.at, flag.value.clone());
            source.names.insert(flag.at.clone(), flag.name.clone());
        }
        return source;
    }

    // Whether `value`, found at `at`, sets any secret.
    pub(super) fn holds_secret_value(&self, value: &Value, at: &[Segment]) -> bool {
        let secret = self
            .secrets
            .iter()
            .any(|pattern| return path::covers(pattern, at));
        return match value {
            Value::Dict(_, dict) => dict.iter().any(|(name, value)| {
                return self.holds_secret_value(value, &path::key(at, name));
            }),
            Value::Array(_, list) if !secret => list.iter().enumerate().any(|(index, value)| {
                return self.holds_secret_value(value, &path::child(at, Segment::Index(index)));
            }),
            Value::String(_, text) => secret && !text.is_empty(),
            _ => secret,
        };
    }

    fn resolve(&self, sources: Vec<Source>) -> Result<Config<T>, ConfigError> {
        let defaults = self.default_value()?;
        let schema = schema::build::<T>(&defaults);

        let Value::Dict(_, base) = &defaults else {
            return Err(ConfigError::message(
                "the default configuration is not a table",
            ));
        };

        let mut figment = Figment::new().merge(Provided {
            index: sources.len(),
            data: base.clone(),
        });
        for (index, source) in sources.iter().enumerate() {
            figment = figment.merge(Provided {
                index,
                data: source.data.clone(),
            });
        }

        // Only encore's own providers are merged, and they cannot fail. The error is
        // dropped because figment's text quotes values.
        let data = figment
            .data()
            .ok()
            .and_then(|profiles| return profiles.into_values().next())
            .unwrap_or_default();

        let merged = Merged {
            sources,
            figment,
            root: Value::from(data),
            defaults,
            schema,
        };
        let (value, ignored) = match merged.parse::<T>(&merged.root) {
            Ok(parsed) => parsed,
            Err(error) => return Err(self.problems(&merged, error)),
        };

        let effective = serde_json::to_value(&value).map_err(|error| {
            // A custom message may quote a value, so only where it failed is kept.
            return ConfigError::message(format!(
                "the configuration cannot be serialized ({:?} error)",
                error.classify()
            ));
        })?;
        let mut settings = Vec::new();
        self.settings_of(&merged, &merged.schema, &effective, &[], &mut settings);
        let unknown = self.unknown_of(&merged, &effective, &ignored);
        let mut redacted = effective;
        self.redact(&mut redacted, &[]);

        return Ok(Config {
            redacted,
            value,
            settings,
            unknown,
            files: Vec::new(),
        });
    }

    // Every problem, found by putting the default in place of each rejected value and
    // trying again.
    fn problems(&self, merged: &Merged, first: DeError) -> ConfigError {
        let mut root = merged.root.clone();
        let mut problems = Vec::new();
        let mut seen = BTreeSet::new();
        let mut next = Some(first);

        while let Some(mut error) = next.take() {
            if let Some(blamed) = merged.blame::<T>(&root, &error) {
                error.expected = merged
                    .schema
                    .at(&blamed)
                    .and_then(Node::kind)
                    .map(|kind| return describe(kind).to_owned());
                error.path = Some(blamed);
            }
            let at = error.path.clone().unwrap_or_default();

            if !seen.insert(at.clone()) {
                break;
            }
            problems.push(self.problem(merged, &at, &error));

            if at.is_empty() {
                break;
            }

            // A list element cannot be dropped without moving the others.
            let end = at
                .iter()
                .position(|segment| return matches!(segment, Segment::Index(_)))
                .unwrap_or(at.len());
            let target = at.get(..end).unwrap_or_default();
            path::set(
                &mut root,
                target,
                path::get(&merged.defaults, target).cloned(),
            );
            next = merged.parse::<T>(&root).err().filter(|error| {
                // The removal itself must not count as a problem.
                return error.failure != Failure::Missing
                    || !error.path.as_deref().is_some_and(|path| {
                        return path.starts_with(target);
                    });
            });
        }

        problems.sort_by_key(|problem| {
            let origin = problem.origin.as_ref();
            return origin.map(|origin| return (origin.layer, origin.line));
        });
        return ConfigError::new(problems);
    }

    fn problem(&self, merged: &Merged, at: &[Segment], error: &DeError) -> Problem {
        // Below a secret key, even the key names may be secret.
        let secret = self
            .secrets
            .iter()
            .find(|pattern| return path::covers(pattern, at));
        let shown = secret
            .and_then(|pattern| return at.get(..pattern.len()))
            .unwrap_or(at);

        let mut problem = Problem::new(error.message());

        if !at.is_empty() {
            problem.key = Some(path::dotted(shown));
            problem.origin = Some(merged.origin(at));
        }

        if error.failure == Failure::UnknownField {
            if let Some(suggestion) = suggest(&self.keys_of(&merged.schema), at) {
                problem.message = format!("unknown key (did you mean `{suggestion}`?)");
            }
        }

        return problem;
    }

    fn redact(&self, value: &mut Json, at: &[Segment]) {
        if self
            .secrets
            .iter()
            .any(|pattern| return path::covers(pattern, at))
        {
            let unset = value.is_null() || value.as_str().is_some_and(str::is_empty);
            if !unset {
                *value = Json::from(REDACTED);
            }

            return;
        }
        match value {
            Json::Object(entries) => {
                for (name, value) in entries {
                    self.redact(value, &path::key(at, name));
                }
            }
            Json::Array(list) => {
                for (index, value) in list.iter_mut().enumerate() {
                    self.redact(value, &path::child(at, Segment::Index(index)));
                }
            }
            _ => {}
        }
    }

    fn settings_of(
        &self,
        merged: &Merged,
        node: &Node,
        value: &Json,
        at: &[Segment],
        out: &mut Vec<Setting>,
    ) {
        let secret = self
            .secrets
            .iter()
            .any(|pattern| return path::covers(pattern, at));
        if let (false, Node::Table(_) | Node::Map(_), Json::Object(entries)) = (secret, node, value)
        {
            if !entries.is_empty() || at.is_empty() {
                let declared: Vec<&String> = match node {
                    Node::Table(fields) => fields.iter().map(|(name, _)| return name).collect(),
                    _ => Vec::new(),
                };
                let others = entries
                    .keys()
                    .filter(|name| return !declared.contains(name));
                for name in declared.iter().copied().chain(others) {
                    let segment = Segment::Key(name.clone());
                    let node = node.child(&segment).unwrap_or(&Node::Open);
                    // A declared field that was not serialized is unset.
                    let value = entries.get(name).unwrap_or(&Json::Null);
                    self.settings_of(merged, node, value, &path::child(at, segment), out);
                }

                return;
            }
        }

        let mut value = value.clone();
        self.redact(&mut value, at);
        let key: Vec<String> = at
            .iter()
            .map(|segment| match segment {
                Segment::Key(name) => return render::quoted_key(name),
                Segment::Index(index) => return index.to_string(),
            })
            .collect();
        out.push(Setting {
            key: key.join("."),
            value,
            origin: merged.origin(at),
            secret: self.holds_secret(at),
        });
    }

    fn unknown_of(
        &self,
        merged: &Merged,
        effective: &Json,
        ignored: &BTreeSet<KeyPath>,
    ) -> Vec<UnknownKey> {
        let mut found = ignored.clone();
        unused::<T>(merged, &merged.root, Some(effective), &[], &mut found);

        let keys = self.keys_of(&merged.schema);

        let mut unknown = Vec::new();
        for at in found {
            for source in &merged.sources {
                let Some(file) = &source.file else {
                    continue;
                };
                let data = Value::from(source.data.clone());

                if path::get(&data, &at).is_none() {
                    continue;
                }
                let mut origin = source.origin(&at);
                origin.path = Some(file.clone());
                unknown.push(UnknownKey {
                    key: path::dotted(&at),
                    origin,
                    suggestion: suggest(&keys, &at),
                });
            }
        }

        unknown.sort_by_key(|unknown| return (unknown.origin.layer, unknown.origin.line));
        return unknown;
    }
}

// Finds the keys that a flattened field swallows without telling `serde`: absent from
// the serialized result, and accepting any value.
fn unused<T: DeserializeOwned>(
    merged: &Merged,
    value: &Value,
    effective: Option<&Json>,
    at: &[Segment],
    out: &mut BTreeSet<KeyPath>,
) {
    match (value, effective) {
        (Value::Dict(_, dict), Some(Json::Object(entries))) => {
            for (name, value) in dict {
                let at = path::key(at, name);
                if let Some(effective) = entries.get(name) {
                    unused::<T>(merged, value, Some(effective), &at, out);
                } else if merged.layer(value.tag()) != Layer::Default
                    || matches!(value, Value::Dict(..))
                {
                    let mut trial = merged.root.clone();
                    let junk = Value::from(vec![Value::from(Dict::new())]);
                    path::set(&mut trial, &at, Some(junk));

                    if merged.parse::<T>(&trial).is_ok() {
                        out.insert(at);
                    }
                }
            }
        }
        (Value::Array(_, list), Some(Json::Array(effective))) => {
            for (index, (value, effective)) in list.iter().zip(effective).enumerate() {
                let at = path::child(at, Segment::Index(index));
                unused::<T>(merged, value, Some(effective), &at, out);
            }
        }
        _ => {}
    }
}

const fn describe(kind: Kind) -> &'static str {
    return match kind {
        Kind::Bool => "a boolean",
        Kind::Integer => "an integer",
        Kind::Float => "a number",
        Kind::Text => "a string",
    };
}

// The known key closest to `at`, when it is close enough to be a typo.
pub(super) fn suggest(keys: &[Key], at: &[Segment]) -> Option<String> {
    let typed: Vec<&str> = at
        .iter()
        .map(|segment| {
            return match segment {
                Segment::Key(key) => key.as_str(),
                Segment::Index(_) => "*",
            };
        })
        .collect();
    let typed = typed.join(".");

    // A table is a known name too.
    let mut names = BTreeSet::new();

    for key in keys {
        let mut name = key.name.as_str();

        loop {
            names.insert(name);
            let Some((parent, _)) = name.rsplit_once('.') else {
                break;
            };
            name = parent;
        }
    }

    let limit = 1 + typed.len() / 5;
    let (distance, best) = names
        .into_iter()
        .map(|name| return (distance(&typed, name), name))
        .min()?;
    if distance == 0 || distance > limit {
        return None;
    }

    let mut indices = at.iter().filter_map(|segment| {
        return match segment {
            Segment::Index(index) => Some(index.to_string()),
            Segment::Key(_) => None,
        };
    });
    let parts: Vec<String> = best
        .split('.')
        .map(|part| {
            if part == "*" {
                return indices.next().unwrap_or_else(|| return part.to_owned());
            }
            return part.to_owned();
        })
        .collect();
    return Some(parts.join("."));
}

// Insertions, deletions, substitutions and swaps of neighbors that turn `a` into `b`.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut before: Vec<usize> = Vec::new();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut last = None;

    for (row, typed) in a.chars().enumerate() {
        let mut current = vec![row + 1];
        for (column, &wanted) in b.iter().enumerate() {
            let at = |row: &[usize], column: usize| return row.get(column).copied().unwrap_or(0);
            let mut cost = (at(&previous, column) + usize::from(typed != wanted))
                .min(at(&previous, column + 1) + 1)
                .min(at(&current, column) + 1);
            let swapped = column > 0
                && !before.is_empty()
                && last == Some(wanted)
                && b.get(column - 1) == Some(&typed);

            if swapped {
                cost = cost.min(at(&before, column - 1) + 1);
            }
            current.push(cost);
        }

        before = previous;
        previous = current;
        last = Some(typed);
    }

    return previous.last().copied().unwrap_or(0);
}
