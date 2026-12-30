//! One wire format for borrowed output, stored prose and metadata-only reads.
use super::{invalid, StoreError};
use koe_engine::product::{EditedNote, RecordWriting, SummaryDraft};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WritingDto<T> {
    revision: u64,
    edited: Option<WritingBody<T>>,
    draft: Option<WritingBody<T>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WritingBody<T> {
    version: u64,
    whole: bool,
    text: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
}

impl<T> WritingDto<T> {
    pub(super) fn draft_version(&self) -> Option<(bool, u64)> {
        self.draft.as_ref().map(|d| (d.whole, d.version))
    }

    pub(super) fn has_edit(&self) -> bool {
        self.edited.is_some()
    }
}

pub(super) fn writing_ref(writing: &RecordWriting) -> Option<WritingDto<&str>> {
    if writing.revision == 0 && writing.edited.is_none() && writing.draft.is_none() {
        return None;
    }
    Some(WritingDto {
        revision: writing.revision,
        edited: writing.edited.as_ref().map(|e| WritingBody {
            version: e.input_version,
            whole: e.whole,
            text: e.text.as_str(),
            id: None,
        }),
        draft: writing.draft.as_ref().map(|d| WritingBody {
            version: d.input_version,
            whole: d.whole,
            text: d.minutes_json.as_str(),
            id: Some(d.id),
        }),
    })
}

pub(super) fn decode_writing(raw: Option<WritingDto<String>>) -> Result<RecordWriting, StoreError> {
    let Some(dto) = raw else {
        return Ok(RecordWriting::default());
    };
    let edited = match dto.edited {
        Some(e)
            if e.id.is_some()
                || e.text.trim().is_empty()
                || e.text.len() > 512 * 1024
                || e.text.contains('\0') =>
        {
            return Err(invalid("invalid edited prose"));
        }
        Some(e) => Some(EditedNote {
            input_version: e.version,
            whole: e.whole,
            text: e.text,
        }),
        None => None,
    };
    let draft = match dto.draft {
        Some(d) => Some(SummaryDraft {
            id: d
                .id
                .filter(|&id| id > 0)
                .ok_or_else(|| invalid("invalid summary draft"))?,
            input_version: d.version,
            whole: d.whole,
            minutes_json: d.text,
        }),
        None => None,
    };
    Ok(RecordWriting {
        revision: dto.revision,
        edited,
        draft,
    })
}
