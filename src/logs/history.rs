use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::fs::{Access, FileId, backups, file_id, open_regular, path_id};
use super::lines::LineReader;

// Rounds spent waiting for a rotation to settle before taking what was seen.
const ATTEMPTS: usize = 8;

// Identifies a rotated backup. A new file may get the inode of a removed one, so the
// size and modification time count as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    id: FileId,
    length: u64,
    modified: Option<SystemTime>,
}

pub(super) struct Opened {
    pub(super) path: PathBuf,
    pub(super) reader: LineReader,
    pub(super) id: FileId,
    pub(super) stamp: Stamp,
}

// The files of one log, held open so that renames cannot lose or repeat any.
pub(super) struct Snapshot {
    pub(super) active: Option<Opened>,
    // Oldest first.
    pub(super) backups: Vec<Opened>,
}

impl Snapshot {
    pub(super) fn take(path: &Path) -> io::Result<Self> {
        let mut attempt = 1;
        loop {
            let active = open(path)?;
            let mut older: Vec<Opened> = Vec::new();
            for backup in backups(path)? {
                let Some(opened) = open(&backup)? else {
                    continue;
                };
                let seen = active.iter().chain(&older);
                if seen.into_iter().all(|seen| return seen.id != opened.id) {
                    older.push(opened);
                }
            }

            if attempt == ATTEMPTS || is_current(path, active.as_ref(), &older)? {
                older.reverse();
                return Ok(Self {
                    active,
                    backups: older,
                });
            }
            attempt += 1;
        }
    }

    pub(super) fn stamps(&self) -> Vec<Stamp> {
        return self
            .backups
            .iter()
            .map(|backup| return backup.stamp)
            .collect();
    }
}

fn open(path: &Path) -> io::Result<Option<Opened>> {
    let Some(file) = open_regular(path, Access::Read)? else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    let id = file_id(&metadata);
    return Ok(Some(Opened {
        path: path.to_path_buf(),
        reader: LineReader::new(file),
        id,
        stamp: Stamp {
            id,
            length: metadata.len(),
            modified: metadata.modified().ok(),
        },
    }));
}

// Whether every file that exists now is among those opened.
fn is_current(path: &Path, active: Option<&Opened>, older: &[Opened]) -> io::Result<bool> {
    if path_id(path)? != active.map(|active| return active.id) {
        return Ok(false);
    }
    for backup in backups(path)? {
        let Some(id) = path_id(&backup)? else {
            return Ok(false);
        };
        let held = active.into_iter().chain(older);
        if held.into_iter().all(|held| return held.id != id) {
            return Ok(false);
        }
    }
    return Ok(true);
}
