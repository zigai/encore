//! `testbed doctor`: the checks of a small application with a config file, an external
//! tool, a cache, a lock file and, when configured, a socket and a registry.

use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use encore_cli::doctor::{
    self, CheckSpec, ConfigPath, Doctor, Fix, NamedPath, Options, Outcome, Paths, Repair,
};
use encore_cli::version::VersionInfo;
use encore_cli::xdg::{AppDir, Dirs, DirsError};

const TOOL_LIMIT: Duration = Duration::from_secs(2);

struct Locations {
    config: PathBuf,
    config_source: Option<&'static str>,
    data: AppDir,
    cache: AppDir,
}

fn locations() -> Result<Locations, DirsError> {
    let dirs = Dirs::new("testbed")?;
    let (config, config_source) = match env::var_os("TESTBED_CONFIG") {
        Some(path) => (PathBuf::from(path), Some("TESTBED_CONFIG")),
        None => (dirs.config()?.path.join("config.toml"), None),
    };

    return Ok(Locations {
        config,
        config_source,
        data: dirs.data()?,
        cache: dirs.cache()?,
    });
}

fn parse_config(text: &str) -> Result<(), String> {
    let bad: Vec<String> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            return !line.is_empty() && !line.starts_with('#') && !line.contains('=');
        })
        .map(|(index, line)| return format!("line {}: expected key = value: {line}", index + 1))
        .collect();

    if bad.is_empty() {
        return Ok(());
    }
    return Err(bad.join("\n"));
}

/// What every other command does before it starts.
pub(super) fn load_config() -> Result<(), Box<dyn Error + Send + Sync>> {
    let path = locations()?.config;

    match fs::read_to_string(&path) {
        Ok(text) => parse_config(&text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    return Ok(());
}

/// The parsed flags, with what an application's global `--dry-run` would add.
pub(super) fn options(mut parsed: Options) -> Options {
    parsed.dry_run = env::var_os("TESTBED_DRY_RUN").is_some();
    return parsed;
}

// A warning whose repair goes wrong as `TESTBED_REPAIR` says: it returns an error,
// or succeeds without changing anything.
fn with_broken_repair(app: Doctor) -> Doctor {
    let Ok(mode) = env::var("TESTBED_REPAIR") else {
        return app;
    };
    let status: fn(&'static str) -> Outcome = if mode == "useless" {
        Outcome::fail
    } else {
        Outcome::warn
    };
    let action = format!("rebuild {}/index", env::var("HOME").unwrap_or_default());

    return app.check(
        CheckSpec::new("state.index", "State", move || {
            return Ok(status("stale index"));
        })
        .repair(Repair::new(action, move || {
            if mode == "useless" {
                return Ok(());
            }
            return Err("disk\nfull\x1b[2J".into());
        })),
    );
}

/// Builds the checks without reading anything the application would load.
pub(super) fn diagnostics(version: VersionInfo) -> Result<Doctor, DirsError> {
    let Locations {
        config,
        config_source,
        data,
        cache,
    } = locations()?;
    let lock = data.path.join("stale.lock");
    let index = cache.path.join("index");

    let mut entry = ConfigPath {
        path: config.display().to_string(),
        status: doctor::config_status(&config, parse_config),
        source: config_source.map(str::to_owned),
    };
    if env::var_os("TESTBED_NO_CONFIG").is_some() {
        entry.status = doctor::ConfigStatus::Skipped;
        entry.source = Some("TESTBED_NO_CONFIG".to_owned());
    }

    let paths = Paths {
        config: vec![entry],
        data: Some(data.into()),
        cache: Some(cache.clone().into()),
        extra: vec![NamedPath::new("lock file", lock.as_path())],
        ..Paths::default()
    };

    let mut app = Doctor::new("testbed", version)
        .paths_with(move || return paths.clone())
        .env("TESTBED_CONFIG")
        .env("TESTBED_REGISTRY")
        .secret_env("TESTBED_TOKEN")
        .check(CheckSpec::new("install.path", "Install", || {
            return Ok(doctor::check_path_copies("testbed").into());
        }))
        .check(CheckSpec::new("config.file", "Config", move || {
            return Ok(doctor::check_config_file(&config, parse_config));
        }))
        .check(CheckSpec::new("dependencies.tool", "Dependencies", || {
            return Ok(doctor::check_binary(
                "testbed-tool",
                &["--version"],
                TOOL_LIMIT,
            ));
        }));

    let dir = cache.path.clone();
    let repaired = cache.path;
    app = app
        .check(
            CheckSpec::new("cache.dir", "Cache", move || {
                return Ok(doctor::check_dir_writable(&dir));
            })
            .repair(Repair::new(
                "make the cache directory writable",
                move || {
                    fs::set_permissions(&repaired, fs::Permissions::from_mode(0o700))?;
                    return Ok(());
                },
            )),
        )
        .check(
            CheckSpec::new("cache.index", "Cache", move || {
                if index.is_file() {
                    return Ok(Outcome::ok("index present"));
                }
                return Ok(Outcome::info("index not built yet"));
            })
            .needs("cache.dir"),
        );

    let removed = lock.clone();
    app = app.check(
        CheckSpec::new("state.lock", "State", move || {
            if !lock.exists() {
                return Ok(Outcome::ok("no stale lock"));
            }
            let shown = lock.display();
            return Ok(Outcome::warn(format!("stale lock at {shown}"))
                .fix(Fix::manual(format!("Delete {shown}"))));
        })
        .repair(
            Repair::new("delete the stale lock", move || {
                fs::remove_file(&removed)?;
                return Ok(());
            })
            .destructive(),
        ),
    );

    let socket = env::var_os("TESTBED_SOCKET").map(PathBuf::from);
    let configured = socket.is_some();
    app = app.check(
        CheckSpec::new("state.socket", "State", move || {
            let path = socket.as_deref().ok_or("TESTBED_SOCKET is not set")?;
            return Ok(doctor::check_socket(path));
        })
        .applicable(move || return configured),
    );

    let registry = env::var("TESTBED_REGISTRY").ok();
    let configured = registry.is_some();
    app = app.check(
        CheckSpec::new("network.registry", "Network", move || {
            let address: SocketAddr = registry.as_deref().unwrap_or_default().parse()?;
            TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
            return Ok(Outcome::ok(format!("{address} answers")));
        })
        .network()
        .applicable(move || return configured),
    );
    if let Ok(command) = env::var("TESTBED_FIX_COMMAND") {
        app = app.fix_command(command);
    }
    return Ok(with_broken_repair(app));
}
