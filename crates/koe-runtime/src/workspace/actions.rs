use crate::KoeRuntime;
use chrono::NaiveDate;
use koe_client_base::write_atomic;
use koe_client_services::product_store::{RecordHeader, RecordQuery};
use koe_engine::product::{
    build_day_timeline, format_day_markdown, format_record_markdown, MarkdownExportOptions,
    ProductRecord, RecordMode, SourcedItem,
};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

fn sanitize_export_filename(title: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "Koe 记录".to_string()
    } else {
        trimmed.chars().take(80).collect()
    }
}

impl KoeRuntime {
    fn live_sourced_items(&self) -> Vec<&SourcedItem> {
        self.store
            .state()
            .items
            .values()
            .filter(|item| {
                item.sources
                    .iter()
                    .any(|s| self.store.resolve_live_source(s).is_ok())
            })
            .collect()
    }

    pub(crate) fn set_record_project(
        &mut self,
        record_id: &str,
        project: Option<&str>,
    ) -> Result<(), String> {
        self.commit_record(record_id, |w| w.set_record_project(record_id, project))?;
        self.notice = Some("已更新项目归类".into());
        Ok(())
    }

    pub(crate) fn promote_record_to_meeting(&mut self, record_id: &str) -> Result<(), String> {
        if self.capture.is_active_mic_record(record_id) {
            return Err("正在录制中的记录暂不可切换模式".into());
        }
        self.commit_record(record_id, |w| w.promote_record_to_meeting(record_id))?;
        self.selection.selected_live_minutes_record = Some(record_id.to_owned());
        self.notice = Some("已转为实时纪要".into());
        Ok(())
    }

