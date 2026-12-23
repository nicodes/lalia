use super::*;
use crate::attachments::{Upload, media_type};

const METADATA: &str = "json_object('id', id, 'name', name, 'type', type, 'size', size, 'redacted_at', redacted_at)";

pub(super) fn list(ctx: &Ctx, kind: &str, id: i64) -> Res<Value> {
    let records: String = ctx.tx.query_row(
        &format!("SELECT json_group_array({METADATA} ORDER BY id) FROM attachments WHERE kind = ?1 AND item_id = ?2"),
        params![kind, id], |r| r.get(0),
    )?;
    serde_json::from_str(&records).map_err(internal)
}

impl Ctx<'_> {
    pub(super) fn attach(&mut self, kind: &str, id: i64) -> Res<()> {
        for file in std::mem::take(&mut self.uploads) {
            self.tx.execute("INSERT INTO file_content (digest, bytes) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                params![file.digest, file.bytes])?;
            self.tx.execute("INSERT INTO attachments (kind, item_id, name, type, size, digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![kind, id, file.name, media_type(&file.bytes), file.bytes.len() as i64, file.digest])?;
        }
        Ok(())
    }
}

impl Store {
    pub(crate) fn download(&self, token: Option<&str>, id: i64) -> Res<(String, String, Vec<u8>)> {
        let mut db = self.db();
        let tx = db.transaction()?;
        authenticate(&tx, token, Utc::now())?;
        let file = tx.query_row("SELECT a.name, a.type, f.bytes FROM attachments a
            JOIN file_content f ON f.digest = a.digest WHERE a.id = ?1", [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?.ok_or_else(|| not_found(format!("File {id}")))?;
        tx.commit()?;
        Ok(file)
    }
}

pub(super) fn redact(ctx: &mut Ctx, id: i64) -> Res<Value> {
    let digest: Option<Vec<u8>> = ctx.tx.query_row("SELECT digest FROM attachments WHERE id = ?1", [id], |r| r.get(0))
        .optional()?.ok_or_else(|| not_found(format!("File {id}")))?;
    let count = redact_content(ctx, digest.into_iter())?;
    if count > 0 {
        ctx.emit(json!({ "type": "redacted" }));
    }
    // Retry cleanup even if a reader made the first attempt incomplete.
    ctx.scrub = true;
    Ok(json!({ "kind": "file", "id": id, "files_redacted": count, "notifications_redacted": 0, "erased_from_disk": false }))
}

pub(super) fn redact_post(ctx: &Ctx, kind: &str, id: i64) -> Res<usize> {
    let digests = ctx.tx.prepare("SELECT DISTINCT digest FROM attachments WHERE kind = ?1 AND item_id = ?2 AND digest IS NOT NULL")?
        .query_map(params![kind, id], |r| r.get(0))?.collect::<Result<Vec<Vec<u8>>, _>>()?;
    redact_content(ctx, digests.into_iter())
}

fn redact_content(ctx: &Ctx, digests: impl Iterator<Item = Vec<u8>>) -> Res<usize> {
    let mut count = 0;
    for digest in digests {
        count += ctx.tx.execute("UPDATE attachments SET redacted_at = ?1, name = ?2, digest = NULL WHERE digest = ?3",
            params![ctx.now, search::ERASED, digest])?;
        ctx.tx.execute("DELETE FROM file_content WHERE digest = ?1", [digest])?;
    }
    Ok(count)
}

const FILE_FIELDS: [&str; 2] = ["files", "comment_files"];

pub(super) fn retry_snapshot(result: &Value) -> String {
    if !FILE_FIELDS.iter().any(|field| result[field].as_array().is_some_and(|files| !files.is_empty())) {
        return result.to_string();
    }
    let mut stored = result.clone();
    for field in FILE_FIELDS {
        let Some(files) = stored.get_mut(field).and_then(Value::as_array_mut) else { continue };
        for file in files {
            *file = json!({ "id": file["id"] });
        }
    }
    stored.to_string()
}

pub(super) fn replay(ctx: &Ctx, result: &mut Value) -> Res<()> {
    for field in FILE_FIELDS {
        let Some(files) = result.get_mut(field).and_then(Value::as_array_mut) else { continue };
        let mut select = ctx.tx.prepare_cached(&format!("SELECT {METADATA} FROM attachments WHERE id = ?1"))?;
        for file in files {
            if let Some(id) = file["id"].as_i64() {
                let metadata: String = select.query_row([id], |r| r.get(0))?;
                *file = serde_json::from_str(&metadata).map_err(internal)?;
            }
        }
    }
    Ok(())
}

pub(super) fn fingerprint(uploads: &[Upload]) -> Value {
    json!(uploads.iter().map(|file| json!({ "name": file.name, "digest": file.digest })).collect::<Vec<_>>())
}
