use std::any::Any;
use std::env;
use std::error::Error;
use std::fmt;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};

use thiserror::Error;

use super::command::Options;
use super::report::{
    APPLIED, Check, CheckStatus, FAILED, Fix, FixResult, InstallInfo, PLANNED, Paths, Report,
    SKIPPED,
};
use crate::term::{self, QuietPanics};
use crate::version::VersionInfo;

type BoxError = Box<dyn Error + Send + Sync + 'static>;
type CheckFn = Box<dyn Fn() -> Result<Outcome, BoxError>>;

/// What one check found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Outcome {
    status: CheckStatus,
    message: String,
    details: Vec<String>,
    fix: Option<Fix>,
    repairable: bool,
}

impl Outcome {
    fn new(status: CheckStatus, message: impl Into<String>) -> Self {
        return Self {
            status,
            message: message.into(),
            details: Vec::new(),
            fix: None,
            repairable: true,
        };
    }

    /// The check passed.
    pub fn ok(message: impl Into<String>) -> Self {
        return Self::new(CheckStatus::Ok, message);
    }

    /// A neutral fact.
    pub fn info(message: impl Into<String>) -> Self {
        return Self::new(CheckStatus::Info, message);
    }

    /// Works now but is degraded or likely to break.
    pub fn warn(message: impl Into<String>) -> Self {
        return Self::new(CheckStatus::Warn, message);
    }

    /// Does not work.
    pub fn fail(message: impl Into<String>) -> Self {
        return Self::new(CheckStatus::Fail, message);
    }

    /// The check was not run, with the reason, such as `--no-config`.
    pub fn skip(reason: impl Into<String>) -> Self {
        return Self::new(CheckStatus::Skip, reason);
    }

    /// Adds one finding line below the message.
    pub fn detail(mut self, line: impl Into<String>) -> Self {
        self.details.push(line.into());
        return self;
    }

    /// Sets what the user can do about a `warn` or `fail`.
    pub fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        return self;
    }

    /// Says that the check's [`Repair`] cannot fix this finding.
    pub fn no_repair(mut self) -> Self {
        self.repairable = false;
        return self;
    }
}

impl From<Check> for Outcome {
    fn from(check: Check) -> Self {
        return Self {
            status: check.status,
            message: check.message,
            details: check.details,
            fix: check.fix,
            repairable: true,
        };
    }
}

/// An automatic repair that `--fix` applies to a `warn` or `fail` row, or to an
/// `info` row when it is [`optional`](Repair::optional).
pub struct Repair {
    action: String,
    destructive: bool,
    optional: bool,
    apply: Box<dyn Fn() -> Result<(), BoxError>>,
}

impl Repair {
    /// Creates a repair; `action` says what `apply` does.
    pub fn new<F>(action: impl Into<String>, apply: F) -> Self
    where
        F: Fn() -> Result<(), BoxError> + 'static,
    {
        return Self {
            action: action.into(),
            destructive: false,
            optional: false,
            apply: Box::new(apply),
        };
    }

    /// Requires consent, because the repair deletes data, reinstalls something or
    /// touches files outside the tool's own directories.
    #[must_use]
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        return self;
    }

    /// Lets `--fix` apply the repair to an `info` row too.
    ///
    /// The row shows the fix, but the closing hint does not count it.
    #[must_use]
    pub fn optional(mut self) -> Self {
        self.optional = true;
        return self;
    }
}

impl fmt::Debug for Repair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Repair")
            .field("action", &self.action)
            .field("destructive", &self.destructive)
            .field("optional", &self.optional)
            .finish_non_exhaustive();
    }
}

/// A registered check.
pub struct CheckSpec {
    id: String,
    group: String,
    label: Option<String>,
    needs: Vec<String>,
    network: bool,
    applicable: Option<Box<dyn Fn() -> bool>>,
    run: CheckFn,
    repair: Option<Repair>,
}

impl CheckSpec {
    /// Creates a check with the stable dotted `id` shown under the heading `group`.
    ///
    /// An error or panic from `run` becomes a `fail` row.
    pub fn new<F>(id: impl Into<String>, group: impl Into<String>, run: F) -> Self
    where
        F: Fn() -> Result<Outcome, BoxError> + 'static,
    {
        return Self {
            id: id.into(),
            group: group.into(),
            label: None,
            needs: Vec::new(),
            network: false,
            applicable: None,
            run: Box::new(run),
            repair: None,
        };
    }

