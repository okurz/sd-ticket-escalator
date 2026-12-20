use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::llm::LlmDecisionRecord;
use crate::security::check_sensitive_file_permissions;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub requests: BTreeMap<String, RequestStateRecord>,
    pub events: Vec<ReminderEvent>,
    pub last_process_comment_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReminderEvent {
    pub timestamp_ms: i64,
    pub request_key: String,
    pub url: String,
    pub classification: String,
    pub age_days: u32,
    pub threshold_days: u32,
    pub impact: Option<String>,
    pub urgency: Option<String>,
    pub teams: Vec<String>,
    pub requester: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestStateRecord {
    pub reminder_sent_at_ms: Option<i64>,
    pub linked_ticket_key: Option<String>,
    pub linked_ticket_sent_at_ms: Option<i64>,
    pub chat_nudge_sent_at_ms: Option<i64>,
    pub llm_decision: Option<LlmDecisionRecord>,
}

impl State {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        check_sensitive_file_permissions(path)?;
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading state {}", path.display()))?;
        serde_json::from_str(&content).with_context(|| format!("parsing state {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            let existed = parent.exists();
            fs::create_dir_all(parent)
                .with_context(|| format!("creating state directory {}", parent.display()))?;
            #[cfg(unix)]
            if !existed {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let content = serde_json::to_string_pretty(self).context("serializing state")?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .with_context(|| format!("writing state {}", path.display()))?;
        file.write_all(content.as_bytes())
            .with_context(|| format!("writing state {}", path.display()))?;
        file.sync_all()
            .with_context(|| format!("syncing state {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("setting state permissions {}", path.display()))?;
        }
        Ok(())
    }

    pub fn record_mut(&mut self, request_key: &str) -> &mut RequestStateRecord {
        self.requests.entry(request_key.to_owned()).or_default()
    }

    pub fn record_reminder_event(&mut self, event: ReminderEvent) {
        if self.events.iter().any(|existing| {
            existing.request_key == event.request_key && existing.timestamp_ms == event.timestamp_ms
        }) {
            return;
        }
        self.events.push(event);
    }

    pub fn pending_process_events(&self) -> Vec<&ReminderEvent> {
        self.events
            .iter()
            .filter(|event| {
                self.last_process_comment_at_ms
                    .map(|last| event.timestamp_ms > last)
                    .unwrap_or(true)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn missing_state_file_is_default() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert_eq!(State::load(&path).unwrap(), State::default());
    }

    #[test]
    fn state_roundtrips() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/state.json");
        let mut state = State::default();
        let record = state.record_mut("SD-1");
        record.reminder_sent_at_ms = Some(123);
        record.linked_ticket_key = Some("SD-2".to_owned());
        record.llm_decision = Some(crate::llm::LlmDecisionRecord {
            fingerprint: "sd-1:id=1".to_owned(),
            decision: crate::llm::LlmVerdict::ParkedNoReplyNeeded,
            reason: "vendor".to_owned(),
            confidence_percent: 90,
            decided_at_ms: 123,
        });
        let event = ReminderEvent {
            timestamp_ms: 123,
            request_key: "SD-1".to_owned(),
            url: "https://sd.example.com/servicedesk/customer/portal/1/SD-1".to_owned(),
            classification: "never answered".to_owned(),
            age_days: 5,
            threshold_days: 3,
            impact: Some("Medium".to_owned()),
            urgency: Some("High".to_owned()),
            teams: vec!["Email".to_owned()],
            requester: "requester@example.com".to_owned(),
        };
        state.record_reminder_event(event.clone());
        state.record_reminder_event(event.clone());
        assert_eq!(state.events.len(), 1);
        assert_eq!(state.pending_process_events().len(), 1);
        state.save(&path).unwrap();
        let loaded = State::load(&path).unwrap();
        assert_eq!(loaded, state);
        state.last_process_comment_at_ms = Some(200);
        assert!(state.pending_process_events().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn state_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        State::default().save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn invalid_state_is_an_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "not json").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(State::load(&path).is_err());
    }
}
