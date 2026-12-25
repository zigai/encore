//! Real `cargo build` runs of throwaway packages whose build script calls `emit()`.

#![expect(
    clippy::expect_used,
    reason = "the harness helpers fail the test by panicking"
)]

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;

const PACKAGE_VERSION: &str = "0.4.0";
const UNSET: &str = "-";

struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("sandbox");
        let sandbox = Self { root };
        fs::create_dir_all(sandbox.path("home")).expect("home");
        fs::write(
            sandbox.path("gitconfig"),
            "[user]\n\tname = Tester\n\temail = tester@example.com\n[init]\n\tdefaultBranch = main\n",
        )
        .expect("gitconfig");

        return sandbox;
    }

    fn path(&self, relative: &str) -> PathBuf {
        return self.root.path().join(relative);
    }

    fn command(&self, program: &str, directory: &Path) -> Command {
        let real_home = PathBuf::from(env::var_os("HOME").expect("HOME"));
        let cargo_home = env::var_os("CARGO_HOME")
            .map_or_else(|| return real_home.join(".cargo"), PathBuf::from);
        let rustup_home = env::var_os("RUSTUP_HOME")
            .map_or_else(|| return real_home.join(".rustup"), PathBuf::from);

        let mut command = Command::new(program);
        command.current_dir(directory);

        for (name, _) in env::vars_os() {
            let text = name.to_string_lossy();
            if ["CARGO_", "GIT_", "ENCORE_BUILD_", "RUSTFLAGS"]
                .iter()
                .any(|prefix| return text.starts_with(prefix))
            {
                command.env_remove(&name);
            }
        }

        command
            .env("CARGO_HOME", cargo_home)
            .env("RUSTUP_HOME", rustup_home)
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("home/.config"))
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"))
            .env("GIT_CONFIG_SYSTEM", self.path("gitconfig"))
            // The sandbox sits inside this repository's target directory.
            .env("GIT_CEILING_DIRECTORIES", self.root.path());
        return command;
    }

    fn git(&self, directory: &Path, args: &[&str]) -> String {
        let output = self
            .command("git", directory)
            .env("GIT_COMMITTER_DATE", "2020-03-04T12:00:00+00:00")
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return String::from_utf8(output.stdout)
            .expect("git output")
            .trim()
            .to_owned();
    }

    fn head(&self, directory: &Path) -> String {
        return self.git(directory, &["rev-parse", "--short", "HEAD"]);
    }

    fn commit_all(&self, directory: &Path) {
        self.git(directory, &["add", "--all"]);
        self.git(directory, &["commit", "--quiet", "--message", "change"]);
    }

    fn package(&self, directory: &str, name: &str) -> Package<'_> {
        let path = self.path(directory);
        let runs = self.path(&format!("{name}.runs"));
        fs::create_dir_all(path.join("src")).expect("package directory");
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{PACKAGE_VERSION}\"\nedition = \"2024\"\n\n\
                 [build-dependencies]\nencore-build = {{ path = '{}' }}\n\n[workspace]\n",
                env!("CARGO_MANIFEST_DIR")
            ),
        )
        .expect("Cargo.toml");
        fs::write(
            path.join("build.rs"),
            format!(
                "use std::fs::OpenOptions;\nuse std::io::Write;\n\nfn main() {{\n    \
                 encore_build::emit();\n    \
                 let mut runs = OpenOptions::new().create(true).append(true).open(r\"{}\").unwrap();\n    \
                 runs.write_all(b\".\").unwrap();\n}}\n",
                runs.display()
            ),
        )
        .expect("build.rs");
        let prints: String = ["VERSION", "COMMIT", "DATE", "DIRTY"]
            .iter()
            .map(|field| {
                return format!(
                    "    println!(\"{{}}\", option_env!(\"ENCORE_BUILD_{field}\").unwrap_or(\"{UNSET}\"));\n"
                );
            })
            .collect();
        fs::write(
            path.join("src/main.rs"),
            format!("fn main() {{\n{prints}}}\n"),
        )
        .expect("main");

        return Package {
            sandbox: self,
            path,
            name: name.to_owned(),
            runs,
        };
    }
}