    /// Names the check's row in the text report. The id still names it in JSON, in
    /// [`needs`](CheckSpec::needs) and in repairs.
    #[must_use]
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        return self;
    }

    /// Skips this check unless the check `id` passed, was `info` or only warned.
    #[must_use]
    pub fn needs(mut self, id: impl Into<String>) -> Self {
        self.needs.push(id.into());
        return self;
    }

    /// Marks a check that makes network requests, which `--offline` skips.
    #[must_use]
    pub fn network(mut self) -> Self {
        self.network = true;
        return self;
    }

    /// Leaves the check, and every check that needs it, out of the report when
    /// `applicable` returns `false`.
    #[must_use]
    pub fn applicable(mut self, applicable: impl Fn() -> bool + 'static) -> Self {
        self.applicable = Some(Box::new(applicable));
        return self;
    }

    /// Sets the repair `--fix` applies.
    #[must_use]
    pub fn repair(mut self, repair: Repair) -> Self {
        self.repair = Some(repair);
        return self;
    }
}

impl fmt::Debug for CheckSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("CheckSpec")
            .field("id", &self.id)
            .field("group", &self.group)
            .field("label", &self.label)
            .field("needs", &self.needs)
            .field("network", &self.network)
            .field("repair", &self.repair)
            .finish_non_exhaustive();
    }
}

/// A mistake in how the checks were registered or offered.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DoctorError {
    /// Two checks share an id.
    #[error("doctor check '{0}' is registered twice")]
    DuplicateCheck(String),
    /// A check needs an id that is not registered.
    #[error("doctor check '{check}' needs '{needs}', which is not registered")]
    UnknownPrerequisite {
        /// The check with the prerequisite.
        check: String,
        /// The missing id.
        needs: String,
    },
    /// Checks need each other in a circle.
    #[error("doctor checks need each other in a cycle: {0}")]
    Cycle(String),
    /// The command lacks a flag that the registered checks call for.
    #[error("doctor checks call for {flag}, which this command's DoctorArgs does not offer")]
    FlagNotOffered {
        /// The missing flag.
        flag: &'static str,
    },
}

/// The checks of one application and what its report header shows.
pub struct Doctor {
    name: String,
    version: VersionInfo,
    checks: Vec<CheckSpec>,
    paths: Option<Box<dyn Fn() -> Paths>>,
    env: Vec<String>,
    secret_env: Vec<String>,
    fix_command: Option<String>,
}

impl fmt::Debug for Doctor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f
            .debug_struct("Doctor")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("checks", &self.checks)
            .field("env", &self.env)
            .field("secret_env", &self.secret_env)
            .field("fix_command", &self.fix_command)
            .finish_non_exhaustive();
    }
}

#[derive(Clone)]
struct Row {
    check: Check,
    // Whether `--fix` runs the check's repair on this finding.
    repair_due: bool,
}

