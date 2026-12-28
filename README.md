# encore

[![docs.rs](https://img.shields.io/docsrs/encore-cli?label=docs.rs&logo=docsdotrs&labelColor=30363d)](https://docs.rs/encore-cli)
[![crates.io](https://img.shields.io/crates/v/encore-cli?label=crates.io&color=blue&logo=rust&labelColor=30363d)](https://crates.io/crates/encore-cli)
[![Rust](https://img.shields.io/badge/Rust-1.97+-blue?logo=rust&logoColor=white&labelColor=30363d)](Cargo.toml)
[![license](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-green?labelColor=30363d)](#license)

A Rust companion library for Clap CLIs.

- **Entry point and parsing.** Wrap a Clap `Parser` or `Command` in `encore_cli::run::App` for aligned help, text or JSON errors, exit codes, signals, and terminal cleanup.
- **Terminal and system plumbing.** Thin-rule tables, `$PAGER` paging, child process groups, XDG paths, temp-file editing, and atomic writes.
- **Ready-made commands.** Drop in `doctor`, layered `config`, `logs`, and shell completions.

## Installation

```sh
cargo add encore-cli
```

Requires Rust 1.97 or newer.

## Quick start

```rust
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use encore_cli::run::{App, Failure};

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
        .version(encore_cli::version_info!())
        .run(|cli, _context| -> Result<(), Failure> {
            match cli.command {
                Command::Status => println!("ok"),
            }
            Ok(())
        })
}
```

## Modules

| Module                | Provides                                                             |
| --------------------- | -------------------------------------------------------------------- |
| `encore_cli::run`     | `App` runner with error reports, signals, broken pipes, and cleanup  |
| `encore_cli::cli`     | Help wrapping, stream-separated parsing, exit codes, and JSON output |
| `encore_cli::version` | `VersionInfo` and `version_info!()` for text or JSON `--version`     |
| `encore_cli::doctor`  | `doctor` command with checks, `--fix` repairs, and text/JSON reports |
| `encore_cli::table`   | Thin-rule console tables with wrapping, cards, and control escaping  |
| `encore_cli::pager`   | Height-aware `$PAGER` paging with Unix job control                   |
| `encore_cli::term`    | Color policy, terminal size, `CursorGuard`, escaping, and prompts    |
| `encore_cli::xdg`     | XDG config, data, cache, state, and runtime paths with origins       |
| `encore_cli::files`   | Atomic file replacement and `-` standard-stream helpers              |
| `encore_cli::editor`  | Text editing in `$VISUAL` or `$EDITOR` via a private temporary file  |
| `encore_cli::process` | Child process groups with grace timeouts and terminal handoff        |
| `encore_cli::tty`     | Controlling-terminal (`/dev/tty`) streams (Unix only)                |

### Optional features

| Feature      | Module                   | Provides                                                         |
| ------------ | ------------------------ | ---------------------------------------------------------------- |
| `completion` | `encore_cli::completion` | Shell completion scripts via `completion` or `--completion`      |
| `config`     | `encore_cli::config`     | Layered TOML, environment, and flag config with redacted secrets |
| `logs`       | `encore_cli::logs`       | `logs` command for log files or a systemd journal unit           |
| `log-writer` | `encore_cli::log_writer` | Shared size-rotated JSON Lines log file with panic records       |
| `progress`   | `encore_cli::progress`   | Delayed spinner and status line on standard error                |
| `testing`    | `encore_cli::testing`    | CLI checks for command trees, flags, help, and error boundaries  |

## License

[Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT).
