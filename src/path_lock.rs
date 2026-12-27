//! Keys for paths whose use the pool keeps apart.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

pub fn resolve(folder: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    let mut keys = Vec::with_capacity(paths.len());
    for path in paths {
        let absolute = folder.join(path);
        let key = canonical(&absolute, 0)
            .map_err(|error| format!("cannot resolve --lock-path {path:?}: {error}"))?;
        let fold_case = case_insensitive(&key);
        let key = key.into_os_string().into_string().map_err(|_| {
            format!("cannot resolve --lock-path {path:?}: its absolute path is not UTF-8")
        })?;
        // A missing component has no on-disk spelling to canonicalize on a case-insensitive volume.
        let key = if fold_case { key.to_lowercase() } else { key };
        keys.push(key);
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

fn canonical(path: &Path, links: usize) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::other("no absolute path"));
    }
    if links == 40 {
        return Err(io::Error::other("too many symbolic links"));
    }
    match fs::canonicalize(path) {
        Ok(real) => return Ok(real),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut whole = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => whole.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                whole.pop();
            }
            Component::Normal(name) => {
                whole.push(name);
                match fs::canonicalize(&whole) {
                    Ok(real) => whole = real,
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        // A dangling link can also name a path that the command will create.
                        if let Ok(target) = fs::read_link(&whole) {
                            whole.pop();
                            whole = canonical(&whole.join(target), links + 1)?;
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    // This also gives a bare Windows root the same prefix as its children.
    match fs::canonicalize(&whole) {
        Ok(real) => Ok(real),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(whole),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "macos")]
fn case_insensitive(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    for ancestor in path.ancestors() {
        let Ok(name) = std::ffi::CString::new(ancestor.as_os_str().as_bytes()) else {
            continue;
        };
        // Query the nearest existing ancestor when the output does not exist yet.
        let result = unsafe { libc::pathconf(name.as_ptr(), libc::_PC_CASE_SENSITIVE) };
        if result >= 0 {
            return result == 0;
        }
    }
    true
}

#[cfg(not(target_os = "macos"))]
fn case_insensitive(_: &Path) -> bool {
    cfg!(windows)
}
