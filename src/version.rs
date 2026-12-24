//! Version information for `--version` in text and JSON form.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Version of a CLI and the source state it was built from.
///
/// Pass it to [`PrepareOptions::version`](crate::cli::PrepareOptions::version) to add
/// `-V` and `--version` to the root command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    /// Version number, for example `1.2.3`.
    pub version: String,
    /// Source commit the build was made from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Date of the source commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Whether the source tree had uncommitted changes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dirty: bool,
}

impl VersionInfo {
    /// Creates version information holding only a version number.
    #[must_use]
    pub fn new(version: impl Into<String>) -> Self {
        return Self {
            version: version.into(),
            commit: None,
            date: None,
            dirty: false,
        };
    }

    /// Sets the source commit.
    #[must_use]
    pub fn commit(mut self, commit: impl Into<String>) -> Self {
        self.commit = Some(commit.into());
        return self;
    }

    /// Sets the source commit date.
    #[must_use]
    pub fn date(mut self, date: impl Into<String>) -> Self {
        self.date = Some(date.into());
        return self;
    }

    /// Sets whether the source tree had uncommitted changes.
    #[must_use]
    pub const fn dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        return self;
    }
}

impl fmt::Display for VersionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.version)?;

        let details: Vec<&str> = [
            self.commit.as_deref(),
            self.dirty.then_some("dirty"),
            self.date.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();

        if details.is_empty() {
            return Ok(());
        }
        return write!(f, " ({})", details.join(", "));
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
fn is_false(value: &bool) -> bool {
    return !*value;
}

/// Backs [`version_info!`](crate::version_info).
#[doc(hidden)]
#[must_use]
pub fn version_info_from_build(
    package_version: &str,
    version: Option<&str>,
    commit: Option<&str>,
    date: Option<&str>,
    dirty: Option<&str>,
) -> VersionInfo {
    let present = |value: Option<&str>| {
        return value
            .filter(|text| return !text.is_empty())
            .map(str::to_owned);
    };

    return VersionInfo {
        version: present(version).unwrap_or_else(|| return package_version.to_owned()),
        commit: present(commit),
        date: present(date),
        dirty: dirty == Some("true"),
    };
}

/// Builds a [`VersionInfo`](crate::version::VersionInfo) for the calling crate.
///
/// Uses the `ENCORE_BUILD_VERSION`, `ENCORE_BUILD_COMMIT`, `ENCORE_BUILD_DATE` and
/// `ENCORE_BUILD_DIRTY` variables set at compile time by a build script, and falls
/// back to the package version alone.
#[macro_export]
macro_rules! version_info {
    () => {
        $crate::version::version_info_from_build(
            ::core::env!("CARGO_PKG_VERSION"),
            ::core::option_env!("ENCORE_BUILD_VERSION"),
            ::core::option_env!("ENCORE_BUILD_COMMIT"),
            ::core::option_env!("ENCORE_BUILD_DATE"),
            ::core::option_env!("ENCORE_BUILD_DIRTY"),
        )
    };
}
