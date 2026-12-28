//! The help and usage renderer, which reads a built [`Command`] tree.
//!
//! A `chain` is the commands from the root down to the one being described.

use std::any::TypeId;
use std::env;
use std::io::{self, IsTerminal};
use std::iter;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::{NonZeroU16, NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::{MAIN_SEPARATOR, is_separator};
use std::time::Duration;

use clap::builder::{PossibleValue, StyledStr};
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ColorChoice, Command, ValueHint};

use crate::table::{stdout_width, wrap};
use crate::term::{color_enabled, escape_controls};
use crate::width::visible_width;

const PIPED_WIDTH: usize = 100;
const MIN_TEXT_WIDTH: usize = 20;
const MAX_LABEL_WIDTH: usize = 32;
const MIN_LABEL_WIDTH: usize = 12;
const INDENT: usize = 2;
const GAP: usize = 2;
const NEXT_LINE_COLUMN: usize = 10;
const INLINE_CHOICES: usize = 4;
const INLINE_CHOICES_WIDTH: usize = 32;
const GENERATED_HELP_ABOUT: &str = "Show help for a command";
const USAGE_PREFIX: &str = "Usage: ";

/// The help of the last command in `chain`, the same for every way of asking for it.
///
/// A command with its own help text or template keeps Clap's rendering.
pub(crate) fn render(chain: &[&Command], headings: &[(String, Vec<String>)]) -> String {
    let Some((&command, ancestors)) = chain.split_last() else {
        return String::new();
    };
    if is_custom_help(command) {
        return clap_help(chain, command);
    }

    let terminal = io::stdout().is_terminal();
    let page = Page {
        width: stdout_width().map_or(PIPED_WIDTH, |width| return width.saturating_sub(1)),
        color: color_enabled(terminal)
            && command.get_color() != ColorChoice::Never
            && !command.is_disable_colored_help_set(),
        headings,
    };

    return page.render(chain, ancestors, command);
}

/// What [`render`] prints on a terminal `width` columns wide, without color.
pub(crate) fn render_plain(
    chain: &[&Command],
    headings: &[(String, Vec<String>)],
    width: usize,
) -> String {
    let Some((&command, ancestors)) = chain.split_last() else {
        return String::new();
    };
    if is_custom_help(command) {
        let mut sized = chain.to_vec();
        let root = sized
            .first()
            .map(|&root| return root.clone().term_width(width));
        if let Some((root, first)) = root.as_ref().zip(sized.first_mut()) {
            *first = root;
        }
        return clap_help(&sized, &command.clone().term_width(width));
    }

    let page = Page {
        width: width.saturating_sub(1),
        color: false,
        headings,
    };
    return page.render(chain, ancestors, command);
}

/// One line that starts with `Usage:`, or the app's own usage text.
pub(crate) fn usage(chain: &[&Command]) -> String {
    let Some((&command, _)) = chain.split_last() else {
        return String::new();
    };
    if let Some(custom) = custom_usage(command) {
        return custom;
    }
    return usage_text(chain);
}

// Every form of the command, one a line, aligned under the first.
fn usage_text(chain: &[&Command]) -> String {
    let indent = " ".repeat(USAGE_PREFIX.len());
    return format!(
        "{USAGE_PREFIX}{}",
        usage_forms(chain).join(&format!("\n{indent}"))
    );
}

// Clap has no getter for these settings, so each one is cleared on a copy to see
// whether that changes what Clap renders.
fn is_custom_help(command: &Command) -> bool {
    if command.is_flatten_help_set() {
        return true;
    }
    let mut plain = command
        .clone()
        .override_help(None::<&str>)
        .help_template(None::<&str>);
    return plain.render_help().to_string() != command.clone().render_help().to_string();
}

fn custom_usage(command: &Command) -> Option<String> {
    let mut plain = command.clone().override_usage(None::<&str>);
    let usage = command.clone().render_usage().to_string();

    if plain.render_usage().to_string() == usage {
        return None;
    }
    return Some(usage.trim().to_owned());
}

