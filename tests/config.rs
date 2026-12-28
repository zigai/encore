//! Layered configuration, through the public API.

#![cfg(feature = "config")]
#![expect(
    clippy::unwrap_used,
    reason = "helpers outside test functions fail the test"
)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Arg, ArgAction, Command, CommandFactory, FromArgMatches, Parser};
use encore_cli::config::{CommandArgs, Config, ConfigArgs, ConfigError, Layer, Loader, Setting};
use encore_cli::doctor::{self, CheckStatus, Doctor};
use encore_cli::run::{App, Failure};
use encore_cli::version::VersionInfo;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A value that no output may repeat.
const CANARY: &str = "hunter2canary";

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    port: u16,
    name: String,
    note: Option<String>,
    verbose: bool,
    tags: Vec<String>,
    token: String,
    mode: Mode,
    endpoint: Endpoint,
    server: Server,
    tls: Option<Tls>,
    labels: BTreeMap<String, String>,
    rules: Vec<Rule>,
}

impl Default for Settings {
    fn default() -> Self {
        return Self {
            port: 80,
            name: "app".to_owned(),
            note: None,
            verbose: false,
            tags: vec!["base".to_owned()],
            token: String::new(),
            mode: Mode::Fast,
            endpoint: Endpoint("local".to_owned()),
            server: Server::default(),
            tls: None,
            labels: BTreeMap::new(),
            rules: Vec::new(),
        };
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Server {
    host: String,
    workers: u8,
    #[serde(rename = "log-level")]
    log_level: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Tls {
    key_file: Option<String>,
    depth: Option<u8>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Rule {
    name: String,
    weight: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Fast,
    Safe,
}

/// A type whose own error quotes what it rejects.
#[derive(Debug, Serialize)]
struct Endpoint(String);

impl<'de> Deserialize<'de> for Endpoint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.contains(' ') || text.starts_with("hunter2") {
            return Err(D::Error::custom(format!("bad endpoint {text}")));
        }
        return Ok(Self(text));
    }
}

/// The files of one test: a system file, a user file and a project two folders up.
struct Sandbox(TempDir);

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self(tempfile::tempdir().unwrap());
        fs::create_dir_all(sandbox.path("home/.config/app")).unwrap();
        fs::create_dir_all(sandbox.path("project/deep/deeper")).unwrap();
        return sandbox;
    }

    fn path(&self, relative: &str) -> PathBuf {
        // Joined one by one, because origins print the separators of the platform.
        return self.0.path().join(relative.split('/').collect::<PathBuf>());
    }

    fn write(&self, relative: &str, text: &str) {
        fs::write(self.path(relative), text).unwrap();
    }

    fn system(&self, text: &str) {
        self.write("system.toml", text);
    }

    fn user(&self, text: &str) {
        self.write("home/.config/app/config.toml", text);
    }

    fn project(&self, text: &str) {
        self.write("project/.app.toml", text);
    }

    fn loader_of<T>(&self, variables: &[(&str, &str)]) -> Loader<T>
    where
        T: DeserializeOwned + Serialize + Default,
    {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut environment = vec![(OsString::from(home), self.path("home").into_os_string())];
        environment.extend(
            variables
                .iter()
                .map(|&(name, value)| return (name.into(), value.into())),
        );
        return Loader::new("app")
            .system_file(self.path("system.toml"))
            .project_file(".app.toml")
            .current_dir(self.path("project/deep/deeper"))
            .environment(environment)
            .quiet();
    }

    fn loader(&self, variables: &[(&str, &str)]) -> Loader<Settings> {
        return self.loader_of(variables).secret("token");
    }
}

fn setting<'config, T>(config: &'config Config<T>, key: &str) -> &'config Setting {
    return config
        .settings()
        .iter()
        .find(|setting| return setting.key == key)
        .unwrap();
}

// The value and the origin of one key, as `show` would print them.
fn shown<T>(config: &Config<T>, key: &str) -> (Value, String) {
    let setting = setting(config, key);
    return (setting.value.clone(), setting.origin.to_string());
}

fn failure<T>(result: Result<Config<T>, ConfigError>) -> ConfigError {
    let error = result.map(drop).unwrap_err();
    let text = format!("{error}\n{error:?}\n{}", json!(error.problems()));
    assert!(!text.contains(CANARY), "{text}");
    return error;
}

