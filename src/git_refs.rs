//! Only reads Git metadata. Never invokes Git or interprets repository configuration.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::files::open_at_read;

const SMALL_FILE: u64 = 4096;
const PACKED_REFS: u64 = 16 * 1024 * 1024;

pub(crate) struct Repository {
    pub common: PathBuf,
    pub checkout: PathBuf,
    pub device: i64,
    pub inode: i64,
}

pub(crate) enum Commit {
    Current(String),
    BranchMissing,
    RepoMissing,
    Unresolved,
}

fn invalid_metadata() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn open(path: &Path, directory: bool) -> io::Result<File> {
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | if directory { libc::O_DIRECTORY } else { 0 };
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

fn bounded(file: File, max: u64) -> io::Result<String> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max {
        return Err(invalid_metadata());
    }
    let mut text = String::new();
    file.take(max + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max {
        return Err(invalid_metadata());
    }
    Ok(text)
}

fn file_in(directory: &File, name: &str, max: u64) -> io::Result<Option<String>> {
    match open_at_read(directory, name.as_ref(), false) {
        Ok(file) => bounded(file, max).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn repository(path: &Path) -> io::Result<Repository> {
    let path = path.canonicalize()?;
    if !path.is_dir() {
        return Err(invalid_metadata());
    }
    for checkout in path.ancestors() {
        let dotgit = checkout.join(".git");
        let git_dir = match fs::symlink_metadata(&dotgit) {
            Ok(meta) if meta.is_dir() => dotgit,
            Ok(meta) if meta.is_file() => {
                let pointer = bounded(open(&dotgit, false)?, SMALL_FILE)?;
                let gitdir = pointer.strip_prefix("gitdir: ").ok_or_else(invalid_metadata)?.trim_end_matches(['\r', '\n']);
                if gitdir.is_empty() || gitdir.contains(['\r', '\n']) {
                    return Err(invalid_metadata());
                }
                checkout.join(gitdir).canonicalize()?
            }
            Ok(_) => return Err(invalid_metadata()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if checkout.join("HEAD").is_file() && checkout.join("objects").is_dir() {
                    checkout.to_owned()
                } else {
                    continue;
                }
            }
            Err(e) => return Err(e),
        };
        let git_dir = git_dir.canonicalize()?;
        let directory = open(&git_dir, true)?;
        let common = match file_in(&directory, "commondir", SMALL_FILE)? {
            Some(pointer) => {
                let pointer = pointer.trim_end_matches(['\r', '\n']);
                if pointer.is_empty() || pointer.contains(['\r', '\n']) {
                    return Err(invalid_metadata());
                }
                git_dir.join(pointer).canonicalize()?
            }
            None => git_dir.clone(),
        };
        let root = open(&common, true)?;
        let head = file_in(&root, "HEAD", SMALL_FILE)?.ok_or_else(invalid_metadata)?;
        if !head.starts_with("ref: refs/") && object_id(&head).is_none() {
            return Err(invalid_metadata());
        }
        let checkout = if common.file_name().is_some_and(|name| name == ".git") {
            common.parent().expect("canonical .git directory has a parent").to_owned()
        } else if common == git_dir {
            checkout.to_owned()
        } else {
            common.clone()
        };
        let meta = root.metadata()?;
        return Ok(Repository { common, checkout, device: meta.dev() as i64, inode: meta.ino() as i64 });
    }
    Err(io::Error::from(io::ErrorKind::NotFound))
}

pub(crate) fn valid_branch(branch: &str) -> bool {
    !branch.is_empty() && branch != "@" && !branch.starts_with('-') && !branch.ends_with('.') &&
        !branch.contains("..") && !branch.contains("@{") &&
        !branch.bytes().any(|b| b <= b' ' || b == 127 || b"~^:?*[\\\\".contains(&b)) &&
        branch.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn object_id(text: &str) -> Option<String> {
    let text = text.trim_end_matches(['\r', '\n']);
    ((text.len() == 40 || text.len() == 64) && text.bytes().all(|b| b.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase())
}

fn loose(root: &File, reference: &str) -> io::Result<Option<String>> {
    let mut parts = reference.split('/').peekable();
    let mut directory = root.try_clone()?;
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return file_in(&directory, part, SMALL_FILE);
        }
        match open_at_read(&directory, part.as_ref(), true) {
            Ok(child) => directory = child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

fn read_branch(root: &File, branch: &str) -> io::Result<Option<String>> {
    match open_at_read(root, "reftable".as_ref(), true) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(invalid_metadata()),
    }
    let mut reference = format!("refs/heads/{branch}");
    for _ in 0..5 {
        if let Some(value) = loose(root, &reference)? {
            if let Some(id) = object_id(&value) {
                return Ok(Some(id));
            }
            let target = value.trim_end_matches(['\r', '\n']).strip_prefix("ref: refs/heads/")
                .filter(|branch| valid_branch(branch)).ok_or_else(invalid_metadata)?;
            reference = format!("refs/heads/{target}");
        } else {
            let packed = file_in(root, "packed-refs", PACKED_REFS)?.unwrap_or_default();
            return packed.lines().filter(|line| !line.starts_with(['#', '^']))
                .filter_map(|line| line.split_once(' ')).find(|(_, name)| *name == reference)
                .map(|(id, _)| object_id(id).ok_or_else(invalid_metadata)).transpose();
        }
    }
    Err(invalid_metadata())
}

pub(crate) fn commit(common: &Path, device: i64, inode: i64, branch: &str) -> Commit {
    if !valid_branch(branch) {
        return Commit::Unresolved;
    }
    if !common.canonicalize().is_ok_and(|current| current == common) {
        return Commit::RepoMissing;
    }
    let bound = open(common, true).and_then(|root| {
        let meta = root.metadata()?;
        Ok((meta.dev() as i64 == device && meta.ino() as i64 == inode).then_some(root))
    });
    let Ok(Some(root)) = bound else { return Commit::RepoMissing };
    match read_branch(&root, branch) {
        Ok(Some(id)) => Commit::Current(id),
        Ok(None) => Commit::BranchMissing,
        Err(_) => Commit::Unresolved,
    }
}
