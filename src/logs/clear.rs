use std::path::{Path, PathBuf};

use super::Error;
use super::fs::{Access, Directory, backups};
use super::source::LogFile;

// Empties each active file in place, so that writers keep their file, and only then
// removes its rotated backups. Returns what was emptied or removed, or with `dry_run`
// what would be, changing nothing.
pub(super) fn clear(files: &[&LogFile], dry_run: bool) -> Result<Vec<PathBuf>, Error> {
    let mut cleared = Vec::new();

    for file in files {
        let path = file.path();
        let failed = |action: &'static str, path: &Path, source| {
            return Error::File {
                action,
                path: path.to_path_buf(),
                source,
            };
        };
        let Some(directory) =
            Directory::containing(path).map_err(|err| return failed("clear", path, err))?
        else {
            continue;
        };

        let active = directory
            .open(path, Access::Write)
            .map_err(|err| return failed("clear", path, err))?;
        if let Some(active) = active {
            if !dry_run {
                active
                    .set_len(0)
                    .map_err(|err| return failed("clear", path, err))?;
            }
            cleared.push(path.to_path_buf());
        }

        for (_, backup) in
            backups(path).map_err(|err| return failed("list backups of", path, err))?
        {
            let present = if dry_run {
                directory
                    .check_regular(&backup)
                    .map_err(|err| return failed("clear", &backup, err))?
            } else {
                directory
                    .remove(&backup)
                    .map_err(|err| return failed("remove", &backup, err))?
            };
            if present {
                cleared.push(backup);
            }
        }
    }

    return Ok(cleared);
}