// Each problem's key and origin.
fn places(error: &ConfigError) -> Vec<(String, String)> {
    return error
        .problems()
        .iter()
        .map(|problem| {
            return (
                problem.key.clone().unwrap_or_default(),
                problem
                    .origin
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            );
        })
        .collect();
}

#[derive(Debug, Parser)]
struct Cli {
    #[command(flatten)]
    config: ConfigArgs,
    #[command(flatten)]
    overrides: Overrides,
}

#[derive(Debug, clap::Args, Serialize)]
struct Overrides {
    #[arg(long, short)]
    port: Option<u16>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    verbose: Option<bool>,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long)]
    #[serde(rename = "server.host")]
    host: Option<String>,
    #[arg(long)]
    note: bool,
}

fn overrides(args: &[&str]) -> Cli {
    return Cli::try_parse_from(["app"].iter().chain(args)).unwrap();
}

#[test]
fn each_layer_wins_over_the_one_below_it_and_keeps_what_it_does_not_set() {
    let sandbox = Sandbox::new();
    sandbox.system(
        "port = 1\nname = \"system\"\ntags = [\"a\", \"b\"]\n\
         [server]\nhost = \"system\"\nworkers = 1\n[labels]\nsystem = \"1\"\n",
    );
    sandbox.user("port = 2\nname = \"user\"\n[server]\nworkers = 2\n[labels]\nuser = \"2\"\n");
    sandbox.project("port = 3\nserver = { log-level = \"project\" }\ntags = [\"c\"]\n");

    // Defaults, then the files.
    let config = sandbox.loader(&[]).load().unwrap();
    assert_eq!(shown(&config, "mode").0, json!("fast"));
    assert_eq!(shown(&config, "port").0, json!(3));
    assert_eq!(shown(&config, "name").0, json!("user"));
    assert_eq!(shown(&config, "tags").0, json!(["c"]));
    assert_eq!(shown(&config, "server.host").0, json!("system"));
    assert_eq!(shown(&config, "server.workers").0, json!(2));
    assert_eq!(shown(&config, "server.log-level").0, json!("project"));
    assert_eq!(
        config.value().labels,
        BTreeMap::from([
            ("system".to_owned(), "1".to_owned()),
            ("user".to_owned(), "2".to_owned())
        ])
    );

    // The environment over the files.
    let loader = sandbox.loader(&[
        ("APP_PORT", "4"),
        ("APP_SERVER__WORKERS", "4"),
        ("APP_TAGS", "d,e"),
        ("APP_LABELS", "{env = \"4\"}"),
    ]);
    let config = loader.load().unwrap();
    assert_eq!(config.value().port, 4);
    assert_eq!(config.value().server.workers, 4);
    assert_eq!(config.value().server.host, "system");
    assert_eq!(config.value().tags, ["d", "e"]);
    assert_eq!(config.value().labels.len(), 3);

    // Flags over the environment.
    let cli = overrides(&["--port", "5", "--tag", "f", "--host", "flag"]);
    let config = loader.flags(&cli.overrides).load().unwrap();
    assert_eq!(config.value().port, 5);
    assert_eq!(config.value().tags, ["f"]);
    assert_eq!(config.value().server.host, "flag");
    assert_eq!(config.value().server.workers, 4);
}

#[test]
fn only_a_passed_flag_overrides() {
    let sandbox = Sandbox::new();
    sandbox.user("port = 2\nverbose = true\ntags = [\"a\"]\n[server]\nhost = \"user\"\n");

    let unset = overrides(&[]);
    let config = sandbox.loader(&[]).flags(&unset.overrides).load().unwrap();
    assert_eq!(config.value().port, 2);
    assert!(config.value().verbose);
    assert_eq!(config.value().tags, ["a"]);
    assert_eq!(config.value().server.host, "user");
    assert_eq!(config.value().note, None);

    let default = overrides(&["--port", "80"]);
    let config = sandbox
        .loader(&[])
        .flags(&default.overrides)
        .load()
        .unwrap();
    assert_eq!(config.value().port, 80);
}

#[test]
fn a_flag_with_a_clap_default_is_refused() {
    #[derive(clap::Args, Serialize)]
    struct Defaulted {
        #[arg(long, default_value_t = 9)]
        port: u16,
    }

    let sandbox = Sandbox::new();
    let error = failure(sandbox.loader(&[]).flags(&Defaulted { port: 9 }).load());
    assert!(error.to_string().contains("--port"), "{error}");
}

