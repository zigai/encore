//! `testbed layered`: a command whose settings come from every layer.

use std::collections::BTreeMap;
use std::io::{self, Write};

use clap::{Arg, ArgMatches, Command, FromArgMatches};
use encore::config::{ConfigArgs, Loader};
use encore::doctor::{self, Doctor, Paths};
use encore::run::Failure;
use encore::version::VersionInfo;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    port: u16,
    token: String,
    telemetry: bool,
    server: BTreeMap<String, String>,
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
    let app = Doctor::new("testbed", VersionInfo::new("1.2.3")).paths(paths);
    return loader
        .register(app)
        .run(&doctor::DoctorArgs::<false, false>::default());
}
