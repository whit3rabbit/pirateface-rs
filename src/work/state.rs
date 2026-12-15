//! A work lane's private files next to the key file: the saved lease (`work-lease[-NAME].json`), the
//! file and piece progress (`work-files[-NAME].json` and `.blocks`), and the lock that keeps two workers
//! off one lane (`work-lock[-NAME].lock`). Names match the Python client's, so the two share a lane.

use std::fs::File;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::errors::{WorkError, WorkResult};
use super::job::{Job, job_problem, py_type};
use crate::util::atomic::{private_dir, write_bytes};

/// Validate a worker `--name`: 1 to 24 ASCII letters, digits, dots, underscores or hyphens.
pub fn validate_name(value: &str) -> Result<(), String> {
    let ok = (1..=24).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err("use 1 to 24 letters, digits, dots, underscores or hyphens".into())
    }
}

/// One worker's files: a folder and the optional --name that keeps lanes apart.
#[derive(Debug, Clone)]
pub struct Lane {
    pub dir: PathBuf,
    pub name: Option<String>,
}

impl Lane {
    /// The lane for `name` next to the key file, where the Python client keeps it.
    pub fn beside_key(name: Option<String>) -> Self {
        let key = crate::account::key_file();
        let dir = key
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Lane { dir, name }
    }

    fn path(&self, kind: &str, suffix: &str) -> PathBuf {
        let name = self.name.as_deref().map(|n| format!("-{n}"));
        self.dir
            .join(format!("work-{kind}{}{suffix}", name.unwrap_or_default()))
    }

    /// The saved lease, for recovery messages.
    pub fn lease_path(&self) -> PathBuf {
        self.path("lease", ".json")
    }

    pub fn files_path(&self) -> PathBuf {
        self.path("files", ".json")
    }

    pub fn blocks_path(&self) -> PathBuf {
        self.path("files", ".blocks")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.path("lock", ".lock")
    }

    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or("default")
    }
}

/// Write JSON atomically, readable by this user only, in a folder only this user can open.
pub fn write_json(path: &Path, value: &Value) -> WorkResult<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut data = serde_json::to_vec(value).map_err(|e| WorkError::Local(e.to_string()))?;
    data.push(b'\n');
    private_dir(dir)
        .and_then(|()| write_bytes(path, &data, Some(0o600)))
        .map_err(|e| WorkError::Local(e.to_string()))
}

fn remove(path: &Path) -> WorkResult<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(WorkError::Local(format!("{}: {e}", path.display())))
        }
        _ => Ok(()),
    }
}

/// Remove the saved piece checkpoint (progress and block hashes). The lease is left alone.
pub fn clear_files(lane: &Lane) -> WorkResult<()> {
    remove(&lane.files_path())?;
    remove(&lane.blocks_path())
}

/// Delete the saved lease and, when asked, its file and piece progress.
pub fn clear(lane: &Lane, files: bool) -> WorkResult<()> {
    remove(&lane.lease_path())?;
    if files {
        clear_files(lane)?;
    }
    Ok(())
}

pub fn save(lane: &Lane, job: &Job) -> WorkResult<()> {
    write_json(
        &lane.lease_path(),
        &json!({"leaseId": job.lease_id, "job": job.raw}),
    )
}

/// What is wrong with a saved lease, or None when it has the shape the worker indexes.
fn problem(state: &Value) -> Option<String> {
    let Value::Object(s) = state else {
        return Some(format!("the body is {}, not an object", py_type(state)));
    };
    let Some(lease) = s
        .get("leaseId")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
    else {
        return Some("it has no string leaseId".into());
    };
    let job = match s.get("job") {
        Some(j @ Value::Object(_)) => j,
        _ => return Some("job is missing or not an object".into()),
    };
    let strings = ["leaseId", "revision"]
        .iter()
        .all(|f| job.get(*f).is_some_and(Value::is_string));
    if strings && job["leaseId"].as_str() != Some(lease) {
        return Some("job.leaseId does not match the saved leaseId".into());
    }
    job_problem(job)
}

/// The saved lease, or None. An unreadable or malformed one is an error that names the file: the
/// user removes it, nothing here guesses.
pub fn load(lane: &Lane) -> Result<Option<Job>, String> {
    let path = lane.lease_path();
    if !path.exists() {
        return Ok(None);
    }
    let state: Value = std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        .map_err(|e| format!("could not read saved work lease at {}: {e}", path.display()))?;
    if let Some(p) = problem(&state) {
        return Err(format!(
            "saved work lease at {} is invalid ({p}); remove it to start fresh",
            path.display()
        ));
    }
    Job::parse(&state["job"]).map(Some)
}

/// An exclusive claim on a lane, held until dropped. The lock file stays on disk: unlinking a locked
/// file lets another process lock a new file at the same path.
pub struct LaneLock {
    _file: File,
}

pub enum LockError {
    Held,
    Io(String),
}

pub fn lock(lane: &Lane) -> Result<LaneLock, LockError> {
    use fs4::FileExt;
    let path = lane.lock_path();
    let io = |e: std::io::Error| LockError::Io(format!("{}: {e}", path.display()));
    private_dir(&lane.dir).map_err(|e| LockError::Io(e.to_string()))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(&path).map_err(io)?;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(LaneLock { _file: file }),
        Err(fs4::TryLockError::WouldBlock) => Err(LockError::Held),
        Err(fs4::TryLockError::Error(e)) => Err(io(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane(dir: &Path, name: Option<&str>) -> Lane {
        Lane {
            dir: dir.to_path_buf(),
            name: name.map(str::to_owned),
        }
    }

    #[test]
    fn names_match_the_python_client() {
        let l = lane(Path::new("/k"), Some("t"));
        assert_eq!(l.lease_path(), Path::new("/k/work-lease-t.json"));
        assert_eq!(l.blocks_path(), Path::new("/k/work-files-t.blocks"));
        assert_eq!(
            lane(Path::new("/k"), None).lock_path(),
            Path::new("/k/work-lock.lock")
        );
    }

    #[test]
    fn a_second_lock_on_one_lane_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let l = lane(dir.path(), Some("x"));
        let held = lock(&l).ok().expect("first lock");
        assert!(matches!(lock(&l), Err(LockError::Held)));
        assert!(lock(&lane(dir.path(), Some("y"))).is_ok());
        drop(held);
        assert!(lock(&l).is_ok());
    }

    #[test]
    fn malformed_leases_name_the_problem() {
        let dir = tempfile::tempdir().expect("tempdir");
        let l = lane(dir.path(), None);
        std::fs::write(l.lease_path(), b"[1]").expect("write");
        let e = load(&l).expect_err("refused");
        assert!(
            e.contains("is invalid (the body is list, not an object); remove it"),
            "{e}"
        );
        let rev = "0123456789abcdef0123456789abcdef01234567";
        let bad = json!({"leaseId": "a", "job": {"leaseId": "b", "revision": rev, "repoId": "o/n", "files": []}});
        std::fs::write(l.lease_path(), bad.to_string()).expect("write");
        let e = load(&l).expect_err("refused");
        assert!(
            e.contains("job.leaseId does not match the saved leaseId"),
            "{e}"
        );
    }
}