#[test]
fn the_config_flags_keep_the_description_of_their_command() {
    #[derive(Parser)]
    #[command(about = "Serves files")]
    struct Server {
        #[command(flatten)]
        config: ConfigArgs,
    }

    let derived = Server::command();
    let built = Sandbox::new()
        .loader(&[])
        .augment(Command::new("app").about("Serves files"));

    for command in [derived, built] {
        assert_eq!(command.get_about().unwrap().to_string(), "Serves files");
    }
}

#[test]
fn a_runtime_command_overrides_only_what_was_typed() {
    let sandbox = Sandbox::new();
    sandbox.user("port = 2\nverbose = true\n[server]\nhost = \"user\"\n");
    let loader = sandbox.loader(&[]);
    let command = loader.augment(
        Command::new("app").subcommand(
            Command::new("serve")
                .arg(Arg::new("port").long("listen").default_value("7"))
                .arg(Arg::new("quiet").long("quiet").action(ArgAction::SetTrue))
                .arg(Arg::new("host").long("host")),
        ),
    );
    let bindings = [
        ("port", "port"),
        ("verbose", "quiet"),
        ("server.host", "host"),
    ];
    let load = |args: &[&str]| {
        let matches = command.clone().try_get_matches_from(args).unwrap();
        let (_, serve) = matches.subcommand().unwrap();
        return loader
            .clone()
            .matches(&command, serve, &bindings)
            .load()
            .unwrap();
    };

    let config = load(&["app", "serve"]);
    assert_eq!(config.value().port, 2);
    assert!(config.value().verbose);
    assert_eq!(config.value().server.host, "user");

    let config = load(&["app", "serve", "--listen", "7", "--host", "123"]);
    assert_eq!(config.value().port, 7);
    assert_eq!(config.value().server.host, "123");
    assert_eq!(shown(&config, "port").1, "flag --listen");
}

#[test]
fn config_flags_choose_which_files_are_read() {
    let sandbox = Sandbox::new();
    sandbox.system("name = \"system\"\n");
    sandbox.user("port = 2\n");
    sandbox.write("project/deep/deeper/other.toml", "port = 9\n");
    let named = |path: &str| {
        return ConfigArgs {
            config: Some(path.into()),
            no_config: false,
        };
    };
    let none = ConfigArgs {
        config: None,
        no_config: true,
    };

    // The named file replaces the others, from the flag or the variable.
    let config = sandbox
        .loader(&[])
        .args(&named("other.toml"))
        .load()
        .unwrap();
    assert_eq!(
        (config.value().port, config.value().name.as_str()),
        (9, "app")
    );
    let other = sandbox.path("project/deep/deeper/other.toml");
    let variable = [("APP_CONFIG", other.to_str().unwrap())];
    let config = sandbox.loader(&variable).load().unwrap();
    assert_eq!(config.value().port, 9);
    assert_eq!(config.files()[0].selected_by.as_deref(), Some("APP_CONFIG"));

    let error = failure(sandbox.loader(&[]).args(&named("missing.toml")).load());
    assert!(error.to_string().contains("missing.toml"), "{error}");
    let error = failure(sandbox.loader(&[("APP_CONFIG", "gone.toml")]).load());
    assert!(error.to_string().contains("APP_CONFIG"), "{error}");
    let error = failure(sandbox.loader(&[]).args(&named(".")).load());
    assert!(error.to_string().contains("not a regular file"), "{error}");

    let config = sandbox.loader(&variable).args(&none).load().unwrap();
    assert_eq!(config.value().port, 80);
    assert!(config.files().is_empty());
}

#[test]
fn missing_default_files_are_not_errors() {
    let sandbox = Sandbox::new();

    let config = sandbox.loader(&[]).load().unwrap();

    assert_eq!(config.value().port, 80);
    assert!(config.files().is_empty());
}

