# encore

Opinionated Clap CLI companion for help and error boundaries, signals, job-control paging, `doctor` reports, and thin-rule console tables.

## Installation

Add `encore` from Git:

```sh
cargo add encore --git https://github.com/zigai/encore
```

To record the version, commit, and date in `--version`, also add `encore-build`, call `encore_build::emit()` from `build.rs`, and pass `encore::version_info!()` to `PrepareOptions::version`:

```sh
cargo add --build encore-build --git https://github.com/zigai/encore
```

## Modules

- `encore::cli`: Command-tree normalization (`prepare`, `assert_command_tree`), aligned and wrapped help, stream-separated parsing (`parse`, `parse_from`), semantic exit codes, `JsonError`, and broken-pipe-safe JSON and NDJSON writers.
- `encore::run`: Entry point (`App`) that parses, runs a handler, reports its `Failure` as text or JSON, and handles signals, broken pipes, panics, and terminal cleanup.
- `encore::completion`: Completion scripts for bash, zsh, and fish, or chosen shells including PowerShell and Elvish, through a `completion` command or a `--completion` flag. Needs the `completion` feature.
- `encore::term`: `NO_COLOR`, `NOCOLOR`, `TERM=dumb`, and `CLICOLOR_FORCE` detection, `TIOCGWINSZ` terminal sizing, `SIGPIPE` reset, `CursorGuard`, control character escaping, and `[y/N]` confirmation prompts.
- `encore::pager`: TTY-aware and height-aware paging honoring `$PAGER` as-is (falling back to `less -FIRX` only when unset), with Unix foreground process-group handoff and silent `EPIPE` handling.
- `encore::table`: Thin-rule console tables with a single `─` header separator, optional summary row, right-aligned numeric columns, empty-state notices, truncating or wrapping columns with a shrink order, a narrow-terminal fallback, and escaped control characters in cells.
- `encore::config`: Settings from TOML files, environment variables, and flags, with the origin of each value and hidden secrets, and a `config` command to show and change them. Needs the `config` feature.
- `encore::doctor`: A `doctor` command that runs registered checks and repairs, with built-in checks for binaries, directories, sockets and config files, and text or JSON reports.
- `encore::version`: `VersionInfo` and `version_info!()` for `--version` as text or JSON.
- `encore::xdg`: Config, data, cache, state, and runtime directories, with the source of each path.
- `encore::files`: Atomic file replacement, and `-` for standard input and output.
- `encore::editor`: Text editing in `$VISUAL` or `$EDITOR` through a private temporary file.
- `encore::process`: Child process groups that end together, with timeouts and terminal hand-over.
- `encore::tty`: Terminal streams for an interface while standard input or output is redirected. Unix only.
- `encore::logs`: A `logs` command that filters, follows, locates, and clears log files or shows a journald unit. Needs the `logs` feature.
- `encore::log_writer`: A size-rotated log file shared by threads and processes, with panic records. Needs the `log-writer` feature.
- `encore::progress`: Delayed spinner and status line on standard error. Needs the `progress` feature.
- `encore::testing`: Contract checks for a CLI's commands, flags, help, and errors. Needs the `testing` feature.

## Usage

```rust
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use encore::run::{App, Failure};

#[derive(Debug, Parser)]
#[command(name = "example")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Status,
}

fn main() -> ExitCode {
    return App::<Cli>::new()
        .version(encore::version_info!())
        .run(|cli, _context| -> Result<(), Failure> {
            match cli.command {
                Command::Status => println!("ok"),
            }
            return Ok(());
        });
}
```

## Development

Install the required Rust components and fetch dependencies:

```sh
just setup
```

Run tests and checks:

```sh
cargo test --workspace
cargo check --workspace --all-targets
```
