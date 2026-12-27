//! The files of a pool, which several processes and perhaps several users share.
//!
//! A pool may be in a directory that others can write to. So a link in the place of a file is not
//! followed, and neither is anything opened that is no regular file or that has a second name (a
//! hard link), which could be somebody's other file.

use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::system;

/// Far more than any of these files needs.
const LONGEST: u64 = 1 << 20;

/// On Windows a file can be busy for a moment: a scanner reads it, or it is just being replaced.
fn patiently<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match attempt() {
            Err(error) if tries < 40 && system::will_pass(&error) => {
                tries += 1;
                thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// Opens a file that is there, if it is one of those that this module is about.
pub fn open(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    open_with_length(options, path).map(|(file, _)| file)
}

fn open_with_length(options: &mut OpenOptions, path: &Path) -> io::Result<(File, u64)> {
    let options = system::without_following_links(options);
    let file = patiently(|| options.open(path))?;
    let data = file.metadata()?;
    if !data.is_file() || system::names(&file, &data)? > 1 {
        return Err(io::Error::other(
            "not a regular file, or one with two names",
        ));
    }
    Ok((file, data.len()))
}

/// Creates a file that is not there yet.
pub fn create(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create_new(true);
    let file = patiently(|| options.open(path))?;
    system::share_like_directory(path, &file);
    Ok(file)
}

pub fn open_or_create(path: &Path) -> io::Result<File> {
    loop {
        match open(File::options().read(true).write(true), path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            result => return result,
        }
        // Not found: create it, unless another command does so first.
        match create(path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
}

pub fn read(path: &Path) -> io::Result<String> {
    let (file, length) = open_with_length(File::options().read(true), path)?;
    read_all(file, length)
}

fn read_all(file: File, length: u64) -> io::Result<String> {
    // Without this it is read in many small steps, and a pass reads the records of everybody.
    let mut bytes = Vec::with_capacity(length.min(LONGEST) as usize + 1);
    file.take(LONGEST + 1).read_to_end(&mut bytes)?;
    check_length(bytes.len())?;
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "it is no text in UTF-8"))
}

pub fn check_length(length: usize) -> io::Result<()> {
    if length as u64 > LONGEST {
        return Err(io::Error::other("it is larger than 1 MB"));
    }
    Ok(())
}

/// Reads a file that belongs to a person, who may well keep it somewhere else and link to it.
pub fn read_settings(path: &Path) -> io::Result<String> {
    let file = patiently(|| File::open(path))?;
    let data = file.metadata()?;
    if !data.is_file() {
        return Err(io::Error::other("not a file"));
    }
    read_all(file, data.len())
}

/// Replaces the settings only if the new text fits the read limit.
pub fn replace_settings(path: &Path, text: &str) -> io::Result<()> {
    check_length(text.len())?;
    replace(path, text)
}

/// The name under which `replace` prepares a file.
pub fn draft(path: &Path) -> PathBuf {
    path.with_extension("new")
}

/// Puts a file with this text in the place of `path`. Whoever reads it, and whenever this process is
/// killed, there is the whole old text or the whole new one. One process at a time may do this.
pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    let draft = draft(path);
    // Somebody may have been killed here before.
    remove(&draft)?;
    create(&draft)?.write_all(text.as_bytes())?;
    patiently(|| fs::rename(&draft, path))
}

/// Removes a file. It is no error if it is not there.
pub fn remove(path: &Path) -> io::Result<()> {
    match patiently(|| fs::remove_file(path)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Sets the time of `path` to now, by writing to it: only its owner could set the time itself.
pub fn touch(path: &Path) -> io::Result<()> {
    open_or_create(path)?.write_all(b"\n")
}

/// Tells two texts of a file apart without reading it.
#[derive(PartialEq)]
pub struct Stamp(SystemTime, u64, u64);

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let data: Metadata = patiently(|| fs::symlink_metadata(path))?;
    Ok(Stamp(data.modified()?, data.len(), system::number(&data)))
}

/// Locks the file for this process and for whoever inherits it. False if somebody else has it.
pub fn try_lock(file: &File) -> io::Result<bool> {
    taken(file.try_lock())
}

fn taken(result: Result<(), TryLockError>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Whether some process has the file locked. The system frees a lock when its process dies.
pub fn is_locked(path: &Path) -> io::Result<bool> {
    let file = match open(File::options().read(true), path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    Ok(!taken(file.try_lock_shared())?)
}