#[test]
fn a_bad_value_is_located_in_every_layer_without_being_repeated() {
    let sandbox = Sandbox::new();
    let at = |file: &str, line: usize| return format!("{}:{line}", sandbox.path(file).display());
    let user = "home/.config/app/config.toml";
    let bad = format!("\nport = \"{CANARY}\"\n");
    let expected = |origin: String| return vec![("port".to_owned(), origin)];

    for (file, write) in [
        ("system.toml", Sandbox::system as fn(&Sandbox, &str)),
        (user, Sandbox::user),
        ("project/.app.toml", Sandbox::project),
    ] {
        write(&sandbox, &bad);
        let error = failure(sandbox.loader(&[]).load());
        assert_eq!(places(&error), expected(at(file, 2)));
        assert!(error.to_string().contains("0 to 65535"), "{error}");
        fs::remove_file(sandbox.path(file)).unwrap();
    }

    sandbox.write("named.toml", &bad);
    let args = ConfigArgs {
        config: Some(sandbox.path("named.toml")),
        no_config: false,
    };
    let error = failure(sandbox.loader(&[]).args(&args).load());
    assert_eq!(places(&error), expected(at("named.toml", 2)));

    let error = failure(sandbox.loader(&[("APP_PORT", CANARY)]).load());
    assert_eq!(
        places(&error),
        expected("environment variable APP_PORT".to_owned())
    );

    let command = Command::new("app").arg(Arg::new("port").long("port"));
    let matches = command
        .clone()
        .try_get_matches_from(["app", "--port", CANARY])
        .unwrap();
    let error = failure(
        sandbox
            .loader(&[])
            .matches(&command, &matches, &[("port", "port")])
            .load(),
    );
    assert_eq!(places(&error), expected("flag --port".to_owned()));
}

#[test]
fn every_kind_of_rejection_names_the_key_and_line_without_the_value() {
    let sandbox = Sandbox::new();
    let path = sandbox.path("home/.config/app/config.toml");
    for (text, key, line) in [
        (format!("mode = \"{CANARY}\""), "mode", 1),
        (format!("endpoint = \"{CANARY}\""), "endpoint", 1),
        (
            format!("[server]\nworkers = \"{CANARY}\""),
            "server.workers",
            2,
        ),
        (
            format!("[[rules]]\n[[rules]]\nweight = \"{CANARY}\""),
            "rules.1.weight",
            3,
        ),
        (format!("[labels]\nteam = [\"{CANARY}\"]"), "labels.team", 2),
        (format!("tls = {{ depth = \"{CANARY}\" }}"), "tls.depth", 1),
        (format!("[mode]\n{CANARY} = 1"), "mode", 1),
        (format!("server = \"{CANARY}\""), "server", 1),
        ("port = 70000".to_owned(), "port", 1),
    ] {
        sandbox.user(&text);
        let error = failure(sandbox.loader(&[]).load());
        let origin = format!("{}:{line}", path.display());
        assert_eq!(places(&error), [(key.to_owned(), origin)], "{text}");
    }

    for text in [
        format!("token = \"{CANARY}"),
        format!("token = {CANARY}"),
        format!("port = 1\ntoken = \"{CANARY}\" {CANARY}"),
        format!("token = \"a\"\ntoken = \"{CANARY}\""),
    ] {
        sandbox.user(&text);
        let error = failure(sandbox.loader(&[]).load());
        let line = text.lines().count();
        let origin = format!("{}:{line}", path.display());
        assert_eq!(places(&error), [(String::new(), origin)], "{text}");
    }
}

#[test]
fn all_problems_are_reported_together() {
    let sandbox = Sandbox::new();
    sandbox.user(&format!(
        "port = \"{CANARY}\"\nverbose = \"{CANARY}\"\ntags = [1]\n[server]\nworkers = -1\n"
    ));

    let error = failure(sandbox.loader(&[]).load());

    let keys: Vec<String> = places(&error)
        .into_iter()
        .map(|(key, _)| return key)
        .collect();
    assert_eq!(keys, ["port", "verbose", "tags.0", "server.workers"]);
}

