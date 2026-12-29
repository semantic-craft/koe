//! Structured meeting minutes grounding validator (`S1..Sn` evidence checks)
//! and prompt/JSON codec.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod commitments;
pub(crate) use commitments::review_actions;
mod assembly;
mod codec;
mod grounding;
mod json;
mod multi_day_rollup;
mod note_blocks;
mod prompt;
#[cfg(test)]
mod tests;

pub use assembly::NoteAssembly;
pub use codec::{
    encode_meeting_minutes_json, parse_meeting_minutes_json, parse_persisted_meeting_minutes_json,
};
#[cfg(test)]
pub(crate) use grounding::{reset_validation_pass_count, validation_pass_count};
pub use grounding::{
    validate_minutes_citations, validate_minutes_grounding, MinutesValidationError,
};
pub use json::{extract_json_object, JsonValue};
pub use multi_day_rollup::{
    build_multi_day_rollup_plan, parse_and_validate_multi_day_rollup, MultiDayCitation,
    MultiDayOpenQuestion, MultiDayRollup, MultiDayRollupError, MultiDayRollupGrounding,
    MultiDayRollupPlan, MultiDayTheme, RollupRecordInput, DEFAULT_ROLLUP_MAX_PROMPT_CHARS,
    MAX_ROLLUP_OPEN_QUESTIONS, MAX_ROLLUP_THEMES, MULTI_DAY_ROLLUP_PROMPT_VERSION,
};
pub use note_blocks::{note_blocks, NoteBlock, NoteLine, NotePart};
pub use prompt::{
    build_meeting_minutes_prompt, build_meeting_minutes_system_prompt,
    format_numbered_transcript_with_marks, MinutesStyle,
};
