use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub requests: BTreeMap<String, RequestStateRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestStateRecord {
    pub reminder_sent_at_ms: Option<i64>,
    pub linked_ticket_key: Option<String>,
    pub linked_ticket_sent_at_ms: Option<i64>,
    pub chat_nudge_sent_at_ms: Option<i64>,
}

impl State {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading state {}", path.display()))?;
        serde_json::from_str(&content).with_context(|| format!("parsing state {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating state directory {}", parent.display()))?;
        }
        let content = serde_json::to_string_pretty(self).context("serializing state")?;
        fs::write(path, content).with_context(|| format!("writing state {}", path.display()))
    }

    pub fn record_mut(&mut self, request_key: &str) -> &mut RequestStateRecord {
        self.requests.entry(request_key.to_owned()).or_default()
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
        state.save(&path).unwrap();
        let loaded = State::load(&path).unwrap();
        assert_eq!(loaded, state);
    }

    #[test]
    fn invalid_state_is_an_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "not json").unwrap();
        assert!(State::load(&path).is_err());
    }
}
