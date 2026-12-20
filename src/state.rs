use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::llm::LlmDecisionRecord;
use crate::security::check_sensitive_file_permissions;

pub const STATE_SCHEMA_VERSION: u32 = 1;

fn missing_schema_version() -> u32 {
    0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    #[serde(default = "missing_schema_version")]
    pub schema_version: u32,
    pub requests: BTreeMap<String, RequestStateRecord>,
    pub events: Vec<ReminderEvent>,
    pub last_process_comment_at_ms: Option<i64>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            requests: BTreeMap::new(),
            events: Vec::new(),
            last_process_comment_at_ms: None,
        }
    }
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
    pub linked_ticket_pending: bool,
    pub linked_ticket_sent_at_ms: Option<i64>,
    pub chat_nudge_sent_at_ms: Option<i64>,
    pub llm_decision: Option<LlmDecisionRecord>,
}

pub struct StateLock {
    _file: fs::File,
    path: PathBuf,
}

impl StateLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn state_lock_path(state_path: &Path) -> PathBuf {
    let mut path = state_path.as_os_str().to_os_string();
    path.push(".lock");
    PathBuf::from(path)
}

pub fn acquire_state_lock(state_path: &Path) -> Result<StateLock> {
    let path = state_lock_path(state_path);
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .with_context(|| format!("opening state lock {}", path.display()))?;
    fs2::FileExt::try_lock_exclusive(&file).with_context(|| {
        format!(
            "state lock {} is held by another run; wait for it to finish",
            path.display()
        )
    })?;
    Ok(StateLock { _file: file, path })
}

fn ensure_private_dir(parent: &Path) -> Result<()> {
    let existed = parent.exists();
    fs::create_dir_all(parent)
        .with_context(|| format!("creating state directory {}", parent.display()))?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

impl State {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        check_sensitive_file_permissions(path)?;
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading state {}", path.display()))?;
        let mut state: Self = serde_json::from_str(&content)
            .with_context(|| format!("parsing state {}", path.display()))?;
        if state.schema_version > STATE_SCHEMA_VERSION {
            bail!(
                "state {} schema version {} is newer than supported version {}",
                path.display(),
                state.schema_version,
                STATE_SCHEMA_VERSION
            );
        }
        if state.schema_version == 0 {
            state.schema_version = STATE_SCHEMA_VERSION;
        }
        Ok(state)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_private_dir(parent)?;
        let content = serde_json::to_string_pretty(self).context("serializing state")?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("state path has no file name")?;
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let temp_path = parent.join(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));
        let write_result = (|| -> Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(&temp_path)
                .with_context(|| format!("creating temp state {}", temp_path.display()))?;
            file.write_all(content.as_bytes())
                .with_context(|| format!("writing temp state {}", temp_path.display()))?;
            file.sync_all()
                .with_context(|| format!("syncing temp state {}", temp_path.display()))?;
            drop(file);
            fs::rename(&temp_path, path).with_context(|| {
                format!(
                    "replacing state {} with {}",
                    path.display(),
                    temp_path.display()
                )
            })?;
            #[cfg(unix)]
            {
                let dir = fs::File::open(parent)
                    .with_context(|| format!("opening state directory {}", parent.display()))?;
                dir.sync_all()
                    .with_context(|| format!("syncing state directory {}", parent.display()))?;
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }

    pub fn prune(
        &mut self,
        retention_days: u32,
        now_ms: i64,
        active_request_keys: &BTreeSet<String>,
    ) -> bool {
        let cutoff =
            now_ms.saturating_sub(i64::from(retention_days).saturating_mul(24 * 60 * 60 * 1_000));
        let last_process = self.last_process_comment_at_ms;
        let before_events = self.events.len();
        self.events.retain(|event| {
            let pending = last_process
                .map(|last| event.timestamp_ms > last)
                .unwrap_or(true);
            pending || event.timestamp_ms >= cutoff
        });
        let mut changed = self.events.len() != before_events;
        let pending_keys: BTreeSet<&str> = self
            .events
            .iter()
            .map(|event| event.request_key.as_str())
            .collect();
        let before_requests = self.requests.len();
        self.requests.retain(|key, record| {
            if active_request_keys.contains(key) || pending_keys.contains(key.as_str()) {
                return true;
            }
            if record.linked_ticket_pending {
                return true;
            }
            record
                .prune_reference_timestamp()
                .map(|timestamp| timestamp >= cutoff)
                .unwrap_or(false)
        });
        changed |= self.requests.len() != before_requests;
        changed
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

impl RequestStateRecord {
    fn prune_reference_timestamp(&self) -> Option<i64> {
        let mut timestamps = [
            self.reminder_sent_at_ms,
            self.linked_ticket_sent_at_ms,
            self.chat_nudge_sent_at_ms,
            self.llm_decision
                .as_ref()
                .map(|decision| decision.decided_at_ms),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        timestamps.sort_unstable();
        timestamps.last().copied()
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

    #[test]
    fn legacy_state_without_schema_version_loads_as_current() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "{\"requests\":{},\"events\":[]}").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let state = State::load(&path).unwrap();
        assert_eq!(state.schema_version, STATE_SCHEMA_VERSION);
    }

    #[test]
    fn future_state_schema_is_rejected() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "{\"schema_version\":999}").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(State::load(&path).is_err());
    }

    #[test]
    fn state_lock_is_exclusive_and_released_on_drop() {
        let dir = tempdir().unwrap();
        let state_path = dir.path().join("state.json");
        let first = acquire_state_lock(&state_path).unwrap();
        assert!(acquire_state_lock(&state_path).is_err());
        drop(first);
        assert!(acquire_state_lock(&state_path).is_ok());
    }

    #[test]
    fn prune_keeps_pending_and_recent_records() {
        let mut state = State::default();
        let day = 24 * 60 * 60 * 1_000_i64;
        let now = 100 * day;
        state.record_reminder_event(ReminderEvent {
            timestamp_ms: now - 120 * day,
            request_key: "SD-1".to_owned(),
            ..ReminderEvent::default()
        });
        state.last_process_comment_at_ms = Some(now - 100 * day);
        state.record_mut("SD-old").reminder_sent_at_ms = Some(now - 200 * day);
        state.record_mut("SD-recent").reminder_sent_at_ms = Some(now - 10 * day);
        state.record_mut("SD-active").reminder_sent_at_ms = Some(now - 200 * day);
        state.record_mut("SD-pending").linked_ticket_pending = true;
        let active = BTreeSet::from(["SD-active".to_owned()]);
        assert!(state.prune(90, now, &active));
        assert!(state.events.is_empty());
        assert!(state.requests.contains_key("SD-active"));
        assert!(state.requests.contains_key("SD-recent"));
        assert!(state.requests.contains_key("SD-pending"));
        assert!(!state.requests.contains_key("SD-old"));
        assert!(!state.prune(90, now, &active));
    }
}
