use std::str::FromStr;

use serde_json::Value;

use super::Error;

/// Severity of a log record, ordered from the most verbose to the most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Fine-grained diagnostics.
    Trace,
    /// Diagnostics for developers.
    Debug,
    /// Normal operation.
    Info,
    /// Degraded or recovered conditions.
    Warn,
    /// Failures.
    Error,
    /// Failures that end the process, including panics.
    Fatal,
}

impl Level {
    /// Returns the lowercase name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        return match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
        };
    }

    pub(super) const fn label(self) -> &'static str {
        return match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO ",
            Self::Warn => "WARN ",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        };
    }

    // Accepts the spellings and numbers that common logging libraries store.
    pub(super) fn from_record(value: &Value) -> Option<Self> {
        if let Some(text) = value.as_str() {
            return match text.trim().to_ascii_lowercase().as_str() {
                "trace" | "trc" => Some(Self::Trace),
                "debug" | "dbg" => Some(Self::Debug),
                "info" | "inf" | "notice" => Some(Self::Info),
                "warn" | "warning" | "wrn" => Some(Self::Warn),
                "error" | "err" => Some(Self::Error),
                "fatal" | "panic" | "dpanic" | "critical" | "crit" | "alert" | "emerg"
                | "emergency" => Some(Self::Fatal),
                _ => None,
            };
        }

        return match value.as_u64()? {
            10 => Some(Self::Trace),
            20 => Some(Self::Debug),
            30 => Some(Self::Info),
            40 => Some(Self::Warn),
            50 => Some(Self::Error),
            60.. => Some(Self::Fatal),
            _ => None,
        };
    }
}

/// Parses a level as users and configuration files write it: `trace`, `debug`,
/// `info`, `warn`, `warning` or `error`, in any case.
impl FromStr for Level {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        return match text.trim().to_ascii_lowercase().as_str() {
            "trace" => Ok(Self::Trace),
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            _ => Err(Error::usage(
                "invalid log level: expected trace, debug, info, warn, or error",
            )),
        };
    }
}
