use std::time::Duration;

use anyhow::{Context, Result, bail};
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{SmtpTransport, Transport};
use serde_json::json;

use crate::config::{Config, NotificationBackend, NotificationsConfig, TlsMode};
use crate::security::{read_secret_file, redact_url, validate_http_url};

pub trait Notifier {
    fn send(&self, target: Option<&str>, message: &str) -> Result<()>;
}

pub struct SlackWebhookNotifier {
    default_webhook_url: Option<String>,
    allow_insecure_http: bool,
    agent: ureq::Agent,
}

impl SlackWebhookNotifier {
    pub fn new(default_webhook_url: Option<String>, allow_insecure_http: bool) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .https_only(!allow_insecure_http)
            .build()
            .into();
        Self {
            default_webhook_url,
            allow_insecure_http,
            agent,
        }
    }
}

impl Notifier for SlackWebhookNotifier {
    fn send(&self, target: Option<&str>, message: &str) -> Result<()> {
        let url = target
            .map(str::to_owned)
            .or_else(|| self.default_webhook_url.clone())
            .context("no Slack webhook URL configured")?;
        let url = validate_http_url(&url, self.allow_insecure_http)
            .with_context(|| format!("invalid Slack webhook URL {}", redact_url(&url)))?;
        let _response = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send_json(json!({"text": message}))
            .with_context(|| format!("POST Slack webhook {}", redact_url(&url)))?;
        Ok(())
    }
}

pub struct EmailNotifier {
    smtp_host: String,
    smtp_port: u16,
    from_address: String,
    credentials: Option<Credentials>,
    tls_mode: TlsMode,
}

impl EmailNotifier {
    pub fn new(
        smtp_host: String,
        smtp_port: u16,
        from_address: String,
        credentials: Option<Credentials>,
        tls_mode: TlsMode,
    ) -> Self {
        Self {
            smtp_host,
            smtp_port,
            from_address,
            credentials,
            tls_mode,
        }
    }
}

impl Notifier for EmailNotifier {
    fn send(&self, target: Option<&str>, message: &str) -> Result<()> {
        let recipient = target.context("no email target configured for team")?;
        let from: Mailbox = self
            .from_address
            .parse()
            .with_context(|| format!("invalid from address {}", self.from_address))?;
        let to: Mailbox = recipient
            .parse()
            .with_context(|| format!("invalid email recipient {recipient}"))?;
        let email = Message::builder()
            .from(from)
            .to(to)
            .subject("sd-ticket-escalator notification")
            .body(message.to_owned())
            .context("building notification email")?;
        let mut builder = match self.tls_mode {
            TlsMode::Starttls => SmtpTransport::starttls_relay(&self.smtp_host)
                .context("configuring STARTTLS SMTP transport")?,
            TlsMode::Tls => {
                SmtpTransport::relay(&self.smtp_host).context("configuring TLS SMTP transport")?
            }
            TlsMode::None => SmtpTransport::builder_dangerous(&self.smtp_host),
        }
        .port(self.smtp_port);
        if let Some(credentials) = &self.credentials {
            builder = builder.credentials(credentials.clone());
        }
        builder
            .build()
            .send(&email)
            .context("sending notification email")?;
        Ok(())
    }
}

pub fn build_notifier(config: &NotificationsConfig) -> Result<Box<dyn Notifier>> {
    match config.backend {
        NotificationBackend::SlackWebhook => Ok(Box::new(SlackWebhookNotifier::new(
            config.slack.resolve_webhook_url()?,
            config.slack.allow_insecure_http,
        ))),
        NotificationBackend::Email => {
            let from = config
                .email
                .from_address
                .clone()
                .context("notifications.email.from_address is required for email backend")?;
            let password_path = config.email.password_path()?;
            let credentials = match (&config.email.username, password_path) {
                (Some(username), Some(path)) => Some(Credentials::new(
                    username.clone(),
                    read_secret_file(&path, "SMTP password file")?,
                )),
                (None, None) => None,
                _ => bail!(
                    "notifications.email.username and password_file must be configured together"
                ),
            };
            Ok(Box::new(EmailNotifier::new(
                config.email.smtp_host.clone(),
                config.email.smtp_port,
                from,
                credentials,
                config.email.tls_mode,
            )))
        }
    }
}