impl<'sandbox> Sandbox {
    /// Like [`Sandbox::package`], with a build script that calls `emit_package()`.
    fn part(&'sandbox self, directory: &str, name: &str) -> Package<'sandbox> {
        let package = self.package(directory, name);
        let script = package.path.join("build.rs");
        let text = fs::read_to_string(&script).expect("build.rs");
        assert!(text.contains("encore_build::emit();"));
        fs::write(
            script,
            text.replace("encore_build::emit();", "encore_build::emit_package();"),
        )
        .expect("build.rs");

        return package;
    }
}

struct Package<'sandbox> {
    sandbox: &'sandbox Sandbox,
    path: PathBuf,
    name: String,
    runs: PathBuf,
}

impl Package<'_> {
    /// Builds and runs the package, returning version, commit, date, and dirty.
    fn build(&self) -> Vec<String> {
        return self.build_with(&[]);
    }

    fn build_with(&self, variables: &[(&str, &str)]) -> Vec<String> {
        // Shared between cases, and apart from the outer build so its lock is not held.
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("emit-target");
        let output = self
            .sandbox
            .command(env!("CARGO"), &self.path)
            .args(["build", "--offline", "--quiet"])
            .env("CARGO_TARGET_DIR", &target)
            .envs(variables.iter().copied())
            .output()
            .expect("cargo");
        assert!(
            output.status.success(),
            "cargo build: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let binary = target.join("debug").join(&self.name);
        let printed = Command::new(binary).output().expect("built binary");
        return String::from_utf8(printed.stdout)
            .expect("binary output")
            .lines()
            .map(str::to_owned)
            .collect();
    }

    fn script_runs(&self) -> usize {
        return fs::read(&self.runs).expect("run log").len();
    }
}

/// Moves a changed file's time ahead so Cargo notices it even with coarse timestamps.
fn mark_changed(path: &Path) {
    set_modified(path, SystemTime::now() + Duration::from_secs(10));
}

fn set_modified(path: &Path, time: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .and_then(|file| return file.set_modified(time))
        .expect("set modification time");
}

#[test]
fn reports_tag_commit_and_date_of_a_clean_tagged_commit() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("repo", "clean-tag");
    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);
    sandbox.git(&package.path, &["tag", "v1.2.3"]);

    // Cargo run from a Git hook inherits `GIT_DIR`.
    let elsewhere = sandbox.path("elsewhere");
    let values = package.build_with(&[("GIT_DIR", elsewhere.to_str().expect("path"))]);

    let commit = sandbox.head(&package.path);
    assert_eq!(values, ["1.2.3", commit.as_str(), "2020-03-04", "false"]);
}

#[test]
fn follows_edits_and_reverts_of_tracked_files() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("repo");
    let package = sandbox.package("repo/app", "edited-file");
    let notes = repository.join("notes.txt");
    fs::write(&notes, "original\n").expect("notes");

    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.commit_all(&repository);
    assert_eq!(package.build()[3], "false");

    fs::write(&notes, "edited\n").expect("edit");
    mark_changed(&notes);
    assert_eq!(package.build()[3], "true");

    fs::write(&notes, "original\n").expect("revert");
    mark_changed(&notes);
    assert_eq!(package.build()[3], "false");
}

#[test]
fn follows_a_commit_that_changes_no_files() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("repo", "empty-commit");
    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);
    let first = sandbox.head(&package.path);
    assert_eq!(package.build()[1], first);

    sandbox.git(
        &package.path,
        &["commit", "--quiet", "--allow-empty", "--message", "empty"],
    );
    mark_changed(&package.path.join(".git/refs/heads/main"));
    let second = sandbox.head(&package.path);

    assert_ne!(first, second);
    assert_eq!(package.build()[1], second);
}

#[test]
fn does_not_rerun_when_nothing_changed() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("repo", "unchanged");
    let touched = package.path.join("touched.txt");
    let deleted = package.path.join("deleted.txt");

    fs::write(&touched, "same\n").expect("touched");

    fs::write(&deleted, "gone\n").expect("deleted");

    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);

    // A stale time makes a plain `git status` rewrite the index.
    set_modified(&touched, SystemTime::now() - Duration::from_secs(3600));

    fs::remove_file(&deleted).expect("delete");

    package.build();
    package.build();

    assert_eq!(package.script_runs(), 1);
}

