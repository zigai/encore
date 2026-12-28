//! Integration tests for `encore_cli::xdg`.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside test functions fail the test"
)]

use std::path::Path;

use encore_cli::xdg::{AppDir, DirSource, Dirs, DirsError, Platform};

const PLATFORMS: [Platform; 3] = [Platform::Unix, Platform::MacOs, Platform::Windows];

// A path is only absolute on Windows with a drive.
fn absolute(path: &str) -> String {
    let drive = if cfg!(windows) && path.starts_with('/') {
        "C:"
    } else {
        ""
    };
    return format!("{drive}{path}");
}

fn dirs(platform: Platform, vars: &[(&str, &str)]) -> Dirs {
    return Dirs::from_env("demo", platform, |key| {
        return vars
            .iter()
            .find(|(name, _)| return *name == key)
            .map(|(_, value)| return absolute(value));
    })
    .unwrap();
}

fn from_variable(path: &str, variable: &'static str) -> AppDir {
    return AppDir {
        path: absolute(path).into(),
        source: DirSource::Env(variable),
    };
}

fn by_default(path: &str) -> AppDir {
    return AppDir {
        path: absolute(path).into(),
        source: DirSource::Default,
    };
}

#[test]
fn relative_and_empty_xdg_values_are_ignored() {
    for value in ["", "relative/base", "./base", "../base", " /padded"] {
        let resolved = dirs(
            Platform::Unix,
            &[
                ("HOME", "/home/user"),
                ("XDG_CONFIG_HOME", value),
                ("XDG_DATA_HOME", value),
                ("XDG_CACHE_HOME", value),
                ("XDG_STATE_HOME", value),
                ("XDG_RUNTIME_DIR", value),
            ],
        );

        assert_eq!(
            resolved.config(),
            Ok(by_default("/home/user/.config/demo")),
            "{value:?}"
        );
        assert_eq!(
            resolved.data(),
            Ok(by_default("/home/user/.local/share/demo")),
            "{value:?}"
        );
        assert_eq!(
            resolved.cache(),
            Ok(by_default("/home/user/.cache/demo")),
            "{value:?}"
        );
        assert_eq!(
            resolved.state(),
            Ok(by_default("/home/user/.local/state/demo")),
            "{value:?}"
        );
        assert_eq!(resolved.runtime(), None, "{value:?}");
    }
}

#[test]
fn absolute_xdg_values_win_on_every_platform_and_name_their_variable() {
    for platform in PLATFORMS {
        let resolved = dirs(
            platform,
            &[
                ("HOME", "/home/user"),
                ("USERPROFILE", "/users/user"),
                ("APPDATA", "/roaming"),
                ("LOCALAPPDATA", "/local"),
                ("XDG_CONFIG_HOME", "/xdg/config "),
                ("XDG_DATA_HOME", "/xdg/data"),
                ("XDG_CACHE_HOME", "/xdg/cache"),
                ("XDG_STATE_HOME", "/xdg/state"),
                ("XDG_RUNTIME_DIR", "/xdg/run"),
            ],
        );

        assert_eq!(
            resolved.config(),
            Ok(from_variable("/xdg/config /demo", "XDG_CONFIG_HOME")),
            "{platform:?}"
        );
        assert_eq!(
            resolved.data(),
            Ok(from_variable("/xdg/data/demo", "XDG_DATA_HOME")),
            "{platform:?}"
        );
        assert_eq!(
            resolved.cache(),
            Ok(from_variable("/xdg/cache/demo", "XDG_CACHE_HOME")),
            "{platform:?}"
        );
        assert_eq!(
            resolved.state(),
            Ok(from_variable("/xdg/state/demo", "XDG_STATE_HOME")),
            "{platform:?}"
        );
        assert_eq!(
            resolved.runtime(),
            Some(from_variable("/xdg/run/demo", "XDG_RUNTIME_DIR")),
            "{platform:?}"
        );
    }

    assert_eq!(
        DirSource::Env("XDG_CONFIG_HOME").to_string(),
        "XDG_CONFIG_HOME"
    );
    assert_eq!(DirSource::Default.to_string(), "default");
}