fn clap_help(chain: &[&Command], command: &Command) -> String {
    let Some((&root, path)) = chain.split_first() else {
        return String::new();
    };

    let mut args = Vec::new();

    if !root.is_no_binary_name_set() {
        args.push(binary_name(root));
    }

    args.extend(path.iter().map(|sub| return sub.get_name()));
    args.push("--help");

    let mut text = match root.clone().try_get_matches_from(args) {
        Err(error) if error.kind() == ErrorKind::DisplayHelp => error.to_string(),
        _ => command.clone().render_long_help().to_string(),
    };
    if !text.ends_with('\n') {
        text.push('\n');
    }
    return text;
}

fn binary_name(root: &Command) -> &str {
    return root
        .get_bin_name()
        .unwrap_or_else(|| return root.get_name());
}

fn is_generated_help(parent: Option<&&Command>, command: &Command) -> bool {
    return command.get_name() == "help"
        && parent.is_some_and(|parent| return !parent.is_disable_help_subcommand_set());
}

fn is_hidden(arg: &Arg) -> bool {
    return arg.is_hide_set() || arg.is_hide_long_help_set();
}

fn is_inherited(arg: &Arg, ancestors: &[&Command]) -> bool {
    return arg.is_global_set()
        && ancestors.iter().any(|ancestor| {
            return ancestor
                .get_arguments()
                .any(|own| return own.is_global_set() && own.get_id() == arg.get_id());
        });
}

fn takes_value(arg: &Arg) -> bool {
    return arg.get_action().takes_values();
}

fn value_range(arg: &Arg) -> (usize, usize) {
    return arg.get_num_args().map_or((1, 1), |range| {
        return (range.min_values(), range.max_values());
    });
}

fn is_repeatable(arg: &Arg) -> bool {
    let (min, max) = value_range(arg);
    return matches!(arg.get_action(), ArgAction::Append | ArgAction::Count)
        || (takes_value(arg) && max > 1 && min != max);
}

fn choices(arg: &Arg) -> Vec<PossibleValue> {
    if !takes_value(arg) || arg.is_hide_possible_values_set() {
        return Vec::new();
    }
    return arg
        .get_possible_values()
        .into_iter()
        .filter(|value| return !value.is_hide_set())
        .collect();
}

fn is_boolean(choices: &[PossibleValue]) -> bool {
    return choices
        .iter()
        .map(PossibleValue::get_name)
        .eq(["true", "false"]);
}

fn quoted(value: &str) -> String {
    let value = escape_controls(value);
    if value.contains(char::is_whitespace) {
        return format!("\"{value}\"");
    }
    return value.into_owned();
}

// The placeholder that lists the choices themselves, when that says everything.
fn inline_choices(arg: &Arg) -> Option<String> {
    let choices = choices(arg);
    if arg.is_positional()
        || written_value_names(arg).is_some()
        || choices.is_empty()
        || choices.len() > INLINE_CHOICES
        || is_boolean(&choices)
        || choices
            .iter()
            .any(|value| return value.get_help().is_some())
    {
        return None;
    }
    let joined = choices
        .iter()
        .map(|value| return quoted(value.get_name()))
        .collect::<Vec<_>>()
        .join("|");
    return (visible_width(&joined) <= INLINE_CHOICES_WIDTH).then_some(joined);
}

// The value names the app set, as opposed to the ones Clap derives from the id.
fn written_value_names(arg: &Arg) -> Option<Vec<&str>> {
    let names = arg.get_value_names()?;
    let id = arg.get_id().as_str();

    if let [name] = names {
        let derived = id.replace('-', "_").to_uppercase();

        if name.as_str() == id || name.replace('-', "_") == derived {
            return None;
        }
    }

    return Some(names.iter().map(|name| return name.as_str()).collect());
}

