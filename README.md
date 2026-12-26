# encore

[![release](https://img.shields.io/badge/release-v0.4.2-blue?logo=github&labelColor=30363d)](https://github.com/zigai/encore/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.85.0+-blue?logo=rust&logoColor=white&labelColor=30363d)](Cargo.toml)

A Rust companion library for Clap CLIs.

- **Entry point and parsing.** Wrap a Clap `Parser` or `Command` in `encore::run::App` for stream-separated parsing, aligned help, text or JSON errors, exit codes, signal handling, and terminal cleanup.
- **Terminal and system plumbing.** Render thin-rule tables, page long output through `$PAGER`, manage child process groups, resolve XDG paths, edit temporary files, and write files atomically.
- **Ready-made commands.** Drop in `doctor` diagnostics with `--fix` repairs, layered TOML/env/flag `config`, log viewing and rotation, and shell completion scripts.

## Installation

```sh
cargo add encore --git https://github.com/zigai/encore
```

Requires Rust 1.85.0 or newer. Enable optional modules with Cargo features (`completion`, `config`, `logs`, `log-writer`, `progress`, `testing`).

### Build metadata

To include the Git tag or package version, commit hash, commit date, and dirty state in `--version`, add `encore-build`:

```sh
cargo add --build encore-build --git https://github.com/zigai/encore
```

Call `encore_build::emit()` from `build.rs` (or `encore_build::emit_package()` in a multi-package repository), then pass `encore::version_info!()` to `App::version` or `PrepareOptions::version`.

## Examples

### Run a CLI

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

### Render a table and page long output

```rust
use std::io::{self, IsTerminal};

use encore::pager::{PagerOptions, page_if_needed};
use encore::table::{Column, Table, TableOptions, stdout_width};
use encore::term::color_enabled;

let table = Table::new(vec![
    Column::left("name"),
    Column::left("region"),
    Column::right("instances"),
])
.row(["api", "us-east-1", "4"])
.row(["worker", "eu-west-1", "8"])
.summary(["TOTAL", "", "12"]);

let rendered = table.render_with(
    TableOptions::new()
        .max_width(stdout_width())
        .color(color_enabled(io::stdout().is_terminal())),
);
page_if_needed(&rendered, PagerOptions::new())?;
```

```text
name    region     instances
────────────────────────────
api     us-east-1          4
worker  eu-west-1          8
────────────────────────────
TOTAL                     12
```

## Modules

| Module            | Purpose                                                                                                                                           |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `encore::run`     | `App` entry point for parsing, `Failure` text or JSON reports, signals, broken-pipe policy, panics, and terminal cleanup.                         |
| `encore::cli`     | Command-tree validation, aligned and wrapped help, stream-separated parsing, exit codes, `JsonError`, and broken-pipe-safe JSON/NDJSON writers.   |
| `encore::version` | `VersionInfo` and `version_info!()` for `--version` output as text or JSON.                                                                       |
| `encore::doctor`  | `doctor` command with registered checks, `--fix` repairs, built-in probes (binaries, directories, sockets, config files), and reports.            |
| `encore::table`   | Thin-rule console tables with alignment, summary rows, truncation or wrapping, narrow-terminal fallback, and control-character escaping.          |
| `encore::pager`   | TTY- and height-aware paging honoring `$PAGER` (`less -FIRX` when unset), Unix foreground process-group handoff, and silent `EPIPE`.              |
| `encore::term`    | `NO_COLOR`, `NOCOLOR`, `TERM=dumb`, and `CLICOLOR_FORCE` detection, terminal size, `SIGPIPE` reset, `CursorGuard`, escaping, and `[y/N]` prompts. |
| `encore::xdg`     | XDG config, data, cache, state, and runtime paths with the origin of each path.                                                                   |
| `encore::files`   | Atomic file replacement and `-` handling for standard input and output.                                                                           |
| `encore::editor`  | Text editing in `$VISUAL` or `$EDITOR` through a private temporary file.                                                                          |
| `encore::process` | Child process groups that end with their descendants using grace timeouts and terminal handoff.                                                   |
| `encore::tty`     | Controlling-terminal (`/dev/tty`) streams for interactive interfaces when stdio is redirected (Unix only).                                        |

### Optional features

| Feature      | Module               | Purpose                                                                                                                 |
| ------------ | -------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `completion` | `encore::completion` | Shell completion scripts for bash, zsh, fish, PowerShell, and Elvish via a `completion` command or `--completion` flag. |
| `config`     | `encore::config`     | Layered TOML, environment, and flag settings with value origins, redacted secrets, and a `config` command.              |
| `logs`       | `encore::logs`       | `logs` command that filters, follows, locates, and clears log files or a systemd journal unit.                          |
| `log-writer` | `encore::log_writer` | Size-rotated JSON Lines log file shared across threads and processes, with panic records.                               |
| `progress`   | `encore::progress`   | Delayed spinner and status line on standard error.                                                                      |
| `testing`    | `encore::testing`    | CLI checks for command trees, flags, help output, and error boundaries.                                                 |
