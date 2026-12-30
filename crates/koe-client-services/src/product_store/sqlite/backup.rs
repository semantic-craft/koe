//! Logical data only. No SQLite schema, page slack, FTS data or provider
//! bindings are accepted from an archive. Rebuild them in a fresh database.
use super::*;
use crate::product_store::WORKSPACE_DB_FILE;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    id: String,
    version: i64,
    members: String,
    manual: Option<String>,
    edition: Option<String>,
    progress: Option<String>,
}

impl SqliteBackend {
    pub(in crate::product_store) fn library_snapshot(
        directory: &Path,
        revision: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), StoreError> {
        let db = Self::open_readonly(&directory.join(WORKSPACE_DB_FILE))?;
        // One WAL read transaction for records, items, memberships and editions.
        let tx = db.conn.unchecked_transaction().map_err(map_open_error)?;
        let workspace = db.load_workspace()?;
        if workspace.revision() != revision || workspace.has_pending_work() {
            return Err(invalid("录音库仍在变化，请在处理完成后备份"));
        }
        let mut stmt = tx
            .prepare(
                "SELECT note_id,input_version,members_json,manual_json,edition_json,progress_json
             FROM voice_notes ORDER BY note_id",
            )
            .map_err(map_open_error)?;
        let notes = stmt
            .query_map([], |row| {
                Ok(Note {
                    id: row.get(0)?,
                    version: row.get(1)?,
                    members: row.get(2)?,
                    manual: row.get(3)?,
                    edition: row.get(4)?,
                    progress: row.get(5)?,
                })
            })
            .map_err(map_open_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_open_error)?;
        drop(stmt);
        tx.commit().map_err(map_open_error)?;
        let notes = serde_json::to_vec(&notes).map_err(|_| invalid("无法序列化分段录音"))?;
        Ok((codec::encode_workspace(&workspace, false)?, notes))
    }

    pub(in crate::product_store) fn restore_library_notes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), StoreError> {
        let notes: Vec<Note> =
            serde_json::from_slice(bytes).map_err(|_| invalid("备份中的分段录音格式无效"))?;
        let tx = self.conn.transaction().map_err(map_write_error)?;
        for note in notes {
            if note.version <= 0 {
                return Err(invalid("备份中的分段录音版本无效"));
            }
            for raw in [&note.manual, &note.edition, &note.progress]
                .into_iter()
                .flatten()
            {
                let _: serde_json::Value =
                    serde_json::from_str(raw).map_err(|_| invalid("分段录音内容无效"))?;
            }
            tx.execute(
                "INSERT INTO voice_notes(note_id,input_version,members_json,manual_json,edition_json,progress_json)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![note.id,note.version,note.members,note.manual,note.edition,note.progress],
            ).map_err(map_write_error)?;
        }
        sqlite_fts::edition_search::rebuild(&tx)?;
        tx.commit().map_err(map_write_error)
    }
}