fn type_name(arg: &Arg) -> &'static str {
    match arg.get_value_hint() {
        ValueHint::AnyPath | ValueHint::FilePath | ValueHint::ExecutablePath => return "path",
        ValueHint::DirPath => return "dir",
        ValueHint::Url => return "url",
        ValueHint::Hostname => return "host",
        ValueHint::EmailAddress => return "email",
        ValueHint::Username => return "user",
        ValueHint::CommandName | ValueHint::CommandString => return "command",
        _ => {}
    }

    let parsed = arg.get_value_parser().type_id();
    let is_one_of = |types: &[TypeId]| return types.iter().any(|&id| return parsed == id);
    if is_one_of(&[
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
        TypeId::of::<i8>(),
        TypeId::of::<i16>(),
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
        TypeId::of::<isize>(),
        TypeId::of::<NonZeroU16>(),
        TypeId::of::<NonZeroU32>(),
        TypeId::of::<NonZeroU64>(),
        TypeId::of::<NonZeroUsize>(),
    ]) {
        return "int";
    }
    if is_one_of(&[TypeId::of::<f32>(), TypeId::of::<f64>()]) {
        return "float";
    }
    if is_one_of(&[TypeId::of::<Duration>()]) {
        return "duration";
    }
    if is_one_of(&[
        TypeId::of::<IpAddr>(),
        TypeId::of::<Ipv4Addr>(),
        TypeId::of::<Ipv6Addr>(),
    ]) {
        return "ip";
    }
    if is_one_of(&[TypeId::of::<SocketAddr>()]) {
        return "address";
    }
    if is_one_of(&[TypeId::of::<bool>()]) {
        return "bool";
    }
    return "value";
}

// The text after a flag's names that stands for its value.
fn placeholder(arg: &Arg) -> String {
    let (min, max) = value_range(arg);
    let repeated = is_repeatable(arg);

    if let Some(names) = written_value_names(arg) {
        let mut text = names
            .iter()
            .map(|name| {
                if name.starts_with(['<', '[']) {
                    return (*name).to_owned();
                }
                return format!("<{name}>");
            })
            .collect::<Vec<_>>();
        if let [only] = text.as_slice()
            && min == max
            && max > 1
        {
            text = vec![only.clone(); max];
        }
        let mut text = text.join(" ");

        if repeated && !text.contains("...") {
            text.push_str("...");
        }
        return text;
    }

    let name = inline_choices(arg).unwrap_or_else(|| {
        if is_boolean(&choices(arg)) {
            return "bool".to_owned();
        }
        return type_name(arg).to_owned();
    });
    if min == max && max > 1 {
        return vec![format!("<{name}>"); max].join(" ");
    }
    let dots = if repeated { "..." } else { "" };

    return format!("<{name}{dots}>");
}

// `long_indent` goes before a flag without a short letter.
fn flag_label(arg: &Arg, long_indent: &str) -> String {
    let mut label = match (arg.get_short(), arg.get_long()) {
        (Some(short), Some(long)) => format!("-{short}, --{long}"),
        (Some(short), None) => format!("-{short}"),
        (None, long) => format!("{long_indent}--{}", long.unwrap_or_default()),
    };

    if !takes_value(arg) {
        if is_repeatable(arg) {
            label.push_str("...");
        }
        return label;
    }

    let value = placeholder(arg);
    let (min, max) = value_range(arg);

    if min == 0 && max > 0 {
        label.push_str("[=");
        label.push_str(&value);
        label.push(']');
    } else {
        label.push(if arg.is_require_equals_set() {
            '='
        } else {
            ' '
        });
        label.push_str(&value);
    }
    return label;
}

fn positional_label(arg: &Arg) -> String {
    let names = written_value_names(arg).map_or_else(
        || return vec![arg.get_id().as_str().to_lowercase().replace('_', "-")],
        |names| {
            return names.iter().map(|name| return (*name).to_owned()).collect();
        },
    );
    let required = arg.is_required_set();
    let mut label = names
        .iter()
        .map(|name| {
            if name.starts_with(['<', '[']) {
                return name.clone();
            }
            if required || arg.is_last_set() {
                return format!("<{name}>");
            }
            return format!("[{name}]");
        })
        .collect::<Vec<_>>()
        .join(" ");
    let (_, max) = value_range(arg);
    if (max > 1 || matches!(arg.get_action(), ArgAction::Append)) && !label.contains("...") {
        label.push_str("...");
    }

    if !arg.is_last_set() {
        return label;
    }
    if required {
        return format!("-- {label}");
    }
    return format!("[-- {label}]");
}

// Everything after such an argument belongs to it, flags included.
fn ends_flags(arg: &Arg) -> bool {
    return arg.is_last_set() || arg.is_trailing_var_arg_set();
}