impl Doctor {
    /// Creates a doctor without checks for the program `name`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: VersionInfo) -> Self {
        return Self {
            name: name.into(),
            version,
            checks: Vec::new(),
            paths: None,
            env: Vec::new(),
            secret_env: Vec::new(),
            fix_command: None,
        };
    }

    /// Registers a check. Rows keep this order within their group.
    #[must_use]
    pub fn check(mut self, check: CheckSpec) -> Self {
        self.checks.push(check);
        return self;
    }

    /// Sets the locations shown in the header. `paths` is called when a report is
    /// built, after any repairs, so that it describes what they left.
    #[must_use]
    pub fn paths_with(mut self, paths: impl Fn() -> Paths + 'static) -> Self {
        self.paths = Some(Box::new(paths));
        return self;
    }

    /// Shows the environment variable `name` and its value when it is set.
    #[must_use]
    pub fn env(mut self, name: impl Into<String>) -> Self {
        self.env.push(name.into());
        return self;
    }

    /// Shows that the environment variable `name` is set, never its value.
    #[must_use]
    pub fn secret_env(mut self, name: impl Into<String>) -> Self {
        self.secret_env.push(name.into());
        return self;
    }

    /// Replaces `<name> doctor --fix` in the text report and the closing hint, for
    /// an application that runs the doctor another way.
    #[must_use]
    pub fn fix_command(mut self, command: impl Into<String>) -> Self {
        self.fix_command = Some(command.into());
        return self;
    }

    pub(super) fn has_repairs(&self) -> bool {
        return self.checks.iter().any(|spec| return spec.repair.is_some());
    }

    pub(super) fn has_network_checks(&self) -> bool {
        return self.checks.iter().any(|spec| return spec.network);
    }

    /// Runs the checks and, with [`Options::fix`], the repairs, asking for consent on
    /// standard error.
    ///
    /// With [`Options::dry_run`] as well, no repair runs: the report describes the
    /// present state and lists as `planned` what would run if every repair worked.
    ///
    /// # Errors
    ///
    /// Returns [`DoctorError`] when the registered checks are inconsistent.
    pub fn collect(&self, options: &Options) -> Result<Report, DoctorError> {
        let stdin = io::stdin();
        let is_tty = stdin.is_terminal();
        // One byte of buffer leaves standard input unlocked between answers, so that a
        // repair may read it.
        let mut reader = BufReader::with_capacity(1, stdin);
        return self.collect_with_io(options, is_tty, &mut reader, &mut io::stderr());
    }

    /// Does what [`Doctor::collect`] does with explicit streams and terminal state,
    /// as [`confirm_with_io`](crate::term::confirm_with_io) takes them.
    ///
    /// # Errors
    ///
    /// Returns [`DoctorError`] when the registered checks are inconsistent.
    pub fn collect_with_io<R: BufRead, W: Write>(
        &self,
        options: &Options,
        is_tty: bool,
        reader: &mut R,
        writer: &mut W,
    ) -> Result<Report, DoctorError> {
        let order = self.order()?;

        term::install_panic_hook();

        let quiet = QuietPanics::new();

        let mut rows: Vec<Option<Row>> = self.checks.iter().map(|_| return None).collect();
        for &(index, spec) in &order {
            let row = self.evaluate(spec, &rows, options.offline);
            if let Some(slot) = rows.get_mut(index) {
                *slot = row;
            }
        }

        let mut report = self.header();

        if options.fix {
            report.fixes = if options.dry_run {
                // Repairs a copy of the rows, as if every repair worked.
                let mut assumed = rows.clone();
                self.repair(&order, &mut assumed, options, is_tty, reader, writer)
            } else {
                self.repair(&order, &mut rows, options, is_tty, reader, writer)
            };
        }

        report.checks = grouped(rows.into_iter().flatten().map(|row| return row.check));
        // A panic in the application's own function is reported like any other.
        drop(quiet);

        if let Some(paths) = &self.paths {
            report.paths = paths();
        }
        return Ok(report);
    }

    // Applies or, for a dry run, plans the due repairs, checking again what they change.
    fn repair<R: BufRead, W: Write>(
        &self,
        order: &[(usize, &CheckSpec)],
        rows: &mut [Option<Row>],
        options: &Options,
        is_tty: bool,
        reader: &mut R,
        writer: &mut W,
    ) -> Vec<FixResult> {
        let mut fixes = Vec::new();
        let mut changed: Vec<&str> = Vec::new();

        for &(index, spec) in order {
            let after_repair = spec
                .needs
                .iter()
                .any(|id| return changed.contains(&id.as_str()));
            if after_repair {
                let row = self.evaluate(spec, rows, options.offline);
                if let Some(slot) = rows.get_mut(index) {
                    *slot = row;
                }

                changed.push(&spec.id);
            }

            let Some(repair) = rows
                .get(index)
                .and_then(Option::as_ref)
                .filter(|row| return row.repair_due)
                .and(spec.repair.as_ref())
            else {
                continue;
            };

            let result = if options.dry_run {
                PLANNED.to_owned()
            } else {
                apply(&spec.id, repair, options, is_tty, reader, writer)
            };
            let attempted = result != SKIPPED;
            fixes.push(FixResult {
                id: spec.id.clone(),
                action: repair.action.clone(),
                result,
            });

            if !attempted {
                continue;
            }
            if options.dry_run {
                if let Some(Some(row)) = rows.get_mut(index) {
                    row.check.status = CheckStatus::Ok;
                }
            } else {
                let row = self.evaluate(spec, rows, options.offline);
                if let Some(slot) = rows.get_mut(index) {
                    *slot = row;
                }
            }

            changed.push(&spec.id);
        }

        return fixes;
    }

    fn header(&self) -> Report {
        let mut report = Report::new(
            &self.name,
            &self.version.version,
            (&self.version).into(),
            InstallInfo::detect(),
        );
        if let Some(command) = &self.fix_command {
            report.fix_command.clone_from(command);
        }

        // Secrets first: a name registered both ways must not show its value.
        for name in &self.secret_env {
            if env::var_os(name).is_some() {
                report.set_env_secret(name);
            }
        }

        for name in &self.env {
            if let Some(value) = env::var_os(name) {
                report.set_env(name, value.to_string_lossy());
            }
        }

        return report;
    }

    fn position(&self, id: &str) -> Option<usize> {
        return self.checks.iter().position(|spec| return spec.id == id);
    }

    // Every check after the checks it needs, with its registration index.
    fn order(&self) -> Result<Vec<(usize, &CheckSpec)>, DoctorError> {
        for (index, spec) in self.checks.iter().enumerate() {
            if self.position(&spec.id) != Some(index) {
                return Err(DoctorError::DuplicateCheck(spec.id.clone()));
            }
        }

        let mut order = Vec::with_capacity(self.checks.len());
        let mut path = Vec::new();
        for (index, spec) in self.checks.iter().enumerate() {
            self.visit(index, spec, &mut path, &mut order)?;
        }
        return Ok(order);
    }

    fn visit<'spec>(
        &'spec self,
        index: usize,
        spec: &'spec CheckSpec,
        path: &mut Vec<&'spec str>,
        order: &mut Vec<(usize, &'spec CheckSpec)>,
    ) -> Result<(), DoctorError> {
        if order.iter().any(|&(done, _)| return done == index) {
            return Ok(());
        }
        if path.contains(&spec.id.as_str()) {
            let cycle: Vec<&str> = path
                .iter()
                .copied()
                .skip_while(|id| return *id != spec.id)
                .chain([spec.id.as_str()])
                .collect();
            return Err(DoctorError::Cycle(cycle.join(" -> ")));
        }

        path.push(&spec.id);
        for needs in &spec.needs {
            let found = self
                .position(needs)
                .and_then(|next| return Some((next, self.checks.get(next)?)));
            let Some((next, needed)) = found else {
                return Err(DoctorError::UnknownPrerequisite {
                    check: spec.id.clone(),
                    needs: needs.clone(),
                });
            };
            self.visit(next, needed, path, order)?;
        }

        path.pop();

        order.push((index, spec));
        return Ok(());
    }

    // `None` leaves the check out of the report.
    fn evaluate(&self, spec: &CheckSpec, rows: &[Option<Row>], offline: bool) -> Option<Row> {
        if let Some(applicable) = &spec.applicable {
            match isolate(applicable) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(panic) => return Some(row(spec, panicked(spec, &panic))),
            }
        }

        let mut blocked = None;

        for needs in &spec.needs {
            let needed = self
                .position(needs)
                .and_then(|index| return rows.get(index))
                .and_then(Option::as_ref)?;

            if matches!(needed.check.status, CheckStatus::Fail | CheckStatus::Skip) {
                blocked = blocked.or(Some(needs));
            }
        }

        if spec.network && offline {
            return Some(row(spec, Outcome::skip("--offline")));
        }
        if let Some(needs) = blocked {
            let mut skipped = row(spec, Outcome::skip(format!("needs {needs}")));
            skipped.check.needs = Some(needs.clone());
            return Some(skipped);
        }

        let outcome = match isolate(&spec.run) {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(error)) => failed(spec, &error.to_string()),
            Err(panic) => panicked(spec, &panic),
        };
        return Some(row(spec, outcome));
    }
}

