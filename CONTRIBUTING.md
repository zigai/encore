# Development

## Environment

Install Rust with [rustup](https://rustup.rs/). This repository uses Rust 2024,
declares Rust 1.85.0 as its minimum supported Rust version (MSRV), and uses
`stable` for normal development.

[`just`](https://github.com/casey/just) is the documented command runner. Cargo commands remain
available directly when `just` is not installed.

## Initial setup

```sh
just setup
```

This installs `rustfmt` and Clippy and fetches Cargo dependencies. The complete quality gate (`just check`)
uses cargo-statement-spacing, cargo-nextest, cargo-llvm-cov, cargo-deny, and cargo-hack.

## Quality checks

Run the quality gate:

```sh
just check
```

It verifies compilation across all targets and features, statement spacing, Clippy with warnings denied, and Nextest suites.
It also checks documentation examples, feature combinations, rustdoc output, and dependency security and license policy.

### Formatting

```sh
just format
```

### Clippy

```sh
just lint
```

Lint suppressions should be narrow and include a reason. Prefer fixing the design or configuring a
specific lint over broad crate-level allowances.

### Testing

```sh
just test
just doctest
```

Unit and integration tests run with `cargo-nextest`. Documentation tests are run separately with
`cargo test --doc` via `just doctest` (and as part of `just check`).

The generated test workflow, when selected, runs on Linux, macOS, and Windows and separately verifies
the declared MSRV.

### Feature combinations

```sh
just features
```

The cargo-hack recipe checks default, no-default, individual, and shallow feature combinations. Keep
features additive; expand the matrix deliberately when integrations interact.

### Coverage

```sh
just coverage
```

### Dependency policy

```sh
just deny
```

Update `deny.toml` deliberately when introducing a new license, registry, Git dependency, or an
unavoidable duplicate dependency version.

## Lockfile policy

This is a library-only crate, so `Cargo.lock` is ignored. CI resolves dependencies from the declared
version requirements.