// A command whose arguments exclude its subcommands has a form for each.
fn usage_forms(chain: &[&Command]) -> Vec<String> {
    let Some((&command, ancestors)) = chain.split_last() else {
        return Vec::new();
    };
    let mut parts = Vec::new();

    for (depth, step) in chain.iter().enumerate() {
        parts.push(if depth == 0 {
            binary_name(step).to_owned()
        } else {
            step.get_name().to_owned()
        });
        let is_ancestor = depth < ancestors.len();
        if is_ancestor
            && !step.is_subcommand_negates_reqs_set()
            && !step.is_args_conflicts_with_subcommands_set()
        {
            parts.extend(required_parts(step, chain.get(..depth).unwrap_or_default()));
        }
    }

    if is_generated_help(ancestors.last(), command) {
        parts.push("[command]...".to_owned());
        return vec![parts.join(" ")];
    }

    let split = command.is_args_conflicts_with_subcommands_set() && has_listed_subcommands(command);
    let name = command.get_subcommand_value_name().unwrap_or("command");
    let subcommand_form = split.then(|| return format!("{} <{name}>", parts.join(" ")));

    parts.extend(required_parts(command, ancestors));

    let grouped = required_group_members(command);
    let mut positionals: Vec<&Arg> = command
        .get_positionals()
        .filter(|arg| {
            return !is_hidden(arg)
                && !grouped.contains(&arg.get_id())
                && (!arg.is_required_set() || ends_flags(arg));
        })
        .collect();
    positionals.sort_by_key(|arg| return arg.get_index());
    let (trailing, positionals): (Vec<&Arg>, Vec<&Arg>) = positionals
        .into_iter()
        .partition(|arg| return ends_flags(arg));
    parts.extend(positionals.into_iter().map(positional_label));

    if !split && has_listed_subcommands(command) {
        parts.push(if command.is_subcommand_required_set() {
            format!("<{name}>")
        } else {
            format!("[{name}]")
        });
    }

    let has_optional_flag = command.get_arguments().any(|arg| {
        return !arg.is_positional()
            && !is_hidden(arg)
            && !arg.is_required_set()
            && !grouped.contains(&arg.get_id());
    });
    if has_optional_flag {
        parts.push("[flags]".to_owned());
    }
    parts.extend(trailing.into_iter().map(positional_label));

    return iter::once(parts.join(" ")).chain(subcommand_form).collect();
}

// How an argument is named where only its long flag is wanted, as in a usage line.
pub(crate) fn argument_label(arg: &Arg) -> String {
    if arg.is_positional() {
        return positional_label(arg);
    }
    let label = flag_label(arg, "");
    if arg.get_long().is_some() && arg.get_short().is_some() {
        return label
            .split_once(", ")
            .map_or_else(|| return label.clone(), |(_, long)| return long.to_owned());
    }
    return label;
}

// A required group of which one member has to be given.
pub(crate) fn group_label(members: &[&Arg]) -> String {
    let labels: Vec<String> = members
        .iter()
        .map(|arg| return argument_label(arg))
        .collect();
    return match labels.as_slice() {
        [only] => only.clone(),
        _ => format!("<{}>", labels.join("|")),
    };
}

fn required_group_members(command: &Command) -> Vec<&clap::Id> {
    return command
        .get_groups()
        .filter(|group| return group.is_required_set())
        .flat_map(|group| return group.get_args())
        .collect();
}

// Required flags, then required groups, then required positionals.
fn required_parts(command: &Command, ancestors: &[&Command]) -> Vec<String> {
    let grouped = required_group_members(command);
    let required = |arg: &&Arg| {
        return arg.is_required_set()
            && !is_hidden(arg)
            && !grouped.contains(&arg.get_id())
            && !is_inherited(arg, ancestors);
    };

    let mut parts: Vec<String> = command
        .get_arguments()
        .filter(required)
        .filter(|arg| return !arg.is_positional())
        .map(argument_label)
        .collect();

    for group in command.get_groups().filter(|group| {
        return group.is_required_set();
    }) {
        let members: Vec<&Arg> = group
            .get_args()
            .filter_map(|id| {
                return command
                    .get_arguments()
                    .find(|arg| return arg.get_id() == id && !is_hidden(arg));
            })
            .collect();
        if !members.is_empty() {
            parts.push(group_label(&members));
        }
    }

    let mut positionals: Vec<&Arg> = command
        .get_positionals()
        .filter(|arg| return required(arg) && !ends_flags(arg))
        .collect();
    positionals.sort_by_key(|arg| return arg.get_index());
    parts.extend(positionals.into_iter().map(argument_label));
    return parts;
}

