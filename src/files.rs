//! Everything Lalia keeps on disk: LALIA_HOME, private files and migration cleanup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{Error, Res, internal, not_found};

pub struct Home(pub PathBuf);

impl Home {
    pub fn from_env() -> Res<Self> {
        let path = match std::env::var_os("LALIA_HOME").filter(|v| !v.is_empty()) {
            Some(path) => std::path::absolute(path)?,
            None => PathBuf::from(std::env::var_os("HOME").ok_or_else(|| internal("Set HOME or LALIA_HOME."))?).join(".lalia"),
        };
        Ok(Self(path))
    }

    pub fn create(&self) -> Res<()> {
        private_dir(&self.0)?;
        // An existing directory may have been made with looser permissions.
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    pub fn database(&self) -> PathBuf {
        self.0.join("lalia.db")
    }
    pub fn daemon(&self) -> PathBuf {
        self.0.join("daemon.json")
    }
    pub fn lock(&self) -> PathBuf {
        self.0.join("daemon.lock")
    }
    pub fn log(&self) -> PathBuf {
        self.0.join("daemon.log")
    }
    /// Proves to the daemon that the caller can read LALIA_HOME.
    pub fn control(&self) -> PathBuf {
        self.0.join("control.token")
    }

    /// Recovery runs locally, with private files and the daemon's exclusive lock.
    pub fn recovery_lock(&self) -> Res<File> {
        // SAFETY: geteuid has no arguments and returns this process's effective UID.
        let uid = unsafe { libc::geteuid() };
        let owned = |m: &fs::Metadata| m.uid() == uid && m.mode() & 0o077 == 0;
        let metadata = |path: &Path| fs::symlink_metadata(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => not_found("Local Lalia database"),
            _ => e.into(),
        });
        let directory = metadata(&self.0)?;
        if !directory.is_dir() || !owned(&directory) {
            return Err(Error::new("FORBIDDEN", "Recovery requires a private LALIA_HOME owned by this OS user."));
        }
        let db = metadata(&self.database())?;
        if !db.is_file() || !owned(&db) {
            return Err(Error::new("FORBIDDEN", "Recovery requires a private database owned by this OS user."));
        }
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.lock())?;
        let meta = lock.metadata()?;
        if !meta.is_file() || !owned(&meta) {
            return Err(Error::new("FORBIDDEN", "Recovery requires a private lock file owned by this OS user."));
        }
        if lock.try_lock().is_err() {
            return Err(Error::new("CONFLICT", "Stop the local daemon and finish any other recovery before recovering the administrator."));
        }
        Ok(lock)
    }
    fn legacy_profiles(&self) -> Res<Option<PathBuf>> {
        let dir = self.0.join("profiles");
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => Ok(Some(dir)),
            Ok(_) => Err(Error::new("FORBIDDEN", "The legacy profiles path is not a directory.")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn remove_legacy_profile(&self, name: &str) -> Res<()> {
        if let Some(dir) = self.legacy_profiles()? {
            match fs::remove_file(dir.join(format!("{}.json", name.to_ascii_lowercase()))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            remove_empty_profiles(&dir)?;
        }
        Ok(())
    }

    pub fn finish_migration(&self, admins: &[Value], include_admins: bool) -> Res<usize> {
        let Some(dir) = self.legacy_profiles()? else { return Ok(0) };
        let mut removed = 0;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str().and_then(|name| name.strip_suffix(".json")) else { continue };
            if !entry.file_type()?.is_file() || (!include_admins && admins.iter().any(|admin| {
                admin.as_str().is_some_and(|admin| admin.eq_ignore_ascii_case(name))
            })) {
                continue;
            }
            fs::remove_file(entry.path())?;
            removed += 1;
        }
        remove_empty_profiles(&dir)?;
        Ok(removed)
    }
}

fn remove_empty_profiles(dir: &Path) -> io::Result<()> {
    match fs::remove_dir(dir) {
        Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => Ok(()),
        result => result,
    }
}

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Create an empty file only its owner can read, failing if it exists.
pub fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

/// Open or create a file only its owner can read.
pub fn open_private(path: &Path, append: bool) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).append(append).create(true).truncate(false).mode(0o600).open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Open one component relative to a directory, without following links or blocking on a FIFO.
pub(crate) fn open_at_read(directory: &File, component: &std::ffi::OsStr, is_directory: bool) -> io::Result<File> {
    let name = std::ffi::CString::new(component.as_bytes())?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    if is_directory {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: both arguments remain live for the call; a successful open returns a new descriptor.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Parse a short JSON file, and say when it was written.
pub(crate) fn small_json(file: File) -> Option<(serde_json::Value, chrono::DateTime<chrono::Utc>)> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(file, 64 * 1024 + 1), &mut bytes).ok()?;
    Some((serde_json::from_slice(&bytes).ok()?, metadata.modified().ok()?.into()))
}

/// Replace a private file in one step, so a reader never sees half of it.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    let result = (|| {
        let mut file = create_new(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