#[test]
fn a_secret_is_hidden_from_settings_errors_debug_and_doctor() {
    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Accounts {
        accounts: Vec<Account>,
        keys: BTreeMap<String, u32>,
        unset: String,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Account {
        user: String,
        password: String,
    }

    let sandbox = Sandbox::new();
    sandbox.user(&format!(
        "[[accounts]]\nuser = \"ann\"\npassword = \"{CANARY}\"\n[keys]\n{CANARY} = 1\n"
    ));
    let loader = sandbox
        .loader_of::<Accounts>(&[])
        .secret("accounts.*.password")
        .secret("keys")
        .secret("unset");

    let config = loader.load().unwrap();
    assert_eq!(
        shown(&config, "accounts").0,
        json!([{"user": "ann", "password": "[redacted]"}])
    );
    assert_eq!(shown(&config, "keys").0, json!("[redacted]"));
    assert_eq!(shown(&config, "unset").0, json!(""));
    assert!(setting(&config, "accounts").secret);
    let text = format!("{config:?}{loader:?}{}", json!(config.settings()));
    assert!(!text.contains(CANARY), "{text}");

    sandbox.user(&format!("[keys]\n{CANARY} = \"x\"\n"));
    let error = failure(loader.load());
    assert_eq!(places(&error)[0].0, "keys");
}

#[test]
fn origins_name_the_layer_and_the_line_variable_or_flag() {
    let sandbox = Sandbox::new();
    sandbox.system("name = \"system\"\n");
    sandbox.user("\n[server]\nhost = \"user\"\n");
    sandbox.project("tags = [\"p\"]\n");

    let cli = overrides(&["-p", "5"]);

    let config = sandbox
        .loader(&[("APP_SERVER__LOG_LEVEL", "debug"), ("WORKERS", "3")])
        .env_name("server.workers", "WORKERS")
        .flags(&cli.overrides)
        .load()
        .unwrap();

    let at = |file: &str, line: usize| return format!("{}:{line}", sandbox.path(file).display());

    for (key, layer, origin) in [
        ("mode", Layer::Default, "default".to_owned()),
        ("note", Layer::Default, "default".to_owned()),
        ("name", Layer::System, at("system.toml", 1)),
        (
            "server.host",
            Layer::User,
            at("home/.config/app/config.toml", 3),
        ),
        ("tags", Layer::Project, at("project/.app.toml", 1)),
        (
            "server.log-level",
            Layer::Env,
            "environment variable APP_SERVER__LOG_LEVEL".to_owned(),
        ),
        (
            "server.workers",
            Layer::Env,
            "environment variable WORKERS".to_owned(),
        ),
        ("port", Layer::Flag, "flag --port".to_owned()),
    ] {
        let setting = setting(&config, key);
        assert_eq!(
            (setting.origin.layer, setting.origin.to_string()),
            (layer, origin),
            "{key}"
        );
    }
}

#[test]
fn environment_values_take_the_type_of_their_key() {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Typed {
        text: String,
        maybe: Option<String>,
        list: Vec<String>,
        numbers: Vec<u32>,
        nested: Server,
        absent: Option<Tls>,
        table: BTreeMap<String, String>,
        #[serde(flatten)]
        flat: Flat,
        number: Option<u64>,
        switch: Option<bool>,
    }

    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Flat {
        flat_text: String,
        flat_number: u16,
        flat_maybe: Option<String>,
    }

    let sandbox = Sandbox::new();
    let config = sandbox
        .loader_of::<Typed>(&[
            ("APP_TEXT", "123"),
            ("APP_MAYBE", "true"),
            ("APP_LIST", "[123, true, \"a,b\"]"),
            ("APP_NUMBERS", "1,2"),
            ("APP_NESTED__HOST", "456"),
            ("APP_NESTED", "{workers = 7}"),
            ("APP_ABSENT__KEY_FILE", "false"),
            ("APP_ABSENT__DEPTH", "2"),
            ("APP_TABLE", "{a = 1}"),
            ("APP_TABLE__B", "false"),
            ("APP_FLAT_TEXT", "8"),
            ("APP_FLAT_NUMBER", "9"),
            ("APP_FLAT_MAYBE", "10"),
            ("APP_NUMBER", "11"),
            ("APP_SWITCH", "false"),
            ("APP_UNRELATED", "x"),
        ])
        .load()
        .unwrap();
    let typed = config.value();

    assert_eq!(typed.text, "123");
    assert_eq!(typed.maybe.as_deref(), Some("true"));
    assert_eq!(typed.list, ["123", "true", "a,b"]);
    assert_eq!(typed.numbers, [1, 2]);
    assert_eq!(
        (typed.nested.host.as_str(), typed.nested.workers),
        ("456", 7)
    );
    let absent = typed.absent.as_ref().unwrap();
    assert_eq!(
        (absent.key_file.as_deref(), absent.depth),
        (Some("false"), Some(2))
    );
    assert_eq!(typed.table["a"], "1");
    assert_eq!(typed.table["b"], "false");
    assert_eq!(
        (typed.flat.flat_text.as_str(), typed.flat.flat_number),
        ("8", 9)
    );
    assert_eq!(typed.flat.flat_maybe.as_deref(), Some("10"));
    assert_eq!((typed.number, typed.switch), (Some(11), Some(false)));
    assert!(config.unknown_keys().is_empty());
}

#[test]
fn unknown_keys_are_data_at_any_depth_and_do_not_stop_the_load() {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Nested {
        server: Server,
        rules: Vec<Rule>,
        #[serde(flatten)]
        extra: Extra,
        #[serde(alias = "colour", skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        inner: Inner,
    }

    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Extra {
        limit: u32,
    }

    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Inner {
        size: u32,
        #[serde(flatten)]
        extra: Extra,
    }

    let sandbox = Sandbox::new();
    sandbox.user(
        "limt = 1\ncolour = \"red\"\n[server]\nhots = \"a\"\n[[rules]]\nnmae = \"b\"\n\
         [inner]\nsiez = 2\n[zzz]\na = 1\n",
    );

    let config = sandbox.loader_of::<Nested>(&[]).load().unwrap();

    let found: Vec<(String, Option<usize>, Option<String>)> = config
        .unknown_keys()
        .iter()
        .map(|unknown| {
            return (
                unknown.key.clone(),
                unknown.origin.line,
                unknown.suggestion.clone(),
            );
        })
        .collect();
    let expected = |key: &str, line, suggestion: Option<&str>| {
        return (key.to_owned(), Some(line), suggestion.map(str::to_owned));
    };
    assert_eq!(
        found,
        [
            expected("limt", 1, Some("limit")),
            expected("server.hots", 4, Some("server.host")),
            expected("rules.0.nmae", 6, Some("rules.0.name")),
            expected("inner.siez", 8, Some("inner.size")),
            expected("zzz", 9, None),
        ]
    );
}

#[test]
fn a_type_that_denies_unknown_keys_reports_each_with_its_line() {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct Strict {
        port: u16,
    }

    let sandbox = Sandbox::new();
    sandbox.user(&format!("prot = \"{CANARY}\"\n"));

    let error = failure(sandbox.loader_of::<Strict>(&[]).load());

    assert_eq!(places(&error)[0].0, "prot");
    assert!(error.to_string().contains("did you mean `port`"), "{error}");
}

#[test]
fn a_bad_value_in_a_flattened_field_is_still_located() {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Outer {
        #[serde(flatten)]
        flat: Server,
    }

    let sandbox = Sandbox::new();
    sandbox.user(&format!("host = \"a\"\nworkers = \"{CANARY}\"\n"));

    let error = failure(sandbox.loader_of::<Outer>(&[]).load());

    let path = sandbox.path("home/.config/app/config.toml");
    assert_eq!(
        places(&error),
        [("workers".to_owned(), format!("{}:2", path.display()))]
    );
}

#[test]
fn a_flag_turns_off_a_boolean_that_a_file_turns_on() {
    let sandbox = Sandbox::new();
    sandbox.user("verbose = true\n");

    let cli = overrides(&["--verbose=false"]);
    let config = sandbox.loader(&[]).flags(&cli.overrides).load().unwrap();

    assert!(!config.value().verbose);
}

#[test]
fn keys_and_candidate_text_can_be_checked_without_loading() {
    let sandbox = Sandbox::new();
    let loader = sandbox.loader(&[]);
    let path = Path::new("candidate.toml");

    let keys = loader.keys();
    let names: Vec<&str> = keys.iter().map(|key| return key.name.as_str()).collect();
    for name in [
        "port",
        "note",
        "server.log-level",
        "tls.depth",
        "rules.*.weight",
    ] {
        assert!(names.contains(&name), "{name} not in {names:?}");
    }

    assert!(loader.is_secret("token"));

    assert_eq!(loader.validate(path, "port = 1").unwrap(), []);
    assert_eq!(loader.validate(path, "prot = 1").unwrap()[0].key, "prot");
    let error = loader
        .validate(path, &format!("port = \"{CANARY}\""))
        .unwrap_err();
    assert_eq!(
        places(&error)[0],
        ("port".to_owned(), "candidate.toml:1".to_owned())
    );
    assert!(!path.exists());
}

fn report(loader: &Loader<Settings>) -> doctor::Report {
    let paths = doctor::Paths {
        config: loader.config_paths(),
        ..doctor::Paths::default()
    };
    let doctor =
        Doctor::new("app", VersionInfo::new("1.0.0")).paths_with(move || return paths.clone());
    return loader
        .register(doctor)
        .collect(&doctor::Options::default())
        .unwrap();
}

fn row<'report>(report: &'report doctor::Report, id: &str) -> &'report doctor::Check {
    return report
        .checks
        .iter()
        .find(|check| return check.id == id)
        .unwrap();
}

