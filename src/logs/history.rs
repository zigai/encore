use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::fs::{Access, FileId, backup, backups, file_id, open_regular, path_id};
use super::lines::LineReader;

// Tries to find the next older file while rotations move it.
const ATTEMPTS: usize = 64;
// Names probed before the directory is listed.
const NEARBY: u32 = 3;

// Identifies a rotated backup. A new file may get the inode of a removed one, so the
// size and modification time count as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) id: FileId,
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
    // Whether the walk back ended at a file that `read_before` knows.
    pub(super) joined: bool,
}

impl Snapshot {
    // Opens the active file and then each older one, until `read_before` or the end.
    // A directory listing cannot give their order while a writer rotates, so every
    // file is found from the one after it.
    pub(super) fn take(path: &Path, read_before: impl Fn(&Opened) -> bool) -> io::Result<Self> {
        let active = open(path)?;
        let mut older: Vec<Opened> = Vec::new();
        let mut number = 0;
        let first = match &active {
            Some(_) => None,
            None => match backups(path)?.first() {
                Some((found, name)) => {
                    number = *found;
                    open(name)?
                }
                None => None,
            },
        };
        let mut next = first;
        let mut joined = false;

        loop {
            if let Some(file) = next.take() {
                if read_before(&file) {
                    joined = true;
                    break;
                }
                older.push(file);
            }
            let Some(newer) = older.last().or(active.as_ref()) else {
                break;
            };
            let Some((file, found)) = predecessor(path, newer.id, number)? else {
                break;
            };
            number = found;
            next = Some(file);
        }

        older.reverse();
        return Ok(Self {
            active,
            backups: older,
            joined,
        });
    }

    pub(super) fn newest_stamp(&self) -> Option<Stamp> {
        return self.backups.last().map(|backup| return backup.stamp);
    }
}

// The file rotated just before the one that is `newer`, last seen as backup `hint`
// or as the active file when `hint` is 0, with its number.
fn predecessor(path: &Path, newer: FileId, hint: u32) -> io::Result<Option<(Opened, u32)>> {
    for _ in 0..ATTEMPTS {
        let Some(number) = locate(path, newer, hint)? else {
            continue;
        };
        let older = open_after(path, number)?;

        // A rotation between the two steps moves `newer`, and may have put it or a
        // newer file where the older one was looked for.
        if path_id(&name_of(path, number))? != Some(newer) {
            continue;
        }
        return Ok(older.filter(|(file, _)| return file.id != newer));
    }
    return Ok(None);
}

fn name_of(path: &Path, number: u32) -> PathBuf {
    if number == 0 {
        return path.to_path_buf();
    }
    return backup(path, number);
}

// The number of the file `id`, which rotation can only raise from `hint`.
pub(super) fn locate(path: &Path, id: FileId, hint: u32) -> io::Result<Option<u32>> {
    for number in hint..=hint.saturating_add(NEARBY) {
        if path_id(&name_of(path, number))? == Some(id) {
            return Ok(Some(number));
        }
    }
    for (number, name) in backups(path)? {
        if number > hint && path_id(&name)? == Some(id) {
            return Ok(Some(number));
        }
    }
    return Ok(None);
}

// The first backup with a number above `number`.
fn open_after(path: &Path, number: u32) -> io::Result<Option<(Opened, u32)>> {
    for found in (1..=NEARBY).filter_map(|step| return number.checked_add(step)) {
        if let Some(file) = open(&backup(path, found))? {
            return Ok(Some((file, found)));
        }
    }

    for (found, name) in backups(path)? {
        if found > number {
            return Ok(open(&name)?.map(|file| return (file, found)));
        }
    }
    return Ok(None);
}

pub(super) fn stamp(file: &File) -> io::Result<Stamp> {
    let metadata = file.metadata()?;
    return Ok(Stamp {
        id: file_id(&metadata),
        length: metadata.len(),
        modified: metadata.modified().ok(),
    });
}

fn open(path: &Path) -> io::Result<Option<Opened>> {
    let Some(file) = open_regular(path, Access::Read)? else {
        return Ok(None);
    };
    let stamp = stamp(&file)?;
    return Ok(Some(Opened {
        path: path.to_path_buf(),
        reader: LineReader::new(file),
        id: stamp.id,
        stamp,
    }));
}
