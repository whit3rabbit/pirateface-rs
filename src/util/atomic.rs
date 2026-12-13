//! One way to write a file atomically: a temp file in the destination folder, fsync, then a rename.
//! A crash or a full disk leaves no half-written file behind.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use tempfile::NamedTempFile;

use crate::error::{IoContext, Result};

fn temp_in(dest: &Path) -> Result<NamedTempFile> {
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir).at(dir)?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".part")
        .tempfile_in(dir)
        .at(dir)
}

fn finish(tmp: NamedTempFile, dest: &Path, mode: Option<u32>) -> Result<()> {
    tmp.as_file().sync_all().at(tmp.path())?;
    set_mode(tmp.path(), mode.unwrap_or(0o644))?;
    tmp.persist(dest)
        .map_err(|e| crate::error::Error::io(dest, e.error))?;
    Ok(())
}

/// Permission bits on Unix; a no-op elsewhere.
pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).at(path)?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// Write `data` to `dest` atomically. `mode`: permission bits for the final file (default 0o644).
pub fn write_bytes(dest: &Path, data: &[u8], mode: Option<u32>) -> Result<()> {
    let mut tmp = temp_in(dest)?;
    // Restrict before writing, so a secret is never briefly world-readable.
    if let Some(m) = mode {
        set_mode(tmp.path(), m)?;
    }
    tmp.write_all(data).at(tmp.path())?;
    finish(tmp, dest, mode)
}

/// Copy `src` to `dest` atomically, feeding every chunk to `observe` (used to hash while copying).
pub fn copy_with(src: &Path, dest: &Path, mut observe: impl FnMut(&[u8])) -> Result<u64> {
    let mut input = File::open(src).at(src)?;
    let mut tmp = temp_in(dest)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(crate::error::Error::io(src, e)),
        };
        observe(&buf[..n]);
        tmp.write_all(&buf[..n]).at(tmp.path())?;
        total += n as u64;
    }
    finish(tmp, dest, None)?;
    Ok(total)
}

/// Create a directory (and parents) that only this user can read.
pub fn private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).at(path)?;
    set_mode(path, 0o700)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a/b/file.txt");
        write_bytes(&dest, b"hello", Some(0o600)).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"hello");
        // No temp files left behind.
        assert_eq!(fs::read_dir(dest.parent().unwrap()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn copy_observes_every_byte() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::write(&src, vec![7u8; 3 << 20]).unwrap();
        let mut seen = 0usize;
        let n = copy_with(&src, &dir.path().join("dst"), |c| seen += c.len()).unwrap();
        assert_eq!((n, seen), (3 << 20, 3 << 20));
    }
}