#[test]
fn doctor_reports_file_state_and_unknown_keys() {
    let sandbox = Sandbox::new();
    sandbox.user("prot = 1\n");

    let found = report(&sandbox.loader(&[]));

    assert_eq!(row(&found, "config.file").status, CheckStatus::Ok);
    let keys = row(&found, "config.keys");
    assert_eq!(keys.status, CheckStatus::Warn);
    assert!(
        keys.details[0].contains(":1: unknown key `prot`"),
        "{keys:?}"
    );
    let states: Vec<doctor::ConfigStatus> = found
        .paths
        .config
        .iter()
        .map(|path| return path.status)
        .collect();
    assert_eq!(
        states,
        [doctor::ConfigStatus::NotFound, doctor::ConfigStatus::Loaded]
    );
}

#[test]
fn doctor_runs_when_loading_fails_and_prints_no_value() {
    let sandbox = Sandbox::new();
    sandbox.user(&format!("token = \"{CANARY}\"\nport = \"{CANARY}\"\n"));
    let loader = sandbox.loader(&[("APP_NAME", CANARY), ("APP_TOKEN", CANARY)]);

    let found = report(&loader);

    let file = row(&found, "config.file");
    assert_eq!(file.status, CheckStatus::Fail);
    assert!(
        file.details[0].contains("config.toml:2: `port`"),
        "{file:?}"
    );
    assert_eq!(row(&found, "config.keys").status, CheckStatus::Skip);
    assert_eq!(found.paths.config[1].status, doctor::ConfigStatus::Invalid);
    let render = doctor::RenderOptions::detect();
    let text = doctor::render_text(&found, &render);
    let json = doctor::render_json(&found, &render).unwrap();
    assert!(!text.contains(CANARY), "{text}");
    assert!(!json.contains(CANARY), "{json}");
}

