# encore

[![release](https://img.shields.io/badge/release-v0.4.2-blue?logo=github&labelColor=30363d)](https://github.com/zigai/encore/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.97+-blue?logo=rust&logoColor=white&labelColor=30363d)](Cargo.toml)
[![license](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-green?labelColor=30363d)](#license)

A Rust companion library for Clap CLIs.

- **Entry point and parsing.** Wrap a Clap `Parser` or `Command` in `encore::run::App` for aligned help, stream-separated parsing, text or JSON errors, exit codes, signals, and terminal cleanup.
- **Terminal and system plumbing.** Render thin-rule tables, page long output through `$PAGER`, manage child process groups, resolve XDG paths, edit temporary files, and write files atomically.
- **Ready-made commands.** Drop in `doctor` diagnostics with `--fix` repairs, layered TOML/env/flag `config`, log viewing and rotation, shell completions, and CLI test checks.

## Installation

```sh
cargo add encore --git https://github.com/zigai/encore
```

Requires Rust 1.97 or newer. Enable optional modules with Cargo features (`completion`, `config`, `logs`, `log-writer`, `progress`, `testing`).

To populate `--version` with Git tag, commit, date, and dirty state, also add `encore-build`, call `encore_build::emit()` (or `emit_package()` in a multi-package repository) from `build.rs`, and pass `encore::version_info!()` to `App::version`:

```sh
cargo add --build encore-build --git https://github.com/zigai/encore
```

## Quick start

```rust
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use encore::run::{App, Failure};

#[derive(Debug, Parser)]
#[command(name = "example", about = "Check service health")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Print service status")]
    Status,
}

fn main() -> ExitCode {
    App::<Cli>::new()
        .version(encore::version_info!())
        .run(|cli, _context| -> Result<(), Failure> {
            match cli.command {
                Command::Status => println!("ok"),
            }
            Ok(())
        })
}
```

## Modules

| Module            | Provides                                                             |
| ----------------- | -------------------------------------------------------------------- |
| `encore::run`     | `App` runner with error reports, signals, broken pipes, and cleanup  |
| `encore::cli`     | Help wrapping, stream-separated parsing, exit codes, and JSON output |
| `encore::version` | `VersionInfo` and `version_info!()` for text or JSON `--version`     |
| `encore::doctor`  | `doctor` command with checks, `--fix` repairs, and text/JSON reports |
| `encore::table`   | Thin-rule console tables with wrapping, cards, and control escaping  |
| `encore::pager`   | Height-aware `$PAGER` paging with Unix job control                   |
| `encore::term`    | Color policy, terminal size, `CursorGuard`, escaping, and prompts    |
| `encore::xdg`     | XDG config, data, cache, state, and runtime paths with origins       |
| `encore::files`   | Atomic file replacement and `-` standard-stream helpers              |
| `encore::editor`  | Text editing in `$VISUAL` or `$EDITOR` via a private temporary file  |
| `encore::process` | Child process groups with grace timeouts and terminal handoff        |
| `encore::tty`     | Controlling-terminal (`/dev/tty`) streams (Unix only)                |

### Optional features

| Feature      | Module               | Provides                                                         |
| ------------ | -------------------- | ---------------------------------------------------------------- |
| `completion` | `encore::completion` | Shell completion scripts via `completion` or `--completion`      |
| `config`     | `encore::config`     | Layered TOML, environment, and flag config with redacted secrets |
| `logs`       | `encore::logs`       | `logs` command for log files or a systemd journal unit           |
| `log-writer` | `encore::log_writer` | Shared size-rotated JSON Lines log file with panic records       |
| `progress`   | `encore::progress`   | Delayed spinner and status line on standard error                |
| `testing`    | `encore::testing`    | CLI checks for command trees, flags, help, and error boundaries  |

## License

[Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT).