fn has_listed_subcommands(command: &Command) -> bool {
    let generated = !command.is_disable_help_subcommand_set();
    return command.get_subcommands().any(|sub| {
        return !sub.is_hide_set() && !(generated && sub.get_name() == "help");
    });
}

fn command_label(command: &Command) -> String {
    let mut names = vec![command.get_name().to_owned()];
    names.extend(command.get_visible_aliases().map(str::to_owned));
    let shorts = command
        .get_short_flag()
        .into_iter()
        .chain(command.get_visible_short_flag_aliases());
    names.extend(shorts.map(|short| return format!("-{short}")));
    let longs = command
        .get_long_flag()
        .into_iter()
        .chain(command.get_visible_long_flag_aliases());
    names.extend(longs.map(|long| return format!("--{long}")));
    return names.join(", ");
}

#[derive(Default)]
struct Row {
    label: String,
    text: String,
    // Choices that have descriptions of their own, listed under the text.
    choices: Vec<(String, String)>,
    // The bracketed endings.
    notes: Vec<String>,
    next_line: bool,
}

struct Section {
    title: String,
    rows: Vec<Row>,
}

impl Section {
    fn new(title: &str) -> Self {
        let mut title = title.to_owned();
        if !title.ends_with(':') {
            title.push(':');
        }
        return Self {
            title,
            rows: Vec::new(),
        };
    }
}

