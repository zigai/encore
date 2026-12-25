use std::path::{Path, PathBuf};

/// One active log file. Its rotated backups are `<path>.1` (newest) to `<path>.N`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    pub(super) path: PathBuf,
    pub(super) component: Option<String>,
}

impl LogFile {
    /// Describes the log file at `path`, which does not have to exist.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        return Self {
            path: path.into(),
            component: None,
        };
    }

    /// Names the component that writes this file, for records that do not say.
    #[must_use]
    pub fn component(mut self, name: impl Into<String>) -> Self {
        self.component = Some(name.into());
        return self;
    }

    /// Returns the path of the active file.
    #[must_use]
    pub fn path(&self) -> &Path {
        return &self.path;
    }
}

/// A systemd unit whose journal holds the records, read through `journalctl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    unit: String,
    user: bool,
}

impl Journal {
    /// Describes the journal of the system unit `name`.
    #[must_use]
    pub fn unit(name: impl Into<String>) -> Self {
        return Self {
            unit: name.into(),
            user: false,
        };
    }

    /// Reads the unit of the user service manager instead.
    #[must_use]
    pub fn user(mut self) -> Self {
        self.user = true;
        return self;
    }

    // The arguments that select the unit.
    pub(super) fn selection(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.user {
            args.push("--user".to_owned());
        }
        args.push(format!("--unit={}", self.unit));
        return args;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Backend {
    Files(Vec<LogFile>),
    Journal(Journal),
}

/// Where the records of an application are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub(super) backend: Backend,
    pub(super) plain_text: bool,
}

impl Source {
    /// Reads one log file of JSON Lines.
    #[must_use]
    pub fn file(file: LogFile) -> Self {
        return Self::files([file]);
    }

    /// Reads several log files of JSON Lines, merged by time.
    #[must_use]
    pub fn files(files: impl IntoIterator<Item = LogFile>) -> Self {
        return Self {
            backend: Backend::Files(files.into_iter().collect()),
            plain_text: false,
        };
    }

    /// Reads a journald unit.
    #[must_use]
    pub const fn journal(journal: Journal) -> Self {
        return Self {
            backend: Backend::Journal(journal),
            plain_text: false,
        };
    }

    /// Shows lines of files that are not JSON objects as messages, instead of warning
    /// about them and leaving them out.
    #[must_use]
    pub const fn plain_text(mut self) -> Self {
        self.plain_text = true;
        return self;
    }
}