    pub(crate) fn batch_set_record_project(
        &mut self,
        record_ids: &[String],
        project: Option<&str>,
    ) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        let live_ids: Vec<String> = record_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty() && seen.insert((*id).to_owned()))
            .filter(|id| self.store.record_header(id).is_some_and(RecordHeader::is_live))
            .map(ToOwned::to_owned)
            .collect();
        if live_ids.is_empty() {
            return Err("请先选择至少一条记录".into());
        }
        let count = live_ids.len();
        self.commit_records(&live_ids, |w| {
            for id in &live_ids {
                w.set_record_project(id, project)?;
            }
            Ok(())
        })?;
        let trimmed = project.map(str::trim).filter(|s| !s.is_empty());
        self.notice = Some(match trimmed {
            Some(name) => format!("已将 {count} 条记录归类到项目「{name}」"),
            None => format!("已将 {count} 条记录移回收件箱"),
        });
        Ok(())
    }

    pub(crate) fn select_quick_note_record(
        &mut self,
        record_id: Option<String>,
    ) -> Result<(), String> {
        if let Some(id) = &record_id {
            let record = self.store.record_header(id).ok_or("记录不存在")?;
            if !record.is_live() {
                return Err("记录不存在".into());
            }
        }
        self.selection.selected_quick_note_record = record_id;
        Ok(())
    }

    pub(crate) fn select_all_day_date(&mut self, date: &str) -> Result<(), String> {
        let trimmed = date.trim();
        NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
            .map_err(|_| "日期格式无效".to_string())?;
        self.selection.selected_all_day_date = Some(trimmed.to_owned());
        Ok(())
    }

    pub(crate) fn select_live_minutes_record(
        &mut self,
        record_id: Option<String>,
    ) -> Result<(), String> {
        if let Some(id) = &record_id {
            let record = self.store.record_header(id).ok_or("记录不存在")?;
            if !record.is_live() {
                return Err("记录不存在".into());
            }
            if record.mode() != RecordMode::Meeting {
                return Err("该记录不是实时纪要会议".into());
            }
        }
        self.selection.selected_live_minutes_record = record_id;
        Ok(())
    }

    fn write_exported_markdown(
        &mut self,
        path: &Path,
        output: &str,
        notice: &str,
    ) -> Result<(), String> {
        write_atomic(path, output.as_bytes()).map_err(|e| format!("导出失败：{e}"))?;
        self.notice = Some(notice.into());
        Ok(())
    }

    fn record_markdown(
        &self,
        id: &str,
        items: &[&SourcedItem],
        options: MarkdownExportOptions,
    ) -> Result<(String, String), String> {
        let Some(entry) = self.store.voice_note_entry_id(id) else {
            let record = self
                .store
                .try_record(id)
                .map_err(|e| e.to_string())?
                .ok_or("记录不存在")?;
            record.ensure_live().map_err(|e| e.to_string())?;
            let output = format_record_markdown(&record, items, options);
            return Ok((record.title.clone(), output));
        };
        let header = self.store.record_header(entry).ok_or("记录不存在")?;
        let (mut read, edition) = if options.include_analysis {
            self.store.voice_note_read_with_edition(entry)
        } else {
            self.store.voice_note_read(entry).map(|note| note.map(|r| (r, None)))
        }
        .map_err(|e| e.to_string())?
        .ok_or("记录不存在")?;

        // Only an intact short recording can keep its original local minutes.
        let title = edition
            .as_ref()
            .map(|minutes| minutes.title.trim())
            .filter(|title| !title.is_empty())
            .unwrap_or(header.title())
            .to_owned();
        if edition.is_some() || header.is_minutes_stale() || read.members.source_duration_ms > 600_000 {
            read.aggregate.minutes = edition;
        }
        let sources = read
            .aggregate
            .spine
            .iter()
            .map(|line| {
                let src = read.source(line.id).ok_or("无法还原录音笔记原文")?;
                Ok((line.id, &src.source))
            })
            .collect::<Result<_, String>>()?;
        let output = options.format_voice_note(
            &title,
            header.mode(),
            header.project(),
            &read.aggregate,
            items,
            &sources,
        );
        Ok((title, output))
    }

    pub(crate) fn export_workspace_markdown(
        &mut self,
        record_id: Option<&str>,
        date: Option<&str>,
        path: &Path,
        include_analysis: bool,
        include_sources: bool,
    ) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        let options = MarkdownExportOptions {
            include_analysis,
            include_sources,
        };
        let live_items = self.live_sourced_items();
        if let Some(id) = record_id {
            let (_, output) = self.record_markdown(id, &live_items, options)?;
            self.write_exported_markdown(path, &output, "已导出 Markdown")
        } else if let Some(d) = date {
            let trimmed = d.trim();
            let parsed = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                .map_err(|_| "日期格式无效".to_string())?;
            let mut day_ids: Vec<(u64, u64, String)> = self
                .store
                .query_headers(RecordQuery::Live)
                .into_iter()
                .filter(|r| {
                    self.is_all_day_event(r)
                        && self.local_date(r.created_at_epoch_sec()) == Some(parsed)
                })
                .map(|r| {
                    (
                        r.created_at_epoch_sec(),
                        r.all_day_ordinal().unwrap_or(0),
                        r.id().to_owned(),
                    )
                })
                .collect();
            day_ids.sort();
            let mut hydrated: Vec<Arc<ProductRecord>> = Vec::with_capacity(day_ids.len());
            for (_, _, id) in &day_ids {
                let record = self
                    .store
                    .try_record(id)
                    .map_err(|e| e.to_string())?
                    .ok_or("记录不存在")?;
                hydrated.push(record);
            }
            let day_records: Vec<&ProductRecord> = hydrated.iter().map(Arc::as_ref).collect();
            let timeline = build_day_timeline(&day_records);
            let output =
                format_day_markdown(trimmed, &timeline, &day_records, &live_items, options);
            self.write_exported_markdown(path, &output, "已导出当日记录 Markdown")
        } else {
            Err("缺少导出目标".into())
        }
    }

    pub(crate) fn export_records_markdown(
        &mut self,
        record_ids: &[String],
        directory: &Path,
        include_analysis: bool,
        include_sources: bool,
    ) -> Result<(), String> {
        if self.env.is_replay_mode() {
            return Ok(());
        }
        if !directory.is_dir() {
            return Err("导出目录不存在或无法写入".into());
        }
        let mut seen = BTreeSet::new();
        let live_ids: Vec<String> = record_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .filter(|id| self.store.record_header(id).is_some_and(RecordHeader::is_live))
            .map(|id| self.store.voice_note_entry_id(id).unwrap_or(id))
            .filter(|id| seen.insert(*id))
            .map(ToOwned::to_owned)
            .collect();
        if live_ids.is_empty() {
            return Err("请先选择至少一条要导出的记录".into());
        }
        let options = MarkdownExportOptions {
            include_analysis,
            include_sources,
        };
        let live_items = self.live_sourced_items();
        let mut used_names = BTreeSet::new();
        let mut exported = 0usize;
        for id in &live_ids {
            let (title, output) = self.record_markdown(id, &live_items, options)?;
            let stem = sanitize_export_filename(&title);
            let mut candidate_idx = 1usize;
            let path = loop {
                let name = if candidate_idx == 1 {
                    format!("{stem}.md")
                } else {
                    format!("{stem}-{candidate_idx}.md")
                };
                let key = name.to_lowercase();
                let candidate_path = directory.join(&name);
                if used_names.insert(key) && !candidate_path.exists() {
                    break candidate_path;
                }
                candidate_idx += 1;
            };
            write_atomic(&path, output.as_bytes()).map_err(|e| format!("导出失败：{e}"))?;
            exported += 1;
        }
        self.notice = Some(format!("已导出 {exported} 条记录 Markdown"));
        Ok(())
    }
}

#[cfg(test)]
mod markdown_tests;
