use std::fmt;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::slice;

use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ArgMatches, Args, Command, FromArgMatches};
use figment::value::{Dict, Value as Figment};
use serde::Serialize;
use serde::de::DeserializeOwned;
use toml_edit::{Key as TomlKey, Value};

use super::document::{self, EditError};
use super::error::{ConfigError, Problem};
use super::loader::{Loader, UnknownKey, suggest};
use super::origin::{Layer, Origin};
use super::path::{self, KeyPath, Segment};
use super::render;
use super::schema::{Kind, Node};
use super::sources::{self, ReadError};
use super::store;
use crate::cli::write_json;
use crate::editor::{self, EditOptions};
use crate::run::{Context, Failure};
use crate::table::{Column, Table};
use crate::term;

const ABOUT: &str = "Show and change the configuration";

/// The `config` subcommands for a derive CLI, to use as a subcommand variant's value
/// and pass to [`Loader::run`].
///
/// `--config` and `--no-config` are [`ConfigArgs`](super::ConfigArgs), which the
/// application adds where its other commands take them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandArgs {
    action: Action,
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    Show { origins: bool, json: bool },
    Set { key: String, values: Vec<String> },
    Unset { key: String },
    Edit,
    Init { force: bool },
    Path { json: bool },
}

// A value may be a secret typed by mistake.
impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(match self {
            Self::Show { .. } => "Show",
            Self::Set { .. } => "Set",
            Self::Unset { .. } => "Unset",
            Self::Edit => "Edit",
            Self::Init { .. } => "Init",
            Self::Path { .. } => "Path",
        });
    }
}

// The one definition of the command, for derive and runtime-built applications.
fn augment(command: Command) -> Command {
    let flag = |id: &'static str, help: &'static str| {
        return Arg::new(id).long(id).action(ArgAction::SetTrue).help(help);
    };
    let key = || {
        return Arg::new("key")
            .required(true)
            .help("Dotted key, such as server.port");
    };

    return command
        .about(ABOUT)
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("show")
                .about("Show every effective setting")
                .arg(flag("origins", "Show where each value comes from"))
                .arg(flag("json", "Print the settings as JSON")),
        )
        .subcommand(
            Command::new("set")
                .about("Set a key in the config file")
                .arg(key())
                .arg(
                    Arg::new("value")
                        // Extra words are refused here, where they are not echoed.
                        .num_args(0..)
                        .allow_hyphen_values(true)
                        .help("New value, or - to read it from standard input"),
                ),
        )
        .subcommand(
            Command::new("unset")
                .about("Remove a key from the config file")
                .arg(key()),
        )
        .subcommand(Command::new("edit").about("Open the config file in an editor"))
        .subcommand(
            Command::new("init")
                .about("Write a commented config file")
                .arg(flag("force", "Replace an existing file").short('f')),
        )
        .subcommand(
            Command::new("path")
                .about("Show which config files apply")
                .arg(flag("json", "Print the files as JSON")),
        );
}

fn read(matches: &ArgMatches) -> Option<Action> {
    let (name, matches) = matches.subcommand()?;
    let flag = |id: &str| {
        return matches
            .try_get_one::<bool>(id)
            .ok()
            .flatten()
            .is_some_and(|&set| return set);
    };
    let strings = |id: &str| -> Vec<String> {
        return matches
            .try_get_many::<String>(id)
            .ok()
            .flatten()
            .map(|values| return values.cloned().collect())
            .unwrap_or_default();
    };
    let key = || return strings("key").into_iter().next().unwrap_or_default();

    return match name {
        "show" => Some(Action::Show {
            origins: flag("origins"),
            json: flag("json"),
        }),
        "set" => Some(Action::Set {
            key: key(),
            values: strings("value"),
        }),
        "unset" => Some(Action::Unset { key: key() }),
        "edit" => Some(Action::Edit),
        "init" => Some(Action::Init {
            force: flag("force"),
        }),
        "path" => Some(Action::Path { json: flag("json") }),
        _ => None,
    };
}