#[test]
fn ignores_tags_that_do_not_name_a_version() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("repo", "foreign-tag");
    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);
    sandbox.git(&package.path, &["tag", "other/v9.9.9"]);

    assert_eq!(package.build()[0], PACKAGE_VERSION);
}

#[test]
fn ignores_a_repository_that_does_not_track_the_package() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("dotfiles");
    let package = sandbox.package("dotfiles/registry/unpacked", "untracked");

    fs::write(repository.join("profile"), "export EDITOR=vi\n").expect("profile");
    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.git(&repository, &["add", "profile"]);
    sandbox.git(&repository, &["commit", "--quiet", "--message", "profile"]);
    sandbox.git(&repository, &["tag", "v7.0.0"]);

    assert_eq!(package.build(), [PACKAGE_VERSION, UNSET, UNSET, UNSET]);
}

#[test]
fn builds_without_a_repository_or_commit() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("plain", "no-repository");

    assert_eq!(package.build(), [PACKAGE_VERSION, UNSET, UNSET, UNSET]);
    package.build();
    assert_eq!(package.script_runs(), 1);

    let unborn = sandbox.package("unborn", "no-commits");
    sandbox.git(&unborn.path, &["init", "--quiet"]);
    sandbox.git(&unborn.path, &["add", "--all"]);

    assert_eq!(unborn.build(), [PACKAGE_VERSION, UNSET, UNSET, UNSET]);
}

#[test]
fn prefers_non_empty_single_line_override_variables() {
    let sandbox = Sandbox::new();
    let package = sandbox.package("repo", "overrides");
    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);
    let commit = sandbox.head(&package.path);
    let detected = [PACKAGE_VERSION, commit.as_str(), "2020-03-04", "false"];
    assert_eq!(package.build(), detected);

    let overridden = package.build_with(&[
        ("ENCORE_BUILD_VERSION", "5.6.7"),
        ("ENCORE_BUILD_COMMIT", "feedface"),
        ("ENCORE_BUILD_DATE", "1999-12-31"),
        ("ENCORE_BUILD_DIRTY", "true"),
    ]);
    assert_eq!(overridden, ["5.6.7", "feedface", "1999-12-31", "true"]);

    let ignored = package.build_with(&[
        ("ENCORE_BUILD_VERSION", ""),
        ("ENCORE_BUILD_COMMIT", "two\nlines"),
    ]);
    assert_eq!(ignored, detected);
}

#[test]
fn tracks_the_commit_of_a_linked_worktree() {
    let sandbox = Sandbox::new();
    let main = sandbox.package("main", "worktree");
    sandbox.git(&main.path, &["init", "--quiet"]);
    sandbox.commit_all(&main.path);
    sandbox.git(&main.path, &["tag", "v2.0.0"]);
    sandbox.git(
        &main.path,
        &["worktree", "add", "--quiet", "-b", "side", "../linked"],
    );
    let linked = Package {
        sandbox: &sandbox,
        path: sandbox.path("linked"),
        name: main.name.clone(),
        runs: main.runs.clone(),
    };

    let commit = sandbox.head(&linked.path);
    let expected = ["2.0.0", commit.as_str(), "2020-03-04", "false"];
    assert_eq!(linked.build(), expected);
    linked.build();
    assert_eq!(linked.script_runs(), 1);

    sandbox.git(
        &linked.path,
        &["commit", "--quiet", "--allow-empty", "--message", "empty"],
    );

    mark_changed(&main.path.join(".git/refs/heads/side"));

    assert_eq!(linked.build()[1], sandbox.head(&linked.path));
}