fn row(spec: &CheckSpec, outcome: Outcome) -> Row {
    let repair_due = outcome.repairable
        && spec.repair.as_ref().is_some_and(|repair| {
            return needs_attention(outcome.status)
                || repair.optional && outcome.status == CheckStatus::Info;
        });
    let mut fix = outcome.fix;

    if repair_due {
        fix.get_or_insert(Fix {
            manual: None,
            command: None,
            automatic: true,
        })
        .automatic = true;
    } else if let Some(fix) = &mut fix {
        fix.automatic = false;
    }

    return Row {
        check: Check {
            id: spec.id.clone(),
            group: spec.group.clone(),
            label: spec.label.clone(),
            status: outcome.status,
            message: outcome.message,
            details: outcome.details,
            needs: None,
            fix,
        },
        repair_due,
    };
}

// A check that could not finish says nothing a repair may act on.
fn failed(spec: &CheckSpec, problem: &str) -> Outcome {
    let mut lines = problem
        .lines()
        .filter(|line| return !line.trim().is_empty());
    let message = lines.next().unwrap_or("check failed");
    let fix = Fix::manual(format!("Resolve the error reported by check {}", spec.id));

    return lines
        .fold(Outcome::fail(message), Outcome::detail)
        .fix(fix)
        .no_repair();
}