fn arg_row(arg: &Arg, label: String, command: &Command) -> Row {
    let text = arg
        .get_long_help()
        .or_else(|| return arg.get_help())
        .map(|help| return help.ansi().to_string())
        .unwrap_or_default();

    let choices = choices(arg);
    let described = !is_boolean(&choices)
        && choices
            .iter()
            .any(|value| return value.get_help().is_some());
    let listed = if described {
        choices
            .iter()
            .map(|value| {
                let help = value
                    .get_help()
                    .map(|help| return help.ansi().to_string())
                    .unwrap_or_default();
                return (quoted(value.get_name()), help);
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut notes = Vec::new();

    let short_aliases = arg.get_visible_short_aliases().unwrap_or_default();
    let long_aliases = arg.get_visible_aliases().unwrap_or_default();
    let aliases: Vec<String> = short_aliases
        .iter()
        .map(|short| return format!("-{short}"))
        .chain(long_aliases.iter().map(|long| return format!("--{long}")))
        .collect();
    if !aliases.is_empty() {
        notes.push(format!("[aliases: {}]", aliases.join(", ")));
    }

    if !described && !choices.is_empty() && !is_boolean(&choices) && inline_choices(arg).is_none() {
        let names: Vec<String> = choices
            .iter()
            .map(|value| return quoted(value.get_name()))
            .collect();
        notes.push(format!("[choices: {}]", names.join(", ")));
    }

    if let Some(variable) = arg.get_env().filter(|_| return !arg.is_hide_env_set()) {
        notes.push(format!(
            "[env: {}]",
            escape_controls(&variable.to_string_lossy())
        ));
    }

    if let Some(default) = shown_default(arg) {
        notes.push(format!("[default: {default}]"));
    }

    return Row {
        label,
        text,
        choices: listed,
        notes,
        next_line: arg.is_next_line_help_set() || command.is_next_line_help_set(),
    };
}

fn shown_default(arg: &Arg) -> Option<String> {
    if !takes_value(arg) || arg.is_hide_default_value_set() {
        return None;
    }
    let home = home_dir();
    let values: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|value| {
            let value = value.to_string_lossy();
            return home.as_deref().map_or_else(
                || return value.clone().into_owned(),
                |home| return shorten_home(&value, home),
            );
        })
        .collect();

    if matches!(values.join("").as_str(), "" | "false" | "0" | "0s" | "[]") {
        return None;
    }

    let separator = arg
        .get_value_delimiter()
        .map_or_else(|| return " ".to_owned(), String::from);
    let shown: Vec<String> = values.iter().map(|value| return quoted(value)).collect();

    return Some(shown.join(&separator));
}

fn home_dir() -> Option<String> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = env::var(variable).ok()?;
    let home = home.trim_end_matches(MAIN_SEPARATOR);
    // A root directory would match every absolute path.
    return (!home.is_empty() && !home.ends_with(':')).then(|| return home.to_owned());
}

// Replaces the home directory with `~` wherever it starts a path, also inside a list
// such as `PATH` or after `=`.
fn shorten_home(value: &str, home: &str) -> String {
    let mut out = String::new();
    let mut rest = value;

    while let Some((before, after)) = rest.split_once(home) {
        out.push_str(before);
        let starts = out.is_empty() || out.ends_with(['=', ':', ';', ',', ' ']);
        let ends =
            after.is_empty() || after.starts_with(|c| return is_separator(c) || ":;, ".contains(c));
        out.push_str(if starts && ends { "~" } else { home });
        rest = after;
    }

    out.push_str(rest);
    return out;
}

// The listed subcommands with their names, in the order help shows them.
fn command_rows(command: &Command) -> Vec<(&str, Row)> {
    let generated = !command.is_disable_help_subcommand_set();
    let mut listed: Vec<&Command> = command
        .get_subcommands()
        .filter(|sub| return !sub.is_hide_set())
        .collect();
    listed.sort_by_key(|sub| {
        let rank = match sub.get_name() {
            "help" => 2,
            "doctor" => 1,
            _ => 0,
        };
        return (rank, sub.get_display_order(), sub.get_name());
    });

    return listed
        .into_iter()
        .map(|sub| {
            let text = if generated && sub.get_name() == "help" {
                GENERATED_HELP_ABOUT.to_owned()
            } else {
                sub.get_about().map_or_else(
                    || {
                        let long = sub
                            .get_long_about()
                            .map(|about| return about.ansi().to_string())
                            .unwrap_or_default();
                        return long.split_once("\n\n").map_or_else(
                            || return long.clone(),
                            |(first, _)| {
                                return first.to_owned();
                            },
                        );
                    },
                    |about| return about.ansi().to_string(),
                )
            };
            let row = Row {
                label: command_label(sub),
                text,
                next_line: command.is_next_line_help_set(),
                ..Row::default()
            };
            return (sub.get_name(), row);
        })
        .collect();
}

// The commands under their headings, which keep the order the app added them in and
// stand before or after the rest by where their first command is.
fn command_sections(command: &Command, headings: &[(String, Vec<String>)]) -> Vec<Section> {
    let title = command.get_subcommand_help_heading().unwrap_or("Commands");
    let mut rest = Section::new(title);
    let mut rest_first = None;
    let mut headed: Vec<(Option<usize>, Section)> = Vec::new();

    for (title, _) in headings {
        let section = Section::new(title);
        if !headed
            .iter()
            .any(|(_, other)| return other.title == section.title)
        {
            headed.push((None, section));
        }
    }

    for (position, (name, row)) in command_rows(command).into_iter().enumerate() {
        let heading = headings
            .iter()
            .find(|(_, names)| return names.iter().any(|other| return other == name))
            .map(|(title, _)| return Section::new(title).title);
        let found = heading.and_then(|title| {
            return headed
                .iter_mut()
                .find(|(_, section)| return section.title == title);
        });
        if let Some((first, section)) = found {
            first.get_or_insert(position);
            section.rows.push(row);
        } else {
            rest_first.get_or_insert(position);
            rest.rows.push(row);
        }
    }

    let (before, after): (Vec<_>, Vec<_>) = headed.into_iter().partition(|(first, _)| {
        return rest_first.is_none_or(|rest| return first.is_some_and(|first| return first < rest));
    });

    return before
        .into_iter()
        .map(|(_, section)| return section)
        .chain(iter::once(rest))
        .chain(after.into_iter().map(|(_, section)| return section))
        .collect();
}

// Moves `--version` and then `--help` to the end of a section.
fn help_and_version_last(arg: &Arg) -> u8 {
    if arg.get_long() == Some("help") {
        return 2;
    }
    if matches!(arg.get_action(), ArgAction::Version) {
        return 1;
    }
    return 0;
}

fn sections(
    command: &Command,
    ancestors: &[&Command],
    command_headings: &[(String, Vec<String>)],
) -> Vec<Section> {
    let mut args: Vec<&Arg> = command
        .get_arguments()
        .filter(|arg| return !is_hidden(arg))
        .collect();
    let has_short = args.iter().any(|arg| return arg.get_short().is_some());
    let long_indent = if has_short { "    " } else { "" };

    // Headings keep the order in which the app declared their first argument.
    let mut headings: Vec<Section> = Vec::new();
    for arg in &args {
        if let Some(heading) = arg.get_help_heading() {
            let section = Section::new(heading);
            if !is_inherited(arg, ancestors)
                && !headings
                    .iter()
                    .any(|other| return other.title == section.title)
            {
                headings.push(section);
            }
        }
    }

    args.sort_by_key(|arg| {
        let position = arg.is_positional().then(|| return arg.get_index());
        return (
            help_and_version_last(arg),
            position.flatten(),
            arg.get_display_order(),
        );
    });

    let mut arguments = Section::new("Arguments");
    let mut flags = Section::new("Flags");
    let mut global = Section::new("Global Flags");

    // Command headings are for the root alone.
    let command_headings = if ancestors.is_empty() {
        command_headings
    } else {
        &[]
    };
    let commands = if has_listed_subcommands(command) {
        command_sections(command, command_headings)
    } else {
        Vec::new()
    };

    for arg in args {
        let label = if arg.is_positional() {
            positional_label(arg)
        } else {
            flag_label(arg, long_indent)
        };
        let row = arg_row(arg, label, command);

        if is_inherited(arg, ancestors) {
            global.rows.push(row);
            continue;
        }
        let fallback = if arg.is_positional() {
            &mut arguments
        } else {
            &mut flags
        };
        let Some(heading) = arg.get_help_heading() else {
            fallback.rows.push(row);
            continue;
        };
        let title = Section::new(heading).title;

        if title == arguments.title {
            arguments.rows.push(row);
        } else if title == flags.title {
            flags.rows.push(row);
        } else if let Some(section) = headings
            .iter_mut()
            .find(|other| return other.title == title)
        {
            section.rows.push(row);
        }
    }

    return iter::once(arguments)
        .chain(commands)
        .chain(iter::once(flags))
        .chain(headings)
        .chain(iter::once(global))
        .filter(|section| return !section.rows.is_empty())
        .collect();
}

// A line that stands alone and is not indented is a paragraph, which may be wrapped.
// Indented lines and lines the author broke stay as written.
fn is_paragraph(lines: &[&str], index: usize) -> bool {
    let blank = |index: Option<usize>| {
        return index
            .and_then(|index| return lines.get(index))
            .is_none_or(|line| return line.trim().is_empty());
    };
    return lines
        .get(index)
        .is_some_and(|line| return !line.starts_with(char::is_whitespace))
        && blank(index.checked_sub(1))
        && blank(Some(index + 1));
}

// Lays out text with notes that follow its last paragraph. A note is broken only when
// it is wider than the page.
fn layout(text: &str, notes: &[String], width: usize) -> Vec<String> {
    let text = text.replace("{n}", "\n");
    let lines: Vec<&str> = text.trim_matches('\n').trim_end().lines().collect();
    let mut out = Vec::new();

    for (index, line) in lines.iter().enumerate() {
        if !is_paragraph(&lines, index) {
            out.push(line.trim_end().to_owned());
            continue;
        }
        out.extend(wrap(line.replace('\t', " ").trim_end(), width));
    }

    let mut joins = lines
        .len()
        .checked_sub(1)
        .is_some_and(|last| return is_paragraph(&lines, last));
    for note in notes {
        match out.last_mut() {
            Some(last) if joins && visible_width(last) + 1 + visible_width(note) <= width => {
                last.push(' ');
                last.push_str(note);
            }
            _ => out.extend(wrap(note, width)),
        }

        joins = true;
    }
    return out;
}

fn row_lines(row: &Row, width: usize) -> Vec<String> {
    if row.choices.is_empty() {
        return layout(&row.text, &row.notes, width);
    }

    let mut lines = layout(&row.text, &[], width);
    let names = row
        .choices
        .iter()
        .map(|(name, _)| return visible_width(name))
        .max()
        .unwrap_or(0);
    let indent = names + GAP;

    for (name, help) in &row.choices {
        let room = width.saturating_sub(indent).max(MIN_TEXT_WIDTH);
        let mut help = layout(help, &[], room).into_iter();
        let pad = " ".repeat(indent - visible_width(name));
        let first = help.next().unwrap_or_default();
        lines.push(format!("{name}{pad}{first}").trim_end().to_owned());
        lines.extend(help.map(|line| return format!("{}{line}", " ".repeat(indent))));
    }

    lines.extend(layout("", &row.notes, width));
    return lines;
}

struct Page<'app> {
    width: usize,
    color: bool,
    headings: &'app [(String, Vec<String>)],
}

