//! Loading and atomic saving. Owned by the `editor` builder. OS-independent std::fs only.

use super::buffer::Buffer;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Write the buffer to `path` atomically: write a temp file in the same directory
/// (".name.quire-XXXX"), fsync it, copy the old file's permissions, rename over `path`,
/// fsync the directory. Follows a symlink at `path` (writes the target). On error the
/// original file is untouched and the temp file is removed.
pub fn save_atomic(path: &Path, buf: &Buffer) -> io::Result<()> {
    write_atomic(path, buf.chunks().map(str::as_bytes))
}

/// save_atomic for any sequence of byte chunks (also used for plain strings).
pub fn write_atomic<'a>(path: &Path, chunks: impl Iterator<Item = &'a [u8]>) -> io::Result<()> {
    let target = resolve_symlinks(path)?;
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy()
        .into_owned();
    let old_meta = fs::metadata(&target).ok();

    // Create a fresh temp file; retry a few names if one exists.
    let mut tries = 0u32;
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(".{name}.quire-{:08x}", temp_suffix(tries)));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 16 => tries += 1,
            Err(e) => return Err(e),
        }
    };
    let res = (|| {
        for c in chunks {
            file.write_all(c)?;
        }
        file.flush()?;
        if let Some(m) = &old_meta {
            file.set_permissions(m.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
        sync_dir(&dir);
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// Follow symlinks at `path` (relative links resolve against the link's directory).
/// A missing final target is fine (a dangling link creates the target).
fn resolve_symlinks(path: &Path) -> io::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                let t = fs::read_link(&p)?;
                p = if t.is_absolute() { t } else { p.parent().unwrap_or(Path::new("")).join(t) };
            }
            _ => return Ok(p),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

fn temp_suffix(n: u32) -> u32 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    t ^ std::process::id().rotate_left(16) ^ n.wrapping_mul(0x9e37_79b9)
}

/// fsync the directory so the rename is durable (best effort; not possible everywhere).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Modification time + size of a file, to tell our own saves from external changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Stamp {
    pub mtime_ns: i128,
    pub len: u64,
}

pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let mtime_ns = {
        use std::os::unix::fs::MetadataExt;
        m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128
    };
    #[cfg(not(unix))]
    let mtime_ns = match m.modified().ok()?.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    Some(Stamp { mtime_ns, len: m.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mded-file-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn leftovers(d: &Path) -> Vec<String> {
        fs::read_dir(d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".quire-"))
            .collect()
    }

    #[test]
    fn save_new_and_overwrite() {
        let d = tmpdir("basic");
        let p = d.join("a.md");
        save_atomic(&p, &Buffer::new("one")).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "one");
        let s1 = stamp(&p).unwrap();
        assert_eq!(s1.len, 3);
        save_atomic(&p, &Buffer::new(&"x".repeat(100_000))).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap().len(), 100_000);
        assert_ne!(stamp(&p).unwrap(), s1);
        assert!(leftovers(&d).is_empty());
        assert!(stamp(&d.join("missing")).is_none());
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_follows_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("perm");
        let real = d.join("real.md");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let link = d.join("link.md");
        std::os::unix::fs::symlink("real.md", &link).unwrap();
        save_atomic(&link, &Buffer::new("new")).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        assert!(leftovers(&d).is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failure_leaves_original() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("fail");
        let p = d.join("a.md");
        fs::write(&p, "keep me").unwrap();
        // A read-only directory: the temp file cannot be created.
        fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
        let r = save_atomic(&p, &Buffer::new("lost"));
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        // Root ignores directory permissions; only check when the write was refused.
        if r.is_err() {
            assert_eq!(fs::read_to_string(&p).unwrap(), "keep me");
        }
        assert!(leftovers(&d).is_empty());
        // Renaming onto a directory fails after the temp file was written: it is removed.
        let sub = d.join("sub.md");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("x"), "x").unwrap();
        assert!(save_atomic(&sub, &Buffer::new("data")).is_err());
        assert!(leftovers(&d).is_empty());
        assert_eq!(fs::read_to_string(&p).unwrap(), "keep me");
        fs::remove_dir_all(&d).unwrap();
    }
}
