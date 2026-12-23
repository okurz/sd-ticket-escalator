use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use jiff::civil::Date;
use serde::Deserialize;

use crate::security::validate_http_url;

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub service_desk: ServiceDeskConfig,
    pub escalation: EscalationConfig,
    pub notifications: NotificationsConfig,
    pub runtime: RuntimeConfig,
    pub llm: LlmConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServiceDeskConfig {
    pub base_url: String,
    pub service_desk_id: u64,
    pub token_file: PathBuf,
    pub allow_insecure_http: bool,
    pub acting_account: String,
    pub included_reporters: Vec<String>,
    pub included_organizations: Vec<String>,
    pub include_unlisted_reporters: bool,
    pub ignored_requests: Vec<IgnoredRequest>,
    pub exclude_statuses: Vec<String>,
}

impl Default for ServiceDeskConfig {
    fn default() -> Self {
        Self {
            base_url: "https://sd.example.com".to_owned(),
            service_desk_id: 1,
            token_file: PathBuf::from("~/.config/sd-ticket-escalator/token"),
            allow_insecure_http: false,
            acting_account: "bot@example.com".to_owned(),
            included_reporters: Vec::new(),
            included_organizations: Vec::new(),
            include_unlisted_reporters: false,
            ignored_requests: Vec::new(),
            exclude_statuses: vec![
                "Canceled".to_owned(),
                "Closed".to_owned(),
                "Done".to_owned(),
                "Resolved".to_owned(),
            ],
        }
    }
}

impl ServiceDeskConfig {
    pub fn token_path(&self) -> Result<PathBuf> {
        expand_tilde(&self.token_file)
    }

