use std::error::Error;
use std::fmt;

use serde::Serialize;

use super::origin::Origin;
use crate::term;

/// One thing wrong with a configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// The dotted key, when the problem is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// What is wrong. It never holds a configured value.
    pub message: String,
    /// Where the value or file came from, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

impl Problem {
    pub(super) fn new(message: impl Into<String>) -> Self {
        return Self {
            key: None,
            message: message.into(),
            origin: None,
        };
    }

    pub(super) fn at(mut self, origin: Origin) -> Self {
        self.origin = Some(origin);
        return self;
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(origin) = &self.origin {
            write!(f, "{origin}: ")?;
        }
        if let Some(key) = &self.key {
            write!(f, "`{}`: ", term::escape_controls(key))?;
        }
        return f.write_str(&term::escape_controls(&self.message));
    }
}

/// Why a configuration could not be loaded: every problem found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    problems: Vec<Problem>,
}

impl ConfigError {
    pub(super) const fn new(problems: Vec<Problem>) -> Self {
        return Self { problems };
    }

    pub(super) fn message(message: impl Into<String>) -> Self {
        return Self::new(vec![Problem::new(message)]);
    }

    /// Returns the problems. There is at least one.
    #[must_use]
    pub fn problems(&self) -> &[Problem] {
        return &self.problems;
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid configuration")?;
        if let [problem] = self.problems.as_slice() {
            return write!(f, ": {problem}");
        }
        for problem in &self.problems {
            write!(f, "\n  {problem}")?;
        }
        return Ok(());
    }
}

impl Error for ConfigError {}
