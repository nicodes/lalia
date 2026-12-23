//! The binary upload envelope shared by the CLI and daemon.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Error, Res, invalid};

pub(crate) const CONTENT_TYPE: &str = "application/vnd.lalia.upload";
pub(crate) const FILE_LIMIT: usize = 10 * 1024 * 1024;
const POST_LIMIT: usize = 25 * 1024 * 1024;
// A maximum-length Markdown body can expand several times when encoded as JSON.
const HEADER_LIMIT: usize = 512 * 1024;
const FILE_COUNT: usize = 8;
pub(crate) const REQUEST_LIMIT: usize = 4 + HEADER_LIMIT + POST_LIMIT;

pub(crate) struct Upload {
    pub name: String,
    pub bytes: Vec<u8>,
    pub digest: [u8; 32],
}

impl Upload {
    fn new(name: &str, bytes: Vec<u8>) -> Self {
        let digest = Sha256::digest(&bytes).into();
        Self { name: name.to_owned(), bytes, digest }
    }
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 255 && name != "." && name != ".."
        && !name.contains(['/', '\\']) && !name.chars().any(char::is_control)
}

fn check_file(name: &str, size: usize) -> Res<()> {
    if !valid_name(name) {
        return Err(invalid("An attachment needs a file name of at most 255 bytes without any path or control characters."));
    }
    if size > FILE_LIMIT {
        return Err(invalid(format!("`{name}` exceeds the 10 MiB limit for one file.")).with("argument", "file"));
    }
    Ok(())
}

fn check_count(count: usize) -> Res<()> {
    if !(1..=FILE_COUNT).contains(&count) {
        return Err(invalid("Attach between one and eight files to a post.").with("argument", "file"));
    }
    Ok(())
}

pub(crate) fn encode(args: &Value, paths: &[String]) -> Res<Vec<u8>> {
    check_count(paths.len())?;
    let mut files = Vec::new();
    let mut content = Vec::new();
    for path in paths {
        let name = Path::new(path).file_name().and_then(|name| name.to_str()).unwrap_or_default();
        check_file(name, 0)?;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
        let stat = file.metadata()?;
        if !stat.is_file() {
            return Err(invalid(format!("`{name}` is not a regular file.")).with("argument", "file"));
        }
        check_file(name, usize::try_from(stat.len()).unwrap_or(usize::MAX))?;
        let offset = content.len();
        let remaining = FILE_LIMIT.min(POST_LIMIT - offset);
        file.take((remaining + 1) as u64).read_to_end(&mut content)?;
        let size = content.len() - offset;
        check_file(name, size)?;
        if content.len() > POST_LIMIT {
            return Err(invalid("The files in one post must fit within 25 MiB.").with("argument", "file"));
        }
        files.push(json!({ "name": name, "size": size }));
    }
    let header = serde_json::to_vec(&json!({ "args": args, "files": files })).map_err(crate::error::internal)?;
    if header.len() > HEADER_LIMIT {
        return Err(invalid("The upload header exceeds 512 KiB."));
    }
    let mut request = Vec::with_capacity(4 + header.len() + content.len());
    request.extend_from_slice(&(header.len() as u32).to_be_bytes());
    request.extend_from_slice(&header);
    request.append(&mut content);
    Ok(request)
}

pub(crate) fn decode(body: &[u8]) -> Res<(Value, Vec<Upload>)> {
    let length = body.first_chunk::<4>().map(|prefix| u32::from_be_bytes(*prefix) as usize)
        .filter(|len| *len <= HEADER_LIMIT).ok_or_else(|| invalid("An upload needs a header of at most 512 KiB."))?;
    let (head, mut rest) = body[4..].split_at_checked(length).ok_or_else(|| invalid("The upload header was cut short."))?;
    if rest.len() > POST_LIMIT {
        return Err(invalid("The files in one post must fit within 25 MiB.").with("argument", "file"));
    }
    let mut header: serde_json::Map<String, Value> = serde_json::from_slice(head).map_err(|_| invalid("Send a JSON object as the upload header."))?;
    let args = header.remove("args").filter(Value::is_object).ok_or_else(|| invalid("The upload header needs an args object."))?;
    let files = header.get("files").and_then(Value::as_array).ok_or_else(|| invalid("The upload header needs a files array."))?;
    check_count(files.len())?;
    let mut uploads = Vec::with_capacity(files.len());
    for file in files {
        let name = file["name"].as_str().ok_or_else(|| invalid("Each file needs a name."))?;
        let size = file["size"].as_u64().and_then(|size| usize::try_from(size).ok()).ok_or_else(|| invalid("Each file needs a byte size."))?;
        check_file(name, size)?;
        let (bytes, remaining) = rest.split_at_checked(size).ok_or_else(|| invalid("The upload ended before the declared file size."))?;
        uploads.push(Upload::new(name, bytes.to_vec()));
        rest = remaining;
    }
    if !rest.is_empty() {
        return Err(invalid("The upload contains bytes after the last file."));
    }
    Ok((args, uploads))
}

pub(crate) fn media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

pub(crate) fn disposition(name: &str) -> String {
    use std::fmt::Write;
    let mut value = "attachment; filename*=UTF-8''".to_owned();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) {
            value.push(char::from(byte));
        } else {
            let _ = write!(value, "%{byte:02X}");
        }
    }
    value
}

pub(crate) fn save(path: &Path, bytes: &[u8], overwrite: bool) -> Res<()> {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let temporary = folder.join(format!(".lalia-save-{}", crate::store::secret()));
    let mut file = crate::files::create_new(&temporary)?;
    let written = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if overwrite {
            std::fs::rename(&temporary, path)
        } else {
            // Creating another link to this inode fails if the destination exists.
            std::fs::hard_link(&temporary, path)
        }
    })();
    let _ = std::fs::remove_file(&temporary);
    match written {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(Error::new("CONFLICT", "The destination already exists. Use --overwrite to replace it."))
        }
        result => Ok(result?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(header: &Value, body: &[u8]) -> Vec<u8> {
        let header = header.to_string();
        [&(header.len() as u32).to_be_bytes()[..], header.as_bytes(), body].concat()
    }

    #[test]
    fn checks_the_upload_header_and_exact_file_lengths() {
        assert!(decode(&envelope(&json!(["not a header"]), b"")).is_err());
        assert!(decode(&envelope(&json!({"args": null, "files": [{"name": "log", "size": 2}]}), b"ok")).is_err());
        let header = json!({"args": {"body": "\u{1}".repeat(crate::registry::MAX_TEXT)}, "files": [{"name": "log", "size": 2}]});
        assert!(decode(&envelope(&header, b"x")).is_err());
        assert!(decode(&envelope(&header, b"extra")).is_err());
        let (args, files) = decode(&envelope(&header, b"ok")).unwrap();
        assert_eq!(args["body"].as_str().unwrap().len(), crate::registry::MAX_TEXT);
        assert_eq!(files[0].bytes, b"ok");
    }
}