#[test]
fn unset_removes_empty_nested_inline_tables() {
    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Host {
        url: String,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Nested {
        hosts: BTreeMap<String, Host>,
    }

    let sandbox = Sandbox::new();
    sandbox.user("hosts = { prod = { url = \"https://a\" } }\n");
    let loader = sandbox.loader_of::<Nested>(&[]);
    let matches = loader
        .command()
        .try_get_matches_from(["config", "unset", "hosts.prod.url"])
        .expect("matches");
    let args = CommandArgs::from_arg_matches(&matches).expect("args");

    let code = App::command(Command::new("demo").about("demo")).run_from(
        ["demo"],
        |_, context| -> Result<(), Failure> {
            return loader.run(&args, context);
        },
    );
    assert_eq!(code, 0);

    let loaded = loader.load().expect("load");
    assert!(loaded.value().hosts.is_empty());
    assert_eq!(
        fs::read_to_string(sandbox.path("home/.config/app/config.toml")).expect("read"),
        ""
    );
}

#[test]
fn unset_keeps_inline_table_array_elements_while_cleaning_nested_tables() {
    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Inner {
        url: String,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Entry {
        url: String,
        nested: Inner,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct Listed {
        items: Vec<Entry>,
    }

    let unset = |initial: &str, key: &str| {
        let sandbox = Sandbox::new();
        sandbox.user(initial);
        let loader = sandbox.loader_of::<Listed>(&[]);
        let matches = loader
            .command()
            .try_get_matches_from(["config", "unset", key])
            .expect("matches");
        let args = CommandArgs::from_arg_matches(&matches).expect("args");

        let code = App::command(Command::new("demo").about("demo")).run_from(
            ["demo"],
            |_, context| -> Result<(), Failure> {
                return loader.run(&args, context);
            },
        );
        assert_eq!(code, 0, "{key}");

        let loaded = loader.load().expect("load");
        let raw = fs::read_to_string(sandbox.path("home/.config/app/config.toml")).expect("read");
        return (loaded.into_value(), raw);
    };
    let (listed, raw) = unset("items = [{ url = \"https://a\" }]\n", "items.0.url");
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].url, "");
    assert_eq!(raw, "items = [{}]\n");

    let (listed, raw) = unset(
        "items = [{ nested = { url = \"https://a\" } }]\n",
        "items.0.nested.url",
    );
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].nested.url, "");
    assert_eq!(raw, "items = [{}]\n");
}