pub fn resolve_target(config: &Config, team: &str) -> Option<String> {
    config
        .notifications
        .team_channels
        .get(team)
        .or_else(|| config.notifications.team_channels.get("default"))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_team_target_with_default_fallback() {
        let mut config = Config::default();
        config
            .notifications
            .team_channels
            .insert("Email".to_owned(), "email-channel@example.test".to_owned());
        config
            .notifications
            .team_channels
            .insert("default".to_owned(), "default@example.test".to_owned());
        assert_eq!(
            resolve_target(&config, "Email").as_deref(),
            Some("email-channel@example.test")
        );
        assert_eq!(
            resolve_target(&config, "Unknown").as_deref(),
            Some("default@example.test")
        );
        config.notifications.team_channels.clear();
        assert_eq!(resolve_target(&config, "Email"), None);
    }

    #[test]
    fn email_backend_requires_from_address() {
        let mut config = Config::default();
        config.notifications.backend = NotificationBackend::Email;
        assert!(build_notifier(&config.notifications).is_err());
        config.notifications.email.from_address = Some("sd-bot@example.test".to_owned());
        assert!(build_notifier(&config.notifications).is_ok());
    }

    #[test]
    fn email_backend_loads_credentials_from_password_file() {
        let dir = tempfile::tempdir().unwrap();
        let password_file = dir.path().join("smtp-password");
        std::fs::write(&password_file, "smtp-secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&password_file, std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let mut config = Config::default();
        config.notifications.backend = NotificationBackend::Email;
        config.notifications.email.from_address = Some("sd-bot@example.test".to_owned());
        config.notifications.email.username = Some("bot".to_owned());
        config.notifications.email.password_file = Some(password_file);
        assert!(build_notifier(&config.notifications).is_ok());
        config.notifications.email.password_file = None;
        assert!(build_notifier(&config.notifications).is_err());
    }

    #[test]
    fn slack_backend_builds_without_webhook_until_send() {
        let config = Config::default();
        let notifier = build_notifier(&config.notifications).unwrap();
        assert!(notifier.send(None, "hello").is_err());
    }

    #[test]
    fn slack_backend_loads_webhook_url_from_secret_file() {
        let dir = tempfile::tempdir().unwrap();
        let url_file = dir.path().join("slack_webhook_url");
        std::fs::write(&url_file, "https://hooks.example/services/secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&url_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut config = Config::default();
        config.notifications.slack.webhook_url_file = Some(url_file);
        assert!(build_notifier(&config.notifications).is_ok());
        config.notifications.slack.webhook_url_file = Some(dir.path().join("missing"));
        assert!(build_notifier(&config.notifications).is_err());
    }

    #[test]
    fn slack_webhook_rejects_insecure_http_and_redacts_secret() {
        let notifier = SlackWebhookNotifier::new(
            Some("http://hooks.example/services/secret".to_owned()),
            false,
        );
        let error = notifier.send(None, "hello").unwrap_err().to_string();
        assert!(!error.contains("secret"));
        assert!(error.contains("hooks.example"));
        let allowed = SlackWebhookNotifier::new(Some("not a url".to_owned()), true);
        assert!(allowed.send(None, "hello").is_err());
    }

    #[test]
    fn email_notifier_rejects_missing_target() {
        let notifier = EmailNotifier::new(
            "localhost".to_owned(),
            25,
            "sd-bot@example.test".to_owned(),
            None,
            TlsMode::Starttls,
        );
        assert!(notifier.send(None, "hello").is_err());
        assert!(notifier.send(Some("not-an-email"), "hello").is_err());
    }

    #[test]
    fn slack_webhook_uses_configured_url_without_network_on_invalid_url() {
        let notifier = SlackWebhookNotifier::new(Some("not a url".to_owned()), false);
        assert!(notifier.send(None, "hello").is_err());
        assert!(notifier.send(Some("bad url"), "hello").is_err());
    }

    #[test]
    fn email_notifier_rejects_invalid_from() {
        let notifier = EmailNotifier::new(
            "localhost".to_owned(),
            25,
            "not-an-email".to_owned(),
            None,
            TlsMode::Starttls,
        );
        assert!(
            notifier
                .send(Some("recipient@example.test"), "hello")
                .is_err()
        );
    }

    #[test]
    fn email_notifier_accepts_credentials_construction() {
        let notifier = EmailNotifier::new(
            "localhost".to_owned(),
            25,
            "sd-bot@example.test".to_owned(),
            Some(Credentials::new("user".to_owned(), "pass".to_owned())),
            TlsMode::Starttls,
        );
        assert!(notifier.send(Some("bad"), "hello").is_err());
    }
}
