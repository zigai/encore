//! `testbed layered`, a command whose settings come from every layer, and
//! `testbed config`, which shows and changes them.

use std::collections::BTreeMap;
use std::io::{self, Write};

use clap::{Arg, ArgMatches, Command, FromArgMatches};
use encore_cli::config::{CommandArgs, ConfigArgs, Loader};
use encore_cli::doctor::{self, Doctor, Paths};
use encore_cli::run::{Context, Failure};
use encore_cli::version::VersionInfo;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    port: u16,
    token: String,
    telemetry: bool,
    server: BTreeMap<String, String>,
    name: String,
    note: Option<String>,
    retries: Option<u32>,
    ratio: f64,
    tags: Vec<String>,
    limits: Limits,
    rules: Vec<Rule>,
    workers: Workers,
}

// A number, or a word such as `auto`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum Workers {
    Count(u32),
    Named(String),
}

impl Default for Workers {
    fn default() -> Self {
        return Self::Count(1);
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Limits {
    depth: u8,
    label: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Rule {
    name: String,
    weight: u32,
}

#[derive(Debug, clap::Args)]
pub(super) struct Args {
    #[command(flatten)]
    config: ConfigArgs,
    #[command(flatten)]
    overrides: Overrides,
    #[arg(long, help = "Run the config checks instead")]
    health: bool,
}

#[derive(Debug, clap::Args)]
pub(super) struct ConfigCommand {
    #[command(flatten)]
    files: ConfigArgs,
    #[command(flatten)]
    overrides: Overrides,
    #[command(flatten)]
    command: CommandArgs,
}

#[derive(Debug, clap::Args, Serialize)]
struct Overrides {
    #[arg(long, help = "Port to listen on")]
    port: Option<u16>,
    #[arg(
        long,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        help = "Send usage data"
    )]
    telemetry: Option<bool>,
}

fn loader() -> Loader<Settings> {
    return Loader::new("testbed")
        .secret("token")
        .project_file(".testbed.toml");
}

pub(super) fn run(args: &Args) -> Result<(), Failure> {
    let loader = loader().args(&args.config).flags(&args.overrides);

    if args.health {
        return health(&loader);
    }
    return show(&loader);
}

/// The same command built at runtime.
pub(super) fn command() -> Command {
    return loader().augment(
        Command::new("layered")
            .about("Show settings from every layer")
            .arg(Arg::new("port").long("port"))
            .arg(Arg::new("telemetry").long("telemetry")),
    );
}

pub(super) fn run_matches(matches: &ArgMatches) -> Result<(), Failure> {
    let args = ConfigArgs::from_arg_matches(matches)
        .map_err(|error| return Failure::usage(error.to_string()))?;
    let loader = loader().args(&args).matches(
        &command(),
        matches,
        &[("port", "port"), ("telemetry", "telemetry")],
    );
    return show(&loader);
}

pub(super) fn configure(args: &ConfigCommand, context: &Context) -> Result<(), Failure> {
    return loader()
        .args(&args.files)
        .flags(&args.overrides)
        .run(&args.command, context);
}

/// `config` built at runtime.
pub(super) fn config_command() -> Command {
    return loader().augment(
        loader()
            .command()
            .arg(Arg::new("port").long("port").help("Port to listen on")),
    );
}

pub(super) fn configure_matches(matches: &ArgMatches, context: &Context) -> Result<(), Failure> {
    let args = ConfigArgs::from_arg_matches(matches)
        .map_err(|error| return Failure::usage(error.to_string()))?;
    return loader()
        .args(&args)
        .matches(&config_command(), matches, &[("port", "port")])
        .run_matches(matches, context);
}

fn show(loader: &Loader<Settings>) -> Result<(), Failure> {
    let config = loader.load()?;

    let mut stdout = io::stdout().lock();
    for setting in config.settings() {
        writeln!(
            stdout,
            "{}={} ({})",
            setting.key, setting.value, setting.origin
        )?;
    }
    return Ok(());
}

fn health(loader: &Loader<Settings>) -> Result<(), Failure> {
    let paths = Paths {
        config: loader.config_paths(),
        ..Paths::default()
    };
    let app =
        Doctor::new("testbed", VersionInfo::new("1.2.3")).paths_with(move || return paths.clone());
    return loader
        .register(app)
        .run(&doctor::DoctorArgs::<false, false>::default());
}
