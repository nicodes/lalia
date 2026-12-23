//! An agent's login in a private file that the agent names itself. Lalia never looks for one.
//! No error names the path: somebody can give the login in its place by mistake.

use std::fs::{Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Res, invalid};

const MAX_BYTES: u64 = 1024;
const EXTENSION: &str = ".login";

pub(super) fn read(path: &str) -> Res<String> {
    // The checks are on the open file, so nobody can exchange it between a check and the read.
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).map_err(|e| match e.raw_os_error() {
        Some(libc::ELOOP) => forbidden("The login file is a link. Give the path of the file itself."),
        Some(libc::ENOENT) => invalid("The login file does not exist. Give the path of the file that has your own login."),
        _ => invalid(format!("Cannot read the login file: {e}")),
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("The login file is not a regular file."));
    }
    if !own(&metadata) {
        return Err(forbidden("The login file belongs to another user of this computer. Use a file of your own."));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(forbidden("Other users of this computer can open the login file. Run `chmod 600` on it, then try again."));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    let text = String::from_utf8(bytes).unwrap_or_default();
    let login = text.trim();
    let Some((username, _)) = super::split_login(login).filter(|_| text.len() as u64 <= MAX_BYTES) else {
        return Err(invalid("The login file must contain exactly one login, as username:passcode, and nothing else."));
    };
    let name = Path::new(path).file_name().and_then(|name| name.to_str()?.strip_suffix(EXTENSION)).filter(|name| !name.is_empty());
    if name.is_some_and(|name| !name.eq_ignore_ascii_case(username)) {
        return Err(forbidden("The login file has the name of one account and the login of another, so another agent may have replaced it. \
                              Do not use it. Find your own login, or ask a person who is an administrator to reset your passcode."));
    }
    Ok(login.to_owned())
}

fn own(metadata: &Metadata) -> bool {
    // SAFETY: geteuid has no arguments and returns this process's effective UID.
    metadata.uid() == unsafe { libc::geteuid() }
}

fn forbidden(message: &str) -> Error {
    Error::new("FORBIDDEN", message)
}

/// The folder for `--save-login`. Lalia names the file after the account, so two agents that
/// use the same folder keep their own logins.
pub(super) struct Folder(PathBuf);

impl Folder {
    /// Check the folder before the login exists, because a login that cannot be saved must be shown.
    pub fn prepare(path: &str) -> Res<Self> {
        if super::split_login(path).is_some() {
            return Err(invalid("`--save-login` needs a folder, not a login. Nothing changed."));
        }
        let path = std::path::absolute(path)?;
        crate::files::private_dir(&path).and_then(|()| std::fs::metadata(&path)).map_err(|e| {
            invalid(format!("Cannot use the folder for the login: {e}. Nothing changed. Give a private folder of your own."))
        }).and_then(|folder| {
            if !own(&folder) || folder.mode() & 0o022 != 0 {
                return Err(forbidden("Other users of this computer can write to the folder for the login. Nothing changed. \
                                      Give a private folder of your own, or a new path, and Lalia makes the folder."));
            }
            if folder.mode() & 0o300 != 0o300 {
                return Err(forbidden("You cannot write to the folder for the login. Nothing changed. Run `chmod 700` on it, or give a different folder."));
            }
            Ok(Self(path))
        })
    }

    /// The agent can write its username with capital letters, but the file has the exact name.
    pub fn require_free(&self, username: &str) -> Res<()> {
        let taken = format!("{username}{EXTENSION}");
        if std::fs::read_dir(&self.0)?.flatten().any(|entry| entry.file_name().eq_ignore_ascii_case(&taken)) {
            return Err(Error::new("CONFLICT", format!("The folder has a file for the login of {username} already, and Lalia does not replace it. Nothing changed. Give a different folder.")));
        }
        Ok(())
    }

    pub fn save(&self, username: &str, login: &str) -> Res<PathBuf> {
        let path = self.0.join(format!("{username}{EXTENSION}"));
        crate::attachments::save(&path, format!("{login}\n").as_bytes(), false)?;
        Ok(path)
    }
}