#[test]
fn a_package_is_described_by_the_last_commit_that_touched_it() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("repo");
    let package = sandbox.part("repo/app", "part-commit");
    let outside = repository.join("outside.txt");
    fs::write(&outside, "original\n").expect("outside");

    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.commit_all(&repository);
    sandbox.git(&repository, &["tag", "v9.0.0"]);
    let touched = sandbox.head(&repository);
    let expected = [PACKAGE_VERSION, touched.as_str(), "2020-03-04", "false"];
    assert_eq!(package.build(), expected);

    // An edit elsewhere does not even rerun the script.
    fs::write(&outside, "edited\n").expect("edit");
    mark_changed(&outside);
    assert_eq!(package.build(), expected);
    assert_eq!(package.script_runs(), 1);

    // Building wrote a lockfile into the package, which must stay out of the commit.
    sandbox.git(&repository, &["add", "outside.txt"]);
    sandbox.git(&repository, &["commit", "--quiet", "--message", "outside"]);
    mark_changed(&repository.join(".git/refs/heads/main"));
    assert_ne!(sandbox.head(&repository), touched);
    assert_eq!(package.build(), expected);

    fs::write(&outside, "edited again\n").expect("edit");

    mark_changed(&repository.join(".git/index"));
    assert_eq!(package.build(), expected);

    let source = package.path.join("src/main.rs");
    let text = fs::read_to_string(&source).expect("main");
    fs::write(&source, format!("{text}// edited\n")).expect("edit");
    mark_changed(&source);
    assert_eq!(package.build()[3], "true");

    sandbox.commit_all(&repository);
    mark_changed(&repository.join(".git/refs/heads/main"));
    let second = sandbox.head(&repository);
    assert_eq!(
        package.build(),
        [PACKAGE_VERSION, second.as_str(), "2020-03-04", "false"]
    );
}

#[test]
fn a_package_without_a_commit_has_only_its_version() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("repo");
    fs::create_dir_all(&repository).expect("repository");
    fs::write(repository.join("outside.txt"), "one\n").expect("outside");
    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.commit_all(&repository);
    let package = sandbox.part("repo/app", "part-unborn");
    sandbox.git(&repository, &["add", "--all"]);

    assert_eq!(package.build(), [PACKAGE_VERSION, UNSET, UNSET, UNSET]);

    sandbox.commit_all(&repository);
    mark_changed(&repository.join(".git/refs/heads/main"));
    assert_eq!(package.build()[1], sandbox.head(&repository));
}

#[test]
fn a_package_at_the_repository_root_covers_every_file() {
    let sandbox = Sandbox::new();
    let package = sandbox.part("repo", "part-root");
    let notes = package.path.join("docs/notes.txt");
    fs::create_dir_all(package.path.join("docs")).expect("docs");

    fs::write(&notes, "original\n").expect("notes");

    sandbox.git(&package.path, &["init", "--quiet"]);
    sandbox.commit_all(&package.path);
    let commit = sandbox.head(&package.path);
    assert_eq!(
        package.build(),
        [PACKAGE_VERSION, commit.as_str(), "2020-03-04", "false"]
    );

    fs::write(&notes, "edited\n").expect("edit");
    mark_changed(&notes);
    assert_eq!(package.build()[3], "true");
}

#[test]
fn a_file_renamed_out_of_a_package_changes_it() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("repo");
    let package = sandbox.part("repo/app", "part-rename");
    fs::write(package.path.join("data.txt"), "data\n").expect("data");

    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.commit_all(&repository);
    assert_eq!(package.build()[3], "false");

    sandbox.git(&repository, &["mv", "app/data.txt", "data.txt"]);
    mark_changed(&repository.join(".git/index"));
    assert_eq!(package.build()[3], "true");

    sandbox.git(&repository, &["commit", "--quiet", "--message", "move"]);
    mark_changed(&repository.join(".git/refs/heads/main"));
    let moved = sandbox.head(&repository);
    assert_eq!(
        package.build(),
        [PACKAGE_VERSION, moved.as_str(), "2020-03-04", "false"]
    );
}

#[test]
fn a_package_in_a_linked_worktree_follows_that_worktree() {
    let sandbox = Sandbox::new();
    let repository = sandbox.path("repo");
    let package = sandbox.part("repo/app", "part-worktree");
    sandbox.git(&repository, &["init", "--quiet"]);
    sandbox.commit_all(&repository);
    sandbox.git(
        &repository,
        &["worktree", "add", "--quiet", "-b", "side", "../linked"],
    );
    let linked = Package {
        sandbox: &sandbox,
        path: sandbox.path("linked/app"),
        name: package.name.clone(),
        runs: package.runs,
    };
    let first = sandbox.head(&linked.path);
    assert_eq!(linked.build()[1], first);

    fs::write(linked.path.join("added.txt"), "new\n").expect("added");
    sandbox.commit_all(&linked.path);

    mark_changed(&repository.join(".git/refs/heads/side"));

    let second = sandbox.head(&linked.path);
    assert_ne!(first, second);
    assert_eq!(linked.build()[1], second);
}
