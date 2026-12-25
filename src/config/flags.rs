use std::path::PathBuf;

use clap::parser::ValueSource;
use clap::{Arg, ArgAction, ArgMatches, Args, Command, FromArgMatches, value_parser};
use figment::error::Kind;
use figment::value::Value;
use serde::Serialize;

use super::path::{self, KeyPath, Segment};

/// The `--config` and `--no-config` flags, to flatten into a derive CLI.
///
/// A runtime-built CLI adds them with [`Loader::augment`](super::Loader::augment) and
/// reads them with `ConfigArgs::from_arg_matches`. The variable `APP_CONFIG`, named
/// after the loader's prefix, stands for `--config` and is read by the loader.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigArgs {
    /// The file that `--config` names.
    pub config: Option<PathBuf>,
    /// Whether `--no-config` was passed.
    pub no_config: bool,
}

// Written out because a derived `Args` also replaces the description of the command it
// is flattened into.
impl Args for ConfigArgs {
    fn augment_args(cmd: Command) -> Command {
        let config = Arg::new("config")
            .long("config")
            .global(true)
            .value_name("path")
            .value_parser(value_parser!(PathBuf))
            .conflicts_with("no_config")
            .help("Read this config file instead of the default ones");
        let no_config = Arg::new("no_config")
            .long("no-config")
            .global(true)
            .action(ArgAction::SetTrue)
            .help("Read no config file");
        return cmd.arg(config).arg(no_config);
    }

    fn augment_args_for_update(cmd: Command) -> Command {
        return Self::augment_args(cmd);
    }
}

impl FromArgMatches for ConfigArgs {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        // A command without the flags has no entry at all.
        return Ok(Self {
            config: matches
                .try_get_one::<PathBuf>("config")
                .ok()
                .flatten()
                .cloned(),
            no_config: matches
                .try_get_one::<bool>("no_config")
                .ok()
                .flatten()
                .is_some_and(|&set| return set),
        });
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        return Ok(());
    }
}

#[derive(Debug, Clone)]
pub(super) struct Flag {
    pub(super) at: KeyPath,
    pub(super) value: Value,
    pub(super) name: String,
}

fn flag_name(arg: &Arg) -> String {
    if let Some(long) = arg.get_long() {
        return format!("--{long}");
    }
    if let Some(short) = arg.get_short() {
        return format!("-{short}");
    }
    return format!("<{}>", arg.get_id());
}

// The argument behind a serialized field: named like its whole key or its last part.
fn argument<'command>(command: &'command Command, at: &[Segment]) -> Option<&'command Arg> {
    let fold = |name: &str| return name.replace(['-', '.'], "_");
    let whole = fold(&path::dotted(at));
    let last = fold(&path::dotted(at.get(at.len().saturating_sub(1)..)?));

    return [whole, last].iter().find_map(|wanted| {
        return command.get_arguments().find(|arg| {
            return fold(arg.get_id().as_str()) == *wanted
                || arg
                    .get_long()
                    .is_some_and(|long| return fold(long) == *wanted);
        });
    });
}

pub(super) fn from_args<F: Args + Serialize>(flags: &F) -> Result<Vec<Flag>, String> {
    let command = F::augment_args(Command::new("flags"));
    let value = Value::serialize(flags).map_err(|error| {
        // figment's text may quote the value, so only its kind is kept.
        return match error.kind {
            Kind::UnsupportedKey(..) => "a flag struct map key is not a string".to_owned(),
            _ => "the flag struct cannot be serialized".to_owned(),
        };
    })?;
    let mut found = Vec::new();
    collect(&command, &value, &[], &mut found)?;
    return Ok(found);
}

fn collect(
    command: &Command,
    value: &Value,
    at: &[Segment],
    found: &mut Vec<Flag>,
) -> Result<(), String> {
    if let Value::Dict(_, dict) = value {
        for (name, value) in dict {
            let mut at = at.to_vec();
            at.extend(path::parse(name));
            collect(command, value, &at, found)?;
        }
        return Ok(());
    }

    let arg = argument(command, at);
    let action = arg.map(Arg::get_action);
    // Such a value says the flag was not passed.
    let unset = match value {
        Value::Empty(..) => true,
        Value::Array(_, list) => list.is_empty(),
        Value::Bool(_, set) => {
            (!set && matches!(action, Some(ArgAction::SetTrue)))
                || (*set && matches!(action, Some(ArgAction::SetFalse)))
        }
        Value::Num(_, count) => {
            matches!(action, Some(ArgAction::Count)) && count.to_u128() == Some(0)
        }
        _ => false,
    };
    if unset {
        return Ok(());
    }

    let name = arg.map_or_else(
        || return format!("--{}", path::dotted(at).replace(['_', '.'], "-")),
        flag_name,
    );
    if arg.is_some_and(|arg| return !arg.get_default_values().is_empty()) {
        return Err(format!(
            "flag {name} has a clap default, which would override every layer; make its \
             field an Option without a default"
        ));
    }
    found.push(Flag {
        at: at.to_vec(),
        value: value.clone(),
        name,
    });
    return Ok(());
}

pub(super) fn from_matches(
    command: &Command,
    matches: &ArgMatches,
    bindings: &[(&str, &str)],
) -> Result<Vec<Flag>, String> {
    let mut found = Vec::new();
    for &(key, id) in bindings {
        let arg = find(command, id)
            .ok_or_else(|| return format!("the command has no argument `{id}`"))?;
        // Matches without the argument, such as those of another subcommand, set nothing.
        let Ok(Some(raw)) = matches.try_get_raw(id) else {
            continue;
        };

        if matches.value_source(id) != Some(ValueSource::CommandLine) {
            continue;
        }

        let name = flag_name(arg);
        let mut values = Vec::new();

        for value in raw {
            let Some(text) = value.to_str() else {
                return Err(format!("flag {name} is not valid UTF-8"));
            };
            values.push(Value::from(text));
        }

        let repeats = matches!(arg.get_action(), ArgAction::Append)
            || arg
                .get_num_args()
                .is_some_and(|range| return range.max_values() > 1);
        let value = match values.pop() {
            Some(last) if !repeats => last,
            Some(last) => {
                values.push(last);
                Value::from(values)
            }
            None => continue,
        };
        found.push(Flag {
            at: path::parse(key),
            value,
            name,
        });
    }

    return Ok(found);
}

fn find<'command>(command: &'command Command, id: &str) -> Option<&'command Arg> {
    return command
        .get_arguments()
        .find(|arg| return arg.get_id() == id)
        .or_else(|| {
            return command
                .get_subcommands()
                .find_map(|subcommand| return find(subcommand, id));
        });
}