#[test]
fn default_paths_follow_the_platform() {
    let vars = [
        ("HOME", "/home/user"),
        ("USERPROFILE", "/users/user"),
        ("APPDATA", "/roaming"),
        ("LOCALAPPDATA", "/local"),
    ];
    let relative_windows_vars = [
        ("HOME", "/home/user"),
        ("USERPROFILE", "/users/user"),
        ("APPDATA", "roaming"),
        ("LOCALAPPDATA", ""),
    ];
    let cases = [
        (
            "unix",
            dirs(Platform::Unix, &vars),
            [
                by_default("/home/user/.config/demo"),
                by_default("/home/user/.local/share/demo"),
                by_default("/home/user/.cache/demo"),
                by_default("/home/user/.local/state/demo"),
            ],
        ),
        (
            "macos",
            dirs(Platform::MacOs, &vars),
            [
                by_default("/home/user/.config/demo"),
                by_default("/home/user/.local/share/demo"),
                by_default("/home/user/Library/Caches/demo"),
                by_default("/home/user/.local/state/demo"),
            ],
        ),
        (
            "windows",
            dirs(Platform::Windows, &vars),
            [
                from_variable("/roaming/demo", "APPDATA"),
                from_variable("/local/demo", "LOCALAPPDATA"),
                from_variable("/local/demo/Cache", "LOCALAPPDATA"),
                from_variable("/local/demo/State", "LOCALAPPDATA"),
            ],
        ),
        (
            "windows without application data variables",
            dirs(Platform::Windows, &relative_windows_vars),
            [
                by_default("/users/user/.config/demo"),
                by_default("/users/user/.local/share/demo"),
                by_default("/users/user/.cache/demo"),
                by_default("/users/user/.local/state/demo"),
            ],
        ),
    ];

    for (name, resolved, expected) in cases {
        let actual = [
            resolved.config(),
            resolved.data(),
            resolved.cache(),
            resolved.state(),
        ];

        assert_eq!(actual, expected.map(Ok), "{name}");
        assert_eq!(resolved.runtime(), None, "{name}");
    }
}

#[test]
fn home_is_required_only_for_default_paths() {
    for platform in PLATFORMS {
        for home in [None, Some(""), Some("relative/home")] {
            let mut vars = Vec::new();

            if let Some(home) = home {
                vars.extend([("HOME", home), ("USERPROFILE", home)]);
            }

            let without_overrides = dirs(platform, &vars);
            for result in [
                without_overrides.config(),
                without_overrides.data(),
                without_overrides.cache(),
                without_overrides.state(),
            ] {
                assert_eq!(result, Err(DirsError::HomeNotSet), "{platform:?} {home:?}");
            }

            vars.extend([
                ("XDG_CONFIG_HOME", "/xdg/config"),
                ("XDG_DATA_HOME", "/xdg/data"),
                ("XDG_CACHE_HOME", "/xdg/cache"),
                ("XDG_STATE_HOME", "/xdg/state"),
            ]);
            let with_overrides = dirs(platform, &vars);

            for result in [
                with_overrides.config(),
                with_overrides.data(),
                with_overrides.cache(),
                with_overrides.state(),
            ] {
                assert!(result.is_ok(), "{platform:?} {home:?}: {result:?}");
            }
        }
    }
}

#[test]
fn app_name_must_be_a_single_path_component() {
    let no_env = |_: &str| return None::<&str>;

    for app in [
        "",
        ".",
        "..",
        "../other",
        "/absolute",
        "nested/demo",
        "nested\\demo",
        "demo/",
    ] {
        assert_eq!(
            Dirs::from_env(app, Platform::Unix, no_env),
            Err(DirsError::InvalidAppName(app.to_owned())),
            "{app:?}"
        );
    }

    for app in [".demo", "..demo", "demo app"] {
        let resolved =
            Dirs::from_env(app, Platform::Unix, |_| return Some(absolute("/base"))).unwrap();
        assert_eq!(
            resolved.config().unwrap().path,
            Path::new(&absolute("/base")).join(app),
            "{app:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_base_paths_are_kept() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let base = OsStr::from_bytes(b"/base/\xff");
    let resolved = Dirs::from_env("demo", Platform::Unix, |key| {
        return (key == "HOME" || key == "XDG_CONFIG_HOME").then_some(base);
    })
    .unwrap();

    assert_eq!(
        resolved.config().unwrap().path,
        Path::new(base).join("demo")
    );
    assert_eq!(
        resolved.data().unwrap().path,
        Path::new(base).join(".local/share/demo")
    );
}