impl FromArgMatches for CommandArgs {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let action =
            read(matches).ok_or_else(|| return clap::Error::new(ErrorKind::MissingSubcommand))?;
        return Ok(Self { action });
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        return Ok(());
    }
}

impl Args for CommandArgs {
    fn augment_args(cmd: Command) -> Command {
        return augment(cmd);
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        return augment(cmd);
    }
}

#[derive(Serialize)]
struct FileState<'file> {
    layer: Layer,
    path: &'file Path,
    exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_by: Option<&'file str>,
}

// The file that `set`, `unset`, `edit` and `init` write.
struct Target {
    layer: Layer,
    // As the user knows it.
    shown: PathBuf,
    // With its links followed.
    file: PathBuf,
}

impl Target {
    fn name(&self) -> String {
        let shown = self.shown.display().to_string();
        return term::escape_controls(&shown).into_owned();
    }

    fn read(&self) -> Result<Option<String>, Failure> {
        return match sources::read_text(&self.file) {
            Ok(text) => Ok(Some(text)),
            Err(ReadError::Missing) => Ok(None),
            Err(ReadError::Unreadable(reason)) => Err(Failure::new(format!(
                "cannot read {}: {reason}",
                self.name()
            ))),
        };
    }

    fn cannot_write(&self, error: &io::Error) -> Failure {
        return Failure::new(format!("cannot write {}: {error}", self.name()));
    }
}

fn note(message: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a lost note does not undo what was done"
    )]
    let _ = writeln!(io::stderr(), "{message}");
}

fn print(text: &str) -> Result<(), Failure> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()?;
    return Ok(());
}

fn print_json<V: Serialize>(value: &V) -> Result<(), Failure> {
    let mut stdout = io::stdout().lock();
    write_json(&mut stdout, value)?;
    stdout.flush()?;
    return Ok(());
}

fn overlaps(a: &str, b: &str) -> bool {
    let inside = |inner: &str, outer: &str| {
        return inner
            .strip_prefix(outer)
            .is_some_and(|rest| return rest.is_empty() || rest.starts_with('.'));
    };
    return inside(a, b) || inside(b, a);
}

// Readings of `text` as a value of a key, the likeliest first.
fn candidates(text: &str, node: Option<&Node>) -> Vec<Value> {
    let string = Value::from(text);
    let literal = text.parse::<Value>().ok();
    return match node {
        Some(Node::Leaf(Kind::Text)) => vec![string],
        Some(Node::Leaf(Kind::Float)) => {
            let number = literal.map(|value| {
                return value.as_integer().map_or_else(
                    || return value.clone(),
                    |whole| {
                        let float = format!("{whole}.0").parse::<Value>();
                        return float.unwrap_or_else(|_| return value.clone());
                    },
                );
            });
            number.into_iter().chain([string]).collect()
        }
        Some(Node::Leaf(_) | Node::Table(_) | Node::Map(_) | Node::List(_)) => {
            literal.into_iter().chain([string]).collect()
        }
        Some(Node::Open) | None => [string].into_iter().chain(literal).collect(),
    };
}

// What an edit of one key may not leave behind: a problem at that key, or one that the
// file did not have. Lines move, so they do not tell problems apart.
fn added(before: &[Problem], after: ConfigError, key: &str) -> Vec<Problem> {
    return after
        .problems()
        .iter()
        .filter(|problem| {
            let at_key = problem
                .key
                .as_deref()
                .is_some_and(|other| return overlaps(other, key));
            return at_key
                || !before.iter().any(|old| {
                    return old.key == problem.key && old.message == problem.message;
                });
        })
        .cloned()
        .collect();
}

