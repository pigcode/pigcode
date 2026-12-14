//! Device-local workspace data. Never sent to the connected host or included
//! in session layout, telemetry, the note index or the library's Markdown.
mod disk;
use super::saved_search::SavedSearch;

use crate::host_bridge::UiEmitter;
use pigcode_protocol::{HostId, kb::KbId};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Draft {
    pub token: String,
    pub submitted: bool,
    pub host: HostId,
    pub kb: KbId,
    pub library: String,
    pub title: String,
    pub body: String,
    pub task: bool,
    #[serde(default)]
    pub due_date: Option<String>,
    pub anchor: usize,
    pub focus: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct Reminder {
    host: HostId,
    kb: KbId,
    dismissed: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    #[serde(default = "enabled")]
    autosave: bool,
    drafts: Vec<Draft>,
    #[serde(default)]
    searches: Vec<SavedSearch>,
    #[serde(default)]
    reminders: Vec<Reminder>,
}
fn enabled() -> bool {
    true
}
impl Default for Document {
    fn default() -> Self {
        Self {
            version: 1,
            autosave: true,
            drafts: Vec::new(),
            searches: Vec::new(),
            reminders: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(crate) struct LocalBook {
    data: Document,
    writer: Option<disk::Writer>,
    sequence: u64,
    written: u64,
    committed_autosave: bool,
    pub(super) error: Option<&'static str>,
    recovered: std::collections::HashSet<String>,
    pub(super) confirm_off: bool,
    pub(super) searches_collapsed: bool,
    discarding: Option<String>,
}

// Bridge events are Debug. Do not print user text or file metadata.
impl std::fmt::Debug for LocalBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalBook").finish_non_exhaustive()
    }
}

impl LocalBook {
    pub(crate) fn open(profile: &Path, events: UiEmitter) -> Self {
        match disk::open(profile, events) {
            Ok((data, writer)) => Self {
                committed_autosave: data.autosave,
                recovered: data.drafts.iter().map(|d| d.token.clone()).collect(),
                data,
                writer: Some(writer),
                ..Self::default()
            },
            Err(error) => Self {
                error: Some(error),
                ..Self::default()
            },
        }
    }

    pub(super) fn recovered(&self, token: &str) -> bool {
        self.recovered.contains(token)
    }
    pub(super) fn autosave(&self) -> bool {
        self.data.autosave
    }
    pub(super) fn reminds(&self, host: &HostId, kb: &KbId, day: Option<&str>) -> bool {
        self.data.reminders.iter().any(|e| {
            &e.host == host && &e.kb == kb && (day.is_none() || e.dismissed.as_deref() != day)
        })
    }
    pub(super) fn toggle_reminder(&mut self, host: HostId, kb: KbId) -> bool {
        let enabled = !self.reminds(&host, &kb, None);
        if enabled {
            self.data.reminders.push(Reminder {
                host,
                kb,
                dismissed: None,
            });
        } else {
            self.data.reminders.retain(|e| e.host != host || e.kb != kb);
        }
        self.write();
        enabled
    }
    pub(super) fn dismiss(&mut self, host: &HostId, kb: &KbId, day: String) {
        if let Some(entry) = self
            .data
            .reminders
            .iter_mut()
            .find(|e| &e.host == host && &e.kb == kb)
        {
            entry.dismissed = Some(day);
            self.write();
        }
    }
    pub(super) fn searches(&self) -> &[SavedSearch] {
        &self.data.searches
    }
    pub(super) fn toggle_search(&mut self, entry: SavedSearch) -> bool {
        let add = !self.data.searches.contains(&entry);
        if add {
            self.data.searches.push(entry);
        } else {
            self.data.searches.retain(|item| *item != entry);
        }
        self.write();
        add
    }
    pub(super) fn can_write(&self) -> bool {
        self.writer.is_some()
    }
    pub(super) fn set_autosave(&mut self, enabled: bool) {
        self.confirm_off = false;
        if self.writer.is_none() || self.data.autosave == enabled {
            return;
        }
        self.data.autosave = enabled;
        self.write();
    }
    pub(super) fn discard(&mut self, token: &str) {
        self.discarding = Some(token.to_owned());
        self.write();
    }
    fn write(&mut self) {
        self.sequence = self.sequence.wrapping_add(1);
        if let Some(writer) = &self.writer {
            let mut next = self.data.clone();
            if !next.autosave {
                next.drafts.clear();
            }
            if let Some(token) = &self.discarding {
                next.drafts.retain(|d| &d.token != token);
            }
            if writer.enqueue(self.sequence, next).is_err() {
                self.failed();
            } else {
                self.error = None;
            }
        }
    }
    fn failed(&mut self) {
        self.discarding = None;
        let changed = self.data.autosave != self.committed_autosave;
        self.data.autosave = self.committed_autosave;
        self.error = Some(if changed {
            "自动保存设置未更改。请检查磁盘空间和目录权限，重试后再切换。"
        } else {
            "本机记录未能写入，请检查磁盘空间和目录权限后重试。"
        });
    }
    pub(super) fn acknowledge(&mut self, seq: u64, success: bool, autosave: bool) {
        if seq > self.sequence || seq <= self.written {
            return;
        }
        if success {
            self.written = seq;
            self.committed_autosave = autosave;
        }
        if seq == self.sequence {
            if let Some(token) = self.discarding.take()
                && success
            {
                self.data.drafts.retain(|d| d.token != token);
            }
            if success {
                self.error = None;
            } else {
                self.failed();
            }
        }
    }
    pub(super) fn durable(&self) -> bool {
        self.writer.is_some() && self.error.is_none() && self.written == self.sequence
    }
    pub(super) fn retry(&mut self) {
        if self.writer.is_some() {
            self.write();
        }
    }
    pub(super) fn saving(&self) -> bool {
        self.sequence != self.written && self.error.is_none() && self.writer.is_some()
    }
    pub(super) fn draft(&self, host: &HostId, kb: &KbId) -> Option<&Draft> {
        self.data
            .drafts
            .iter()
            .find(|d| &d.host == host && &d.kb == kb)
    }
    pub(super) fn drafts(&self) -> &[Draft] {
        &self.data.drafts
    }
    pub(super) fn place(&mut self, draft: Draft, prior: Option<(HostId, KbId)>) {
        if let Some((host, kb)) = prior {
            self.data.drafts.retain(|d| d.host != host || d.kb != kb);
        }
        if self.draft(&draft.host, &draft.kb) == Some(&draft) {
            return;
        }
        self.data
            .drafts
            .retain(|d| d.host != draft.host || d.kb != draft.kb);
        self.data.drafts.push(draft);
        if self.autosave() {
            self.write();
        }
    }
    pub(super) fn remove(&mut self, host: &HostId, kb: &KbId) {
        let size = self.data.drafts.len();
        self.data.drafts.retain(|d| &d.host != host || &d.kb != kb);
        if self.data.drafts.len() != size && self.autosave() {
            self.write();
        }
    }
}
