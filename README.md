# bevel

Opinionated Clap CLI companion for help and error boundaries, signals, job-control paging, `doctor` reports, and thin-rule console tables.

## Installation

Add `bevel` from Git:

```sh
cargo add bevel --git https://github.com/zigai/bevel
```

## Modules

- `bevel::cli`: Command-tree normalization (`prepare`, `assert_command_tree`), stream-separated parsing (`parse`, `parse_from`), semantic exit codes, `JsonError`, and broken-pipe-safe JSON and NDJSON writers.
- `bevel::term`: `NO_COLOR`, `NOCOLOR`, and `TERM=dumb` detection, `TIOCGWINSZ` terminal sizing, `SIGPIPE` reset, `CursorGuard`, and `[y/N]` confirmation prompts.
- `bevel::pager`: TTY-aware and height-aware paging honoring `$PAGER` as-is (falling back to `less -FIRX` only when unset), with Unix foreground process-group handoff and silent `EPIPE` handling.
- `bevel::table`: Thin-rule console tables with a single `─` header separator, optional summary row, right-aligned numeric columns, empty-state notices, and secondary-column truncation.
- `bevel::doctor`: Structured diagnostic reports with `install.path` copy detection, 16-color TTY status rendering, hanging-indent wrapping, home abbreviation, secret separation, and 2-space indented JSON output.

## Usage

```rust
use bevel::cli::{ParseOutcome, parse};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "example", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Status,
}

fn main() -> std::process::ExitCode {
    bevel::term::reset_sigpipe();

    let cli = match parse::<Cli>() {
        ParseOutcome::Parsed(cli) => cli,
        ParseOutcome::Exit(output) => {
            return std::process::ExitCode::from(output.emit() as u8);
        }
    };

    let _ = cli;
    return std::process::ExitCode::SUCCESS;
}
```

## Development

Install the required Rust components and fetch dependencies:

```sh
just setup
```

Run tests and checks:

```sh
cargo test
cargo check --all-targets
```