impl<T> Loader<T>
where
    T: DeserializeOwned + Serialize + Default,
{
    /// Returns the `config` subcommand for a runtime-built CLI. Pass its matches to
    /// [`Loader::run_matches`].
    #[must_use]
    pub fn command(&self) -> Command {
        return augment(Command::new("config"));
    }

    /// Runs a `config` subcommand of a derive CLI, from a handler of
    /// [`App`](crate::run::App).
    ///
    /// `show --json` prints the effective configuration as one object nested like the
    /// file, `show --origins --json` a list of `{key, value, origin, secret}`, and
    /// `path --json` a list of `{layer, path, exists, selected_by?}`.
    ///
    /// # Errors
    ///
    /// Returns the [`Failure`] the runner reports: a usage failure for a secret given
    /// as an argument or a write with `--no-config`, and a failure with exit code `1`
    /// for a configuration or file that cannot be used.
    pub fn run(&self, args: &CommandArgs, context: &Context) -> Result<(), Failure> {
        return match &args.action {
            Action::Show { origins, json } => self.show(*origins, *json || context.json()),
            Action::Path { json } => self.path(*json || context.json()),
            Action::Set { key, values } => self.set(key, values),
            Action::Unset { key } => self.unset(key),
            Action::Edit => self.edit(context),
            Action::Init { force } => self.init(*force),
        };
    }

    /// Runs `config` with the matches of [`Loader::command`].
    ///
    /// # Errors
    ///
    /// As [`Loader::run`].
    pub fn run_matches(&self, matches: &ArgMatches, context: &Context) -> Result<(), Failure> {
        let args = CommandArgs::from_arg_matches(matches)
            .map_err(|_error| return Failure::usage("a config subcommand is required"))?;
        return self.run(&args, context);
    }

    fn show(&self, origins: bool, json: bool) -> Result<(), Failure> {
        let config = self.load()?;
        return match (origins, json) {
            (false, false) => print(&render::lines(config.settings())),
            (true, false) => print(&render::table(config.settings())),
            (false, true) => print_json(config.redacted()),
            (true, true) => print_json(&config.settings()),
        };
    }

    fn path(&self, json: bool) -> Result<(), Failure> {
        let files = self.files()?;
        let states: Vec<FileState<'_>> = files
            .iter()
            .map(|file| {
                return FileState {
                    layer: file.layer,
                    path: &file.path,
                    exists: self.resolve_path(&file.path).exists(),
                    selected_by: file.selected_by.as_deref(),
                };
            })
            .collect();
        if json {
            return print_json(&states);
        }

        let mut table = Table::new(vec![
            Column::left("LAYER"),
            Column::left("PATH").wrap(),
            Column::left("EXISTS"),
        ])
        .empty_message("No config files apply.");
        for state in &states {
            let layer = serde_json::to_value(state.layer).unwrap_or_default();
            table.add_row([
                layer.as_str().unwrap_or_default().to_owned(),
                state.path.display().to_string(),
                if state.exists { "yes" } else { "no" }.to_owned(),
            ]);
        }
        return print(&render::rendered(&table));
    }

    fn target(&self) -> Result<Target, Failure> {
        if self.skips_files() {
            return Err(Failure::usage("--no-config leaves no config file to write"));
        }
        let explicit = self
            .files()?
            .into_iter()
            .find(|file| return file.layer == Layer::Explicit);
        let (layer, shown) = match explicit {
            Some(file) => (Layer::Explicit, file.path),
            None => {
                let path = self.user_file()?.ok_or_else(|| {
                    return Failure::new("no config directory: HOME is not set");
                })?;
                (Layer::User, path)
            }
        };
        let file = store::follow_links(&self.resolve_path(&shown)).map_err(|error| {
            return Failure::new(format!("cannot resolve {}: {error}", shown.display()));
        })?;

        return Ok(Target { layer, shown, file });
    }

    // The segments of a key typed by the user.
    fn segments(&self, key: &str, schema: &Node) -> Result<KeyPath, Failure> {
        let parts = TomlKey::parse(key).map_err(|_error| {
            return Failure::usage("the key is not a dotted TOML key");
        })?;

        let mut at = KeyPath::new();
        for part in &parts {
            let list = matches!(schema.at(&at), Some(Node::List(_)));
            let index = part.get().parse().ok().filter(|_| return list);
            at.push(index.map_or_else(
                || return Segment::Key(part.get().to_owned()),
                Segment::Index,
            ));
        }

        return Ok(at);
    }

    fn unknown_key(&self, key: &str, at: &[Segment], schema: &Node) -> Failure {
        let key = term::escape_controls(key);
        let message = format!("unknown key `{key}`");
        return match suggest(&self.keys_of(schema), at) {
            Some(suggestion) => Failure::new(message).hint(format!("Did you mean `{suggestion}`?")),
            None => Failure::new(message),
        };
    }

    // The new text of the file with `key` set to the first reading of `value` that the
    // type accepts, and the unknown keys it then has.
    fn changed(
        &self,
        target: &Target,
        old: &str,
        key: &str,
        at: &[Segment],
        schema: &Node,
        value: &str,
    ) -> Result<String, Failure> {
        // A file that is not TOML cannot be edited, and says where.
        sources::parse_toml(target.layer, &target.shown, old)
            .map_err(|problem| return ConfigError::new(vec![problem]))?;
        let before = self
            .validate(&target.shown, old)
            .err()
            .map(|error| return error.problems().to_vec())
            .unwrap_or_default();
        let dotted = path::dotted(at);

        let mut rejected = None;

        for candidate in candidates(value, schema.at(at)) {
            let text = document::set(old, at, candidate).map_err(|error| {
                let name = term::escape_controls(key);
                return match error {
                    EditError::Blocked => Failure::new(format!(
                        "cannot set `{name}`: {} has no table or list element for part of it",
                        target.name()
                    )),
                    EditError::Syntax => Failure::new(format!("cannot edit {}", target.name())),
                };
            })?;
            match self.validate(&target.shown, &text) {
                Ok(unknown) => {
                    if unknown
                        .iter()
                        .any(|found| return overlaps(&found.key, &dotted))
                    {
                        return Err(self.unknown_key(key, at, schema));
                    }
                    return Ok(text);
                }
                Err(error) => {
                    // Without a value of the right type the keys cannot be checked.
                    if schema.at(at).is_none() {
                        return Err(self.unknown_key(key, at, schema));
                    }
                    let problems = added(&before, error, &dotted);
                    if problems.is_empty() {
                        return Ok(text);
                    }
                    rejected.get_or_insert(problems);
                }
            }
        }

        return Err(ConfigError::new(rejected.unwrap_or_default()).into());
    }

    fn set(&self, key: &str, values: &[String]) -> Result<(), Failure> {
        let target = self.target()?;
        let schema = self.schema()?;
        let at = self.segments(key, &schema)?;
        let secret = self.holds_secret(&at);
        let name = term::escape_controls(key);
        let app = self.app();

        if values.len() > 1 {
            return Err(Failure::usage(
                "set takes one value; quote it if it has spaces",
            ));
        }
        let argument = values.first().map(String::as_str);
        if secret && argument.is_some_and(|value| return value != "-") {
            return Err(Failure::usage(format!(
                "`{name}` is secret, so its value must not be an argument"
            ))
            .hint(format!(
                "Run '{app} config set {name}' and type it, or pipe it to \
                 '{app} config set {name} -'."
            )));
        }
        let from_input = argument.is_none() || argument == Some("-");
        if argument.is_none() && !secret {
            return Err(Failure::usage(format!("no value given for `{name}`")));
        }
        let value = if from_input {
            store::read_value(&format!("Value for {name}: "), secret)?
                .ok_or_else(|| return Failure::usage("no value on standard input"))?
        } else {
            argument.unwrap_or_default().to_owned()
        };

        let edit = |old: Option<String>| {
            let old = old.unwrap_or_default();
            return self.changed(&target, &old, key, &at, &schema, &value);
        };
        // A rejected value must not leave a new folder behind.
        if !store::directory(&target.file).exists() {
            edit(None)?;
            fs::create_dir_all(store::directory(&target.file))
                .map_err(|error| return target.cannot_write(&error))?;
        }
        let lock = store::lock(&target.file).map_err(|error| return target.cannot_write(&error))?;
        let text = edit(target.read()?)?;
        let private = self.has_secret_value(&target, &text);
        store::save(&target.file, &text, private)
            .map_err(|error| return target.cannot_write(&error))?;
        drop(lock);

        let written = if secret {
            name.to_string()
        } else {
            let value = self.written_value(&text, &at);
            format!("{name} = {value}")
        };
        note(&format!("Set {written} in {}", target.name()));
        if private && store::readable_by_others(&target.file) {
            note(&format!(
                "warning: {} holds a secret and others can read it",
                target.name()
            ));
        }

        if let Some(origin) = self.hidden_by(target.layer, &at, &schema) {
            note(&format!(
                "warning: {name} is still taken from {origin}, which wins"
            ));
        }
        return Ok(());
    }

    // The value at `at` as one line of TOML.
    fn written_value(&self, text: &str, at: &[Segment]) -> String {
        let value = sources::parse_toml(Layer::User, Path::new(""), text)
            .ok()
            .and_then(|source| {
                let data = Figment::from(source.data);
                let found = path::get(&data, at)?;
                return serde_json::to_value(found).ok();
            });
        return value
            .as_ref()
            .and_then(render::toml_value)
            .unwrap_or_default();
    }

    fn has_secret_value(&self, target: &Target, text: &str) -> bool {
        let Ok(source) = sources::parse_toml(target.layer, &target.shown, text) else {
            return true;
        };
        return self.holds_secret_value(&Figment::from(source.data), &[]);
    }

    // The highest layer above `layer` that also has a value for `at`.
    fn hidden_by(&self, layer: Layer, at: &[Segment], schema: &Node) -> Option<Origin> {
        let reaches = |data: &Dict| {
            let data = Figment::from(data.clone());
            let mut current = &data;

            for segment in at {
                // A list or plain value replaces everything below it.
                if !matches!(current, Figment::Dict(..) | Figment::Array(..)) {
                    return true;
                }
                match path::get(current, slice::from_ref(segment)) {
                    Some(next) => current = next,
                    None => return matches!(current, Figment::Array(..)),
                }
            }
            return true;
        };

        let flags = self.flag_source();

        if reaches(&flags.data) {
            return Some(flags.origin(at));
        }
        let env = sources::environment(&self.variables(), self.prefix(), self.own_names(), schema);
        if let Ok(env) = env {
            if reaches(&env.data) {
                return Some(env.origin(at));
            }
        }

        let project = self
            .files()
            .ok()?
            .into_iter()
            .find(|file| return file.layer == Layer::Project && layer < Layer::Project)?;
        let source = self.read(&project).ok()??;

        return reaches(&source.data).then(|| return source.origin(at));
    }

    fn unset(&self, key: &str) -> Result<(), Failure> {
        let target = self.target()?;
        let schema = self.schema()?;
        let at = self.segments(key, &schema)?;
        let name = term::escape_controls(key);
        let absent = || {
            note(&format!(
                "{name} is not set in {}; nothing changed",
                target.name()
            ));
        };
        if !store::directory(&target.file).exists() {
            absent();
            return Ok(());
        }

        let lock = store::lock(&target.file).map_err(|error| return target.cannot_write(&error))?;
        let Some(old) = target.read()? else {
            absent();
            return Ok(());
        };
        sources::parse_toml(target.layer, &target.shown, &old)
            .map_err(|problem| return ConfigError::new(vec![problem]))?;
        let changed = document::unset(&old, &at).map_err(|_error| {
            return Failure::new(format!(
                "cannot remove `{name}` from {}; set the whole list instead",
                target.name()
            ));
        })?;
        let Some(text) = changed else {
            absent();
            return Ok(());
        };
        if let Err(error) = self.validate(&target.shown, &text) {
            let before = self
                .validate(&target.shown, &old)
                .err()
                .map(|error| return error.problems().to_vec())
                .unwrap_or_default();

            // Removing a key cannot put a new problem at it.
            let problems = added(&before, error, "");
            if !problems.is_empty() {
                return Err(ConfigError::new(problems).into());
            }
        }

        store::save(&target.file, &text, false)
            .map_err(|error| return target.cannot_write(&error))?;
        drop(lock);
        note(&format!("Removed {name} from {}", target.name()));
        return Ok(());
    }

    fn template(&self) -> Result<String, Failure> {
        let schema = self.schema()?;
        let defaults = serde_json::to_value(T::default()).map_err(|_error| {
            return Failure::new("the default configuration cannot be serialized");
        })?;
        let secret = |at: &[String]| {
            let at: KeyPath = at
                .iter()
                .map(|part| return Segment::Key(part.clone()))
                .collect();
            return self.holds_secret(&at);
        };
        return Ok(render::template(self.app(), &schema, &defaults, &secret));
    }

    fn init(&self, force: bool) -> Result<(), Failure> {
        let target = self.target()?;
        let template = self.template()?;
        fs::create_dir_all(store::directory(&target.file))
            .map_err(|error| return target.cannot_write(&error))?;
        let lock = store::lock(&target.file).map_err(|error| return target.cannot_write(&error))?;
        if !force && target.file.exists() {
            return Err(Failure::new(format!("{} already exists", target.name()))
                .hint("Pass --force to replace it."));
        }
        store::save(&target.file, &template, false)
            .map_err(|error| return target.cannot_write(&error))?;
        drop(lock);
        note(&format!("Created {}", target.name()));
        return Ok(());
    }

    // Puts text that must not be lost in a new file that only the user can read.
    fn keep(text: &str) -> Result<PathBuf, Failure> {
        let kept = tempfile::Builder::new()
            .prefix("config-")
            .suffix(".toml")
            .tempfile()
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                return file.keep().map_err(|error| return error.error);
            });
        return match kept {
            Ok((_, path)) => Ok(path),
            Err(error) => Err(Failure::new(format!(
                "cannot keep the edited text: {error}"
            ))),
        };
    }

    fn edit(&self, context: &Context) -> Result<(), Failure> {
        let target = self.target()?;
        let original = target.read()?;
        let start = match &original {
            Some(text) => text.clone(),
            None => self.template()?,
        };
        let options = EditOptions::new().extension(".toml").allow_empty(true);
        let mut text = match editor::edit_with(&start, &options) {
            Ok(text) => text,
            Err(editor::EditError::Unchanged) => {
                note("No changes made.");
                return Ok(());
            }
            Err(error @ editor::EditError::NoTerminal) => {
                return Err(Failure::usage(error.to_string()).hint(format!(
                    "Run '{} config set <key> <value>' instead.",
                    self.app()
                )));
            }
            Err(error) => return Err(Failure::from_error(error)),
        };

        let unchanged = |kept: &Path| {
            return format!(
                "the configuration was not changed; your text is in {}",
                kept.display()
            );
        };
        let unknown: Vec<UnknownKey> = loop {
            let error = match self.validate(&target.shown, &text) {
                Ok(unknown) => break unknown,
                Err(error) => error,
            };
            // Kept before asking, so that Ctrl-C at the question loses nothing.
            let kept = Self::keep(&text)?;
            let asks = !context.json() && io::stdin().is_terminal() && io::stderr().is_terminal();
            if !asks {
                return Err(Failure::new(format!("{error}\n{}", unchanged(&kept))));
            }
            note(&error.to_string());

            if !term::confirm("Reopen the editor to fix this?", false)? {
                return Err(Failure::new(unchanged(&kept)));
            }
            text = match editor::edit_with(&text, &options) {
                Ok(text) => text,
                Err(_) => return Err(Failure::new(unchanged(&kept))),
            };
            drop(fs::remove_file(kept));
        };

        fs::create_dir_all(store::directory(&target.file))
            .map_err(|error| return target.cannot_write(&error))?;
        let saved = store::lock(&target.file).and_then(|lock| {
            // A change made while the editor was open must not be undone.
            let current = match fs::read_to_string(&target.file) {
                Ok(current) => Some(current),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            if current != original {
                return Err(io::Error::other("it changed while the editor was open"));
            }
            let private = self.has_secret_value(&target, &text);
            store::save(&target.file, &text, private)?;

            drop(lock);
            return Ok(());
        });
        if let Err(error) = saved {
            let kept = Self::keep(&text)?;
            return Err(Failure::new(format!(
                "cannot write {}: {error}; your text is in {}",
                target.name(),
                kept.display()
            )));
        }
        for key in unknown {
            note(&format!("warning: {key}"));
        }

        note(&format!("Saved {}", target.name()));
        return Ok(());
    }
}