    pub fn is_ignored(&self, request_key: &str) -> bool {
        self.ignored_requests
            .iter()
            .any(|entry| entry.key.eq_ignore_ascii_case(request_key.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredRequest {
    pub key: String,
    pub reason: String,
    pub date: Date,
}

impl<'de> Deserialize<'de> for IgnoredRequest {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawIgnoredRequest {
            key: String,
            reason: String,
            date: String,
        }

        let raw = RawIgnoredRequest::deserialize(deserializer)?;
        let key = raw.key.trim();
        if key.is_empty() {
            return Err(serde::de::Error::custom("ignored request key is empty"));
        }
        let reason = raw.reason.trim();
        if reason.is_empty() {
            return Err(serde::de::Error::custom("ignored request reason is empty"));
        }
        let date = raw
            .date
            .trim()
            .parse::<Date>()
            .map_err(|error| serde::de::Error::custom(format!("invalid date: {error}")))?;
        Ok(Self {
            key: key.to_owned(),
            reason: reason.to_owned(),
            date,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    pub enabled: bool,
    pub base_url: String,
    pub base_url_file: Option<PathBuf>,
    pub allow_insecure_http: bool,
    pub model: String,
    pub timeout_seconds: u64,
    pub max_comments: usize,
    pub max_body_chars: usize,
    pub force_substantive_requests: Vec<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: String::new(),
            base_url_file: None,
            allow_insecure_http: false,
            model: "default:latest".to_owned(),
            timeout_seconds: 20,
            max_comments: 20,
            max_body_chars: 4_000,
            force_substantive_requests: Vec::new(),
        }
    }
}

impl LlmConfig {
    pub fn resolve_base_url(&self) -> Result<Option<String>> {
        let direct = self.base_url.trim();
        if !direct.is_empty() && self.base_url_file.is_some() {
            return Err(anyhow!(
                "configure only one of llm.base_url and llm.base_url_file"
            ));
        }
        let url = if !direct.is_empty() {
            direct.to_owned()
        } else if let Some(path) = &self.base_url_file {
            let path = expand_tilde(path)?;
            crate::security::read_secret_file(&path, "LLM URL file")?
        } else {
            return Ok(None);
        };
        let url = url.trim().trim_end_matches('/');
        if url.is_empty() {
            return Err(anyhow!("LLM base URL is empty"));
        }
        let url =
            validate_http_url(url, self.allow_insecure_http).context("invalid LLM base URL")?;
        Ok(Some(url))
    }

    pub fn force_substantive(&self, request_key: &str) -> bool {
        self.force_substantive_requests
            .iter()
            .any(|key| key.eq_ignore_ascii_case(request_key.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietPeriod {
    start: (i8, i8),
    end: (i8, i8),
}

impl QuietPeriod {
    pub fn parse(raw: &str) -> Result<Self> {
        let (start, end) = raw
            .trim()
            .split_once("..")
            .ok_or_else(|| anyhow!("quiet period {raw:?} must use MM-DD..MM-DD"))?;
        Ok(Self {
            start: parse_month_day(start)?,
            end: parse_month_day(end)?,
        })
    }

    pub fn contains(&self, date: Date) -> bool {
        let month_day = (date.month(), date.day());
        if self.start <= self.end {
            month_day >= self.start && month_day <= self.end
        } else {
            month_day >= self.start || month_day <= self.end
        }
    }
}

fn parse_month_day(raw: &str) -> Result<(i8, i8)> {
    let (month, day) = raw
        .trim()
        .split_once('-')
        .ok_or_else(|| anyhow!("date {raw:?} must use MM-DD"))?;
    let month: i8 = month
        .parse()
        .with_context(|| format!("invalid month in {raw:?}"))?;
    let day: i8 = day
        .parse()
        .with_context(|| format!("invalid day in {raw:?}"))?;
    if Date::new(2024, month, day).is_err() {
        return Err(anyhow!("invalid calendar date {raw:?}"));
    }
    Ok((month, day))
}

impl<'de> Deserialize<'de> for QuietPeriod {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EscalationConfig {
    pub live: bool,
    pub threshold_days: u32,
    pub business_days: bool,
    pub quiet_periods: Vec<QuietPeriod>,
    pub threshold_days_by_impact: BTreeMap<String, u32>,
    pub threshold_days_by_urgency: BTreeMap<String, u32>,
    pub team_mentions: BTreeMap<String, String>,
    pub fallback_addressee: Option<String>,
    pub linked_ticket_offset_days: u32,
    pub chat_nudge_offset_days: u32,
    pub linked_ticket: LinkedTicketConfig,
}

impl Default for EscalationConfig {
    fn default() -> Self {
        Self {
            live: false,
            threshold_days: 3,
            business_days: true,
            quiet_periods: vec![QuietPeriod::parse("12-18..01-07").expect("valid default")],
            threshold_days_by_impact: BTreeMap::from([
                ("High".to_owned(), 2),
                ("Medium".to_owned(), 3),
                ("Low".to_owned(), 5),
            ]),
            threshold_days_by_urgency: BTreeMap::from([
                ("High".to_owned(), 2),
                ("Medium".to_owned(), 3),
                ("Low".to_owned(), 5),
            ]),
            team_mentions: BTreeMap::new(),
            fallback_addressee: None,
            linked_ticket_offset_days: 5,
            chat_nudge_offset_days: 10,
            linked_ticket: LinkedTicketConfig::default(),
        }
    }
}

impl EscalationConfig {
    pub fn is_quiet_date(&self, date: Date) -> bool {
        self.quiet_periods
            .iter()
            .any(|period| period.contains(date))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinkedTicketConfig {
    pub request_type_id: Option<String>,
    pub skip_low_impact: bool,
    pub impact_upgrade: BTreeMap<String, String>,
    pub urgency_upgrade: BTreeMap<String, String>,
}

impl Default for LinkedTicketConfig {
    fn default() -> Self {
        Self {
            request_type_id: None,
            skip_low_impact: true,
            impact_upgrade: BTreeMap::from([
                ("Low".to_owned(), "Medium".to_owned()),
                ("Medium".to_owned(), "High".to_owned()),
                ("High".to_owned(), "High".to_owned()),
            ]),
            urgency_upgrade: BTreeMap::from([
                ("Low".to_owned(), "Medium".to_owned()),
                ("Medium".to_owned(), "High".to_owned()),
                ("High".to_owned(), "High".to_owned()),
            ]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsConfig {
    pub backend: NotificationBackend,
    pub team_channels: BTreeMap<String, String>,
    pub slack: SlackConfig,
    pub email: EmailConfig,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            backend: NotificationBackend::SlackWebhook,
            team_channels: BTreeMap::new(),
            slack: SlackConfig::default(),
            email: EmailConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationBackend {
    SlackWebhook,
    Email,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlackConfig {
    pub webhook_url: Option<String>,
    pub webhook_url_file: Option<PathBuf>,
    pub allow_insecure_http: bool,
}

impl SlackConfig {
    pub fn resolve_webhook_url(&self) -> Result<Option<String>> {
        if self.webhook_url.is_some() && self.webhook_url_file.is_some() {
            return Err(anyhow!(
                "configure only one of notifications.slack.webhook_url and notifications.slack.webhook_url_file"
            ));
        }
        let url = if let Some(url) = &self.webhook_url {
            let url = url.trim();
            if url.is_empty() {
                return Err(anyhow!("notifications.slack.webhook_url is empty"));
            }
            url.to_owned()
        } else if let Some(path) = &self.webhook_url_file {
            let path = expand_tilde(path)?;
            crate::security::read_secret_file(&path, "Slack webhook URL file")?
        } else {
            return Ok(None);
        };
        validate_http_url(&url, self.allow_insecure_http)
            .context("invalid notifications.slack.webhook_url")?;
        Ok(Some(url))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmailConfig {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub from_address: Option<String>,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub tls_mode: TlsMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    #[default]
    Starttls,
    Tls,
    None,
}

impl Default for EmailConfig {
    fn default() -> Self {
        Self {
            smtp_host: "localhost".to_owned(),
            smtp_port: 25,
            from_address: None,
            username: None,
            password_file: None,
            tls_mode: TlsMode::Starttls,
        }
    }
}

impl EmailConfig {
    pub fn password_path(&self) -> Result<Option<PathBuf>> {
        self.password_file.as_deref().map(expand_tilde).transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    pub timezone: String,
    pub state_file: PathBuf,
    pub retention_days: u32,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            timezone: "Europe/Berlin".to_owned(),
            state_file: PathBuf::from("~/.local/state/sd-ticket-escalator/state.json"),
            retention_days: 90,
        }
    }
}

impl RuntimeConfig {
    pub fn state_path(&self) -> Result<PathBuf> {
        expand_tilde(&self.state_file)
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(path) => Self::from_file(&expand_tilde(path)?),
            None => {
                let path = default_config_path()?;
                if path.exists() {
                    Self::from_file(&path)
                } else {
                    Ok(Self::default())
                }
            }
        }
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        crate::security::check_sensitive_file_permissions(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let content = fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let config: Self = toml::from_str(&content)
            .with_context(|| format!("parsing config {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        validate_http_url(
            &self.service_desk.base_url,
            self.service_desk.allow_insecure_http,
        )
        .context("invalid service_desk.base_url")?;
        match self.notifications.backend {
            NotificationBackend::SlackWebhook => {
                if self.notifications.slack.webhook_url.is_some()
                    && self.notifications.slack.webhook_url_file.is_some()
                {
                    return Err(anyhow!(
                        "configure only one of notifications.slack.webhook_url and notifications.slack.webhook_url_file"
                    ));
                }
                if let Some(url) = &self.notifications.slack.webhook_url {
                    validate_http_url(url, self.notifications.slack.allow_insecure_http)
                        .context("invalid notifications.slack.webhook_url")?;
                }
                for (team, url) in &self.notifications.team_channels {
                    validate_http_url(url, self.notifications.slack.allow_insecure_http)
                        .with_context(|| format!("invalid notifications.team_channels[{team}]"))?;
                }
            }
            NotificationBackend::Email => {
                let smtp_host = self.notifications.email.smtp_host.trim();
                if smtp_host.is_empty() {
                    return Err(anyhow!("notifications.email.smtp_host is empty"));
                }
                if self.notifications.email.username.is_some()
                    != self.notifications.email.password_file.is_some()
                {
                    return Err(anyhow!(
                        "notifications.email.username and password_file must be configured together"
                    ));
                }
                if self.notifications.email.tls_mode == TlsMode::None
                    && !is_loopback_smtp_host(smtp_host)
                {
                    return Err(anyhow!(
                        "notifications.email.tls_mode = \"none\" is only allowed for loopback smtp_host"
                    ));
                }
            }
        }
        if !self.llm.base_url.trim().is_empty() {
            validate_http_url(&self.llm.base_url, self.llm.allow_insecure_http)
                .context("invalid llm.base_url")?;
        }
        Ok(())
    }
}

fn is_loopback_smtp_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]"
    )
}

pub fn default_config_path() -> Result<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(xdg).join("sd-ticket-escalator/config.toml"));
    }
    Ok(home_dir()?.join(".config/sd-ticket-escalator/config.toml"))
}

fn expand_tilde(path: &Path) -> Result<PathBuf> {
    if path.strip_prefix("~").is_ok() {
        return Ok(expand_tilde_with_home(path, &home_dir()?));
    }
    Ok(path.to_path_buf())
}

fn expand_tilde_with_home(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .context("HOME environment variable is not set")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn defaults_match_settled_decisions() {
        let config = Config::default();
        assert_eq!(config.service_desk.base_url, "https://sd.example.com");
        assert_eq!(config.service_desk.service_desk_id, 1);
        assert_eq!(
            config.service_desk.token_file,
            PathBuf::from("~/.config/sd-ticket-escalator/token")
        );
        assert_eq!(config.service_desk.acting_account, "bot@example.com");
        assert!(config.service_desk.included_reporters.is_empty());
        assert!(config.service_desk.included_organizations.is_empty());
        assert!(!config.service_desk.include_unlisted_reporters);
        assert!(config.service_desk.ignored_requests.is_empty());
        assert!(!config.llm.enabled);
        assert_eq!(config.llm.model, "default:latest");
        assert_eq!(config.llm.timeout_seconds, 20);
        assert_eq!(config.llm.max_comments, 20);
        assert_eq!(config.llm.max_body_chars, 4_000);
        assert!(config.llm.force_substantive_requests.is_empty());
        assert!(
            config
                .service_desk
                .exclude_statuses
                .contains(&"Done".to_owned())
        );
        assert!(!config.escalation.live);
        assert_eq!(config.escalation.threshold_days, 3);
        assert!(config.escalation.business_days);
        assert_eq!(
            config.escalation.quiet_periods,
            vec![QuietPeriod::parse("12-18..01-07").unwrap()]
        );
        assert!(config.escalation.team_mentions.is_empty());
        assert!(config.escalation.fallback_addressee.is_none());
        assert_eq!(config.escalation.linked_ticket_offset_days, 5);
        assert_eq!(config.escalation.chat_nudge_offset_days, 10);
        assert_eq!(
            config.notifications.backend,
            NotificationBackend::SlackWebhook
        );
        assert_eq!(config.runtime.timezone, "Europe/Berlin");
        assert_eq!(config.runtime.retention_days, 90);
    }

    #[test]
    fn partial_toml_preserves_other_defaults() {
        let config: Config = toml::from_str(
            r#"
                [service_desk]
                service_desk_id = 42

                [escalation]
                live = true

                [notifications]
                backend = "email"

                [notifications.email]
                smtp_host = "mail.example.test"
            "#,
        )
        .unwrap();
        assert_eq!(config.service_desk.service_desk_id, 42);
        assert_eq!(config.service_desk.base_url, "https://sd.example.com");
        assert!(config.escalation.live);
        assert_eq!(config.escalation.threshold_days, 3);
        assert_eq!(config.notifications.backend, NotificationBackend::Email);
        assert_eq!(config.notifications.email.smtp_host, "mail.example.test");
        assert_eq!(config.notifications.email.smtp_port, 25);
    }

    #[test]
    fn quiet_period_matches_wrapping_year_dates() {
        let period = QuietPeriod::parse("12-22..01-07").unwrap();
        assert!(!period.contains(Date::new(2026, 12, 21).unwrap()));
        assert!(period.contains(Date::new(2026, 12, 22).unwrap()));
        assert!(period.contains(Date::new(2027, 1, 7).unwrap()));
        assert!(!period.contains(Date::new(2027, 1, 8).unwrap()));
        assert!(!period.contains(Date::new(2026, 6, 1).unwrap()));
    }

    #[test]
    fn quiet_period_can_be_overridden_or_disabled() {
        let custom: Config = toml::from_str(
            r#"
                [escalation]
                quiet_periods = ["12-24..12-26"]
            "#,
        )
        .unwrap();
        assert_eq!(
            custom.escalation.quiet_periods,
            vec![QuietPeriod::parse("12-24..12-26").unwrap()]
        );
        let disabled: Config = toml::from_str(
            r#"
                [escalation]
                quiet_periods = []
            "#,
        )
        .unwrap();
        assert!(disabled.escalation.quiet_periods.is_empty());
    }

    #[test]
    fn invalid_quiet_period_is_rejected() {
        for raw in ["12-22", "13-01..01-07", "12-22..02-30"] {
            let result: Result<Config, _> =
                toml::from_str(&format!("[escalation]\nquiet_periods = [\"{raw}\"]\n"));
            assert!(result.is_err(), "expected {raw:?} to be rejected");
        }
    }

    #[test]
    fn ignored_requests_require_key_reason_and_valid_date() {
        let config: Config = toml::from_str(
            r#"
                [service_desk]
                ignored_requests = [
                    { key = "SD-206", reason = "external reporter", date = "2026-12-17" },
                ]
            "#,
        )
        .unwrap();
        assert_eq!(config.service_desk.ignored_requests.len(), 1);
        assert!(config.service_desk.is_ignored("sd-206"));
        assert!(config.service_desk.is_ignored(" SD-206 "));
        assert!(!config.service_desk.is_ignored("SD-1"));
        assert_eq!(
            config.service_desk.ignored_requests[0].date,
            Date::new(2026, 12, 17).unwrap()
        );

        for entry in [
            r#"{ key = "SD-1", reason = "x", date = "2026-13-01" }"#,
            r#"{ key = "", reason = "x", date = "2026-12-17" }"#,
            r#"{ key = "SD-1", reason = " ", date = "2026-12-17" }"#,
            r#"{ key = "SD-1", reason = "x" }"#,
        ] {
            let result: Result<Config, _> =
                toml::from_str(&format!("[service_desk]\nignored_requests = [{entry}]\n"));
            assert!(result.is_err(), "expected {entry} to be rejected");
        }
    }

    #[test]
    fn llm_config_defaults_and_overrides_parse() {
        let config: Config = toml::from_str(
            r#"
                [llm]
                enabled = true
                base_url = "http://llm.example:11434/"
                allow_insecure_http = true
                timeout_seconds = 7
                max_comments = 5
                max_body_chars = 1200
                force_substantive_requests = ["SD-241"]
            "#,
        )
        .unwrap();
        assert!(config.llm.enabled);
        assert_eq!(config.llm.model, "default:latest");
        assert_eq!(config.llm.max_comments, 5);
        assert_eq!(
            config.llm.resolve_base_url().unwrap().as_deref(),
            Some("http://llm.example:11434")
        );
        assert!(config.llm.force_substantive("sd-241"));
        assert!(!config.llm.force_substantive("SD-1"));
    }

    #[test]
    fn llm_base_url_can_come_from_secret_file() {
        let dir = tempdir().unwrap();
        let url_file = dir.path().join("ollama_url");
        fs::write(&url_file, "http://llm.example:11434/\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&url_file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut config = Config::default();
        config.llm.allow_insecure_http = true;
        config.llm.base_url_file = Some(url_file.clone());
        assert_eq!(
            config.llm.resolve_base_url().unwrap().as_deref(),
            Some("http://llm.example:11434")
        );
        config.llm.base_url_file = Some(dir.path().join("missing"));
        assert!(config.llm.resolve_base_url().is_err());
        config.llm.base_url_file = None;
        assert_eq!(config.llm.resolve_base_url().unwrap(), None);
        config.llm.base_url = "ftp://llm.example".to_owned();
        assert!(config.llm.resolve_base_url().is_err());
        config.llm.base_url = "https://llm.example".to_owned();
        config.llm.base_url_file = Some(url_file);
        assert!(config.llm.resolve_base_url().is_err());
    }

    #[test]
    fn slack_webhook_url_can_come_from_secret_file() {
        let dir = tempdir().unwrap();
        let url_file = dir.path().join("slack_webhook_url");
        fs::write(&url_file, "https://hooks.example/services/secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&url_file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut config = Config::default();
        config.notifications.slack.webhook_url_file = Some(url_file.clone());
        config.validate().unwrap();
        assert_eq!(
            config
                .notifications
                .slack
                .resolve_webhook_url()
                .unwrap()
                .as_deref(),
            Some("https://hooks.example/services/secret")
        );
        config.notifications.slack.webhook_url_file = Some(dir.path().join("missing"));
        assert!(config.notifications.slack.resolve_webhook_url().is_err());
        config.notifications.slack.webhook_url_file = Some(url_file.clone());
        config.notifications.slack.webhook_url =
            Some("https://hooks.example/services/other".to_owned());
        assert!(config.validate().is_err());
        assert!(config.notifications.slack.resolve_webhook_url().is_err());
        config.notifications.slack.webhook_url = None;
        config.notifications.slack.allow_insecure_http = false;
        fs::write(&url_file, "http://hooks.example/services/secret\n").unwrap();
        assert!(config.notifications.slack.resolve_webhook_url().is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&url_file, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(config.notifications.slack.resolve_webhook_url().is_err());
    }

    #[test]
    fn unknown_field_is_rejected() {
        let result: Result<Config, _> = toml::from_str(
            r#"
                [service_desk]
                unknown_field = true
            "#,
        );
        assert!(result.is_err());
    }

    #[test]
    fn from_file_reads_config() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[runtime]\ntimezone = \"UTC\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let config = Config::from_file(&path).unwrap();
        assert_eq!(config.runtime.timezone, "UTC");
        assert_eq!(config.service_desk.service_desk_id, 1);
    }

    #[test]
    fn missing_explicit_config_is_an_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("missing.toml");
        assert!(Config::load(Some(&path)).is_err());
    }

    #[test]
    fn tilde_paths_expand_against_home() {
        let expanded = expand_tilde_with_home(
            Path::new("~/.config/sd-ticket-escalator/token"),
            Path::new("/home/tester"),
        );
        assert_eq!(
            expanded,
            PathBuf::from("/home/tester/.config/sd-ticket-escalator/token")
        );
        assert_eq!(
            expand_tilde_with_home(Path::new("/etc/config"), Path::new("/home/tester")),
            PathBuf::from("/etc/config")
        );
    }

    #[test]
    fn token_and_state_paths_are_derived_from_config() {
        let config = Config::default();
        assert!(config.service_desk.token_path().is_ok());
        assert!(config.runtime.state_path().is_ok());
    }

    #[test]
    fn config_validation_requires_explicit_insecure_opt_in() {
        let mut config = Config::default();
        config.validate().unwrap();
        config.service_desk.base_url = "http://sd.example.com".to_owned();
        assert!(config.validate().is_err());
        config.service_desk.allow_insecure_http = true;
        config.validate().unwrap();
        config.notifications.slack.webhook_url =
            Some("http://hooks.example/services/secret".to_owned());
        assert!(config.validate().is_err());
        config.notifications.slack.allow_insecure_http = true;
        config.validate().unwrap();
        let mut email_config = Config::default();
        email_config.notifications.backend = NotificationBackend::Email;
        email_config.notifications.email.from_address = Some("bot@example.test".to_owned());
        email_config.notifications.email.tls_mode = TlsMode::None;
        email_config.notifications.email.smtp_host = "mail.example.test".to_owned();
        assert!(email_config.validate().is_err());
        email_config.notifications.email.smtp_host = "localhost".to_owned();
        email_config.validate().unwrap();
    }

    #[test]
    fn from_file_rejects_insecure_config_permissions() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[runtime]\ntimezone = \"UTC\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(Config::from_file(&path).is_err());
        }
    }

    #[test]
    fn example_config_parses() {
        let example: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
        example.validate().unwrap();
        assert_eq!(example.service_desk.service_desk_id, 1);
        assert!(!example.escalation.live);
        assert_eq!(
            example.escalation.quiet_periods,
            vec![QuietPeriod::parse("12-18..01-07").unwrap()]
        );
        assert_eq!(example.escalation.chat_nudge_offset_days, 10);
        assert!(!example.llm.enabled);
        assert_eq!(example.llm.model, "default:latest");
    }
}