impl Page<'_> {
    fn bold(&self, text: &str) -> String {
        if self.color && !text.is_empty() {
            return format!("\x1b[1m{text}\x1b[0m");
        }
        return text.to_owned();
    }

    // App text keeps its styles only when the output has color.
    fn finish(&self, text: String) -> String {
        if self.color {
            return text;
        }
        return StyledStr::from(text).to_string();
    }

    fn render(&self, chain: &[&Command], ancestors: &[&Command], command: &Command) -> String {
        let generated = is_generated_help(ancestors.last(), command);
        let mut blocks = Vec::new();

        let before = command
            .get_before_long_help()
            .or_else(|| return command.get_before_help());
        let about = if generated {
            Some(GENERATED_HELP_ABOUT.to_owned())
        } else {
            command
                .get_long_about()
                .or_else(|| return command.get_about())
                .map(|about| return about.ansi().to_string())
        };
        for text in before
            .map(|text| return text.ansi().to_string())
            .into_iter()
            .chain(about)
        {
            blocks.push(layout(&text, &[], self.width).join("\n"));
        }

        let usage = custom_usage(command).unwrap_or_else(|| return usage_text(chain));
        blocks.push(usage.strip_prefix("Usage:").map_or_else(
            || return usage.clone(),
            |rest| return format!("{}{rest}", self.bold("Usage:")),
        ));

        if !generated {
            self.push_sections(&sections(command, ancestors, self.headings), &mut blocks);
        }

        let after = command
            .get_after_long_help()
            .or_else(|| return command.get_after_help());
        if let Some(text) = after {
            blocks.push(layout(&text.ansi().to_string(), &[], self.width).join("\n"));
        }

        blocks.retain(|block| return !block.is_empty());
        let mut text = self.finish(blocks.join("\n\n"));
        text.push('\n');
        return text;
    }

    fn push_sections(&self, sections: &[Section], blocks: &mut Vec<String>) {
        let cap = (self.width * 2 / 5).clamp(MIN_LABEL_WIDTH, MAX_LABEL_WIDTH);
        let widths = sections
            .iter()
            .flat_map(|section| return &section.rows)
            .map(|row| return visible_width(&row.label));
        let gutter = widths
            .filter(|&width| return width <= cap)
            .max()
            .unwrap_or(cap);
        let column = INDENT + gutter + GAP;

        for section in sections {
            let mut lines = vec![self.bold(&section.title)];
            for row in &section.rows {
                self.push_row(row, column, &mut lines);
            }
            blocks.push(lines.join("\n"));
        }
    }

    fn push_row(&self, row: &Row, column: usize, lines: &mut Vec<String>) {
        let text_column = if row.next_line {
            NEXT_LINE_COLUMN
        } else {
            column
        };
        let room = self.width.saturating_sub(text_column).max(MIN_TEXT_WIDTH);
        let mut text = row_lines(row, room).into_iter();
        let label_width = visible_width(&row.label);
        let indent = " ".repeat(INDENT);

        if !row.next_line && INDENT + label_width + GAP <= column {
            let first = text.next().unwrap_or_default();
            let label = self.bold(&row.label);
            if first.is_empty() {
                lines.push(format!("{indent}{label}"));
            } else {
                let pad = " ".repeat(column - INDENT - label_width);
                lines.push(format!("{indent}{label}{pad}{first}"));
            }
        } else {
            // Only a label wider than the whole page is broken.
            let room = self.width.saturating_sub(INDENT).max(MIN_TEXT_WIDTH);
            let label = if label_width > room {
                wrap(&row.label, room)
            } else {
                vec![row.label.clone()]
            };
            for part in label {
                lines.push(format!("{indent}{}", self.bold(&part)));
            }
        }

        let hanging = " ".repeat(text_column);
        lines.extend(text.map(|line| {
            if line.is_empty() {
                return line;
            }
            return format!("{hanging}{line}");
        }));
    }
}