fn panicked(spec: &CheckSpec, panic: &str) -> Outcome {
    return failed(spec, &format!("check panicked: {panic}"))
        .fix(Fix::manual(format!("Report the bug in check {}", spec.id)));
}

/// Runs `function`, turning a panic into its message.
pub(super) fn isolate<T>(function: impl FnOnce() -> T) -> Result<T, String> {
    return panic::catch_unwind(AssertUnwindSafe(function)).map_err(|payload| {
        let message = panic_message(payload.as_ref());
        // Dropping a payload can panic again.
        drop(panic::catch_unwind(AssertUnwindSafe(|| drop(payload))));
        return message;
    });
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    return payload
        .downcast_ref::<&str>()
        .map(|text| return (*text).to_owned())
        .or_else(|| return payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| return "unknown panic".to_owned());
}

const fn needs_attention(status: CheckStatus) -> bool {
    return matches!(status, CheckStatus::Warn | CheckStatus::Fail);
}

// Canonical group order, then the order in which groups and checks were registered.
fn grouped(checks: impl Iterator<Item = Check>) -> Vec<Check> {
    let checks: Vec<Check> = checks.collect();

    let mut groups: Vec<String> = Vec::new();
    for check in &checks {
        if !groups.contains(&check.group) {
            groups.push(check.group.clone());
        }
    }

    groups.sort_by_key(|group| return rank(group));

    let mut sorted = checks;
    sorted.sort_by_key(|check| {
        return groups.iter().position(|group| return *group == check.group);
    });
    return sorted;
}

fn rank(group: &str) -> u8 {
    return match group.to_ascii_lowercase().as_str() {
        "install" => 0,
        "config" => 1,
        "dependencies" => 2,
        "auth" => 3,
        "state" | "local state" | "cache" | "data" | "logs" => 4,
        "network" => 5,
        "smoke" => 6,
        _ => 7,
    };
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "a repair is recorded in the report even when standard error fails"
)]
fn apply<R: BufRead, W: Write>(
    id: &str,
    repair: &Repair,
    options: &Options,
    is_tty: bool,
    reader: &mut R,
    writer: &mut W,
) -> String {
    let action = term::escape_controls(&repair.action);
    let id = term::escape_controls(id);

    if repair.destructive {
        let prompt = format!("Apply repair for {id} ({action})?");
        // Nobody reads a prompt in JSON mode.
        let interactive = is_tty && !options.json;
        match term::confirm_with_io(&prompt, options.yes, interactive, reader, writer) {
            Ok(true) => {}
            Ok(false) => return SKIPPED.to_owned(),
            Err(error) => return format!("{FAILED}{error}"),
        }
    }

    if !options.quiet && !options.json {
        let _ = writeln!(writer, "Fixing {id}: {action}");
    }

    return match isolate(&repair.apply) {
        Ok(Ok(())) => APPLIED.to_owned(),
        Ok(Err(error)) => format!("{FAILED}{error}"),
        Err(panic) => format!("{FAILED}repair panicked: {panic}"),
    };
}
