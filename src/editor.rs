//! Editing text in the user's editor through a private temporary file.

use std::env;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Command, ExitStatus};

use tempfile::TempPath;
use thiserror::Error;

use crate::cli::{EXIT_USAGE, exit_code_for_io};
use crate::pager::{PagerCommand, parse_command};
use crate::process::{ProcessGroup, ProcessOptions};
use crate::signal::UnlinkOnExit;

#[cfg(not(windows))]
const FALLBACK_EDITOR: &str = "vi";
#[cfg(windows)]
const FALLBACK_EDITOR: &str = "notepad";

/// Options for [`edit_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditOptions {
    extension: String,
    allow_empty: bool,
}

impl EditOptions {
    /// Creates default options.
    #[must_use]
    pub fn new() -> Self {
        return Self::default();
    }

    /// Ends the temporary file name with `extension`, such as `.toml`, so the editor
    /// can pick its syntax.
    #[must_use]
    pub fn extension(mut self, extension: impl Into<String>) -> Self {
        self.extension = extension.into();
        return self;
    }

    /// Accepts a result that is empty or only whitespace.
    #[must_use]
    pub const fn allow_empty(mut self, allow_empty: bool) -> Self {
        self.allow_empty = allow_empty;
        return self;
    }
}

/// Why [`edit`] returned no new text.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EditError {
    /// Standard input or standard output is not a terminal.
    #[error("interactive editor requires a terminal")]
    NoTerminal,
    /// The editor could not be started.
    #[error("failed to start editor {program:?}")]
    Launch {
        /// Program named by `$VISUAL`, `$EDITOR` or the fallback.
        program: String,
        /// Why starting it failed.
        source: io::Error,
    },
    /// The editor exited unsuccessfully or was ended by a signal.
    #[error("editor failed with {status}")]
    Failed {
        /// How the editor ended.
        status: ExitStatus,
    },
    /// The text is unchanged, or empty without [`EditOptions::allow_empty`].
    #[error("edit aborted: text is unchanged or empty")]
    Unchanged,
    /// The temporary file or waiting for the editor failed.
    #[error("failed to edit through a temporary file")]
    Io(#[from] io::Error),
}

impl EditError {
    /// Maps this error to its semantic CLI exit code (`2` without a terminal).
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        return match self {
            Self::NoTerminal => EXIT_USAGE,
            Self::Launch { source, .. } | Self::Io(source) => exit_code_for_io(source),
            Self::Failed { .. } | Self::Unchanged => 1,
        };
    }
}

struct EditFile {
    // Fields drop in this order: the file is removed before it is deregistered.
    path: TempPath,
    _removal: UnlinkOnExit,
}

impl EditFile {
    fn create(text: &str, extension: &str) -> io::Result<Self> {
        let mut open = File::options();
        open.read(true).write(true).create_new(true);
        #[cfg(unix)]
        open.mode(0o600);

        let file = tempfile::Builder::new()
            .prefix("edit-")
            .suffix(extension)
            .make(|path| {
                // Registered first, so no signal finds the file unregistered.
                let removal = UnlinkOnExit::new(path);
                return Ok((open.open(path)?, removal));
            })?;
        // The handle closes on return, as some editors require.
        let ((mut handle, removal), path) = file.into_parts();
        let file = Self {
            path,
            _removal: removal,
        };

        handle.write_all(text.as_bytes())?;

        return Ok(file);
    }
}

/// Opens `text` in the user's editor with default options and returns the new text.
///
/// # Errors
///
/// See [`edit_with`].
pub fn edit(text: &str) -> Result<String, EditError> {
    return edit_with(text, &EditOptions::new());
}

/// Opens `text` in the user's editor and returns the new text.
///
/// The editor is `$VISUAL`, then `$EDITOR`, then `vi` (`notepad` on Windows), with
/// optional arguments and quotes but no shell. The text goes through a private
/// temporary file, removed on return or when a signal ends the caller. The editor gets
/// the terminal foreground, so `Ctrl-C` reaches it and not the caller.
///
/// # Errors
///
/// Returns [`EditError`] when there is no terminal, the editor cannot start or fails,
/// the text is unchanged, or the temporary file cannot be used.
pub fn edit_with(text: &str, options: &EditOptions) -> Result<String, EditError> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(EditError::NoTerminal);
    }

    let file = EditFile::create(text, &options.extension)?;

    // The pager and the editor split their variables by the same quoting rules.
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(env::var_os)
        .find_map(|value| return parse_command(&value.to_string_lossy()))
        .unwrap_or_else(|| {
            return PagerCommand {
                program: FALLBACK_EDITOR.to_owned(),
                args: Vec::new(),
            };
        });

    let mut command = Command::new(&editor.program);
    command.args(&editor.args).arg(&file.path);

    let status = ProcessGroup::spawn_with(command, ProcessOptions::new().foreground(true))
        .map_err(|source| {
            return EditError::Launch {
                program: editor.program,
                source,
            };
        })?
        .wait()?;

    if !status.success() {
        return Err(EditError::Failed { status });
    }

    let edited = fs::read_to_string(&file.path)?;

    if edited == text || (!options.allow_empty && edited.trim().is_empty()) {
        return Err(EditError::Unchanged);
    }

    return Ok(edited);
}
