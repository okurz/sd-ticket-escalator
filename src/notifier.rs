use anyhow::{Context, Result};
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{SmtpTransport, Transport};
use serde_json::json;

use crate::config::{Config, NotificationBackend, NotificationsConfig};

pub trait Notifier {
    fn send(&self, target: Option<&str>, message: &str) -> Result<()>;
}

pub struct SlackWebhookNotifier {
    default_webhook_url: Option<String>,
}

impl SlackWebhookNotifier {
    pub fn new(default_webhook_url: Option<String>) -> Self {
        Self {
            default_webhook_url,
        }
    }
}

impl Notifier for SlackWebhookNotifier {
    fn send(&self, target: Option<&str>, message: &str) -> Result<()> {
        let url = target
            .map(str::to_owned)
            .or_else(|| self.default_webhook_url.clone())
            .context("no Slack webhook URL configured")?;
        let _response = ureq::post(&url)
            .header("Content-Type", "application/json")
            .send_json(json!({"text": message}))
            .with_context(|| format!("POST Slack webhook {url}"))?;
        Ok(())
    }
}

pub struct EmailNotifier {
    smtp_host: String,
    smtp_port: u16,
    from_address: String,
    credentials: Option<Credentials>,
}

impl EmailNotifier {
    pub fn new(
        smtp_host: String,
        smtp_port: u16,
        from_address: String,
        credentials: Option<Credentials>,
    ) -> Self {
        Self {
            smtp_host,
            smtp_port,
            from_address,
            credentials,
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
        let mut builder = SmtpTransport::builder_dangerous(&self.smtp_host).port(self.smtp_port);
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
            config.slack.webhook_url.clone(),
        ))),
        NotificationBackend::Email => {
            let from = config
                .email
                .from_address
                .clone()
                .context("notifications.email.from_address is required for email backend")?;
            Ok(Box::new(EmailNotifier::new(
                config.email.smtp_host.clone(),
                config.email.smtp_port,
                from,
                None,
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
    fn slack_backend_builds_without_webhook_until_send() {
        let config = Config::default();
        let notifier = build_notifier(&config.notifications).unwrap();
        assert!(notifier.send(None, "hello").is_err());
    }

    #[test]
    fn email_notifier_rejects_missing_target() {
        let notifier = EmailNotifier::new(
            "localhost".to_owned(),
            25,
            "sd-bot@example.test".to_owned(),
            None,
        );
        assert!(notifier.send(None, "hello").is_err());
        assert!(notifier.send(Some("not-an-email"), "hello").is_err());
    }

    #[test]
    fn slack_webhook_uses_configured_url_without_network_on_invalid_url() {
        let notifier = SlackWebhookNotifier::new(Some("not a url".to_owned()));
        assert!(notifier.send(None, "hello").is_err());
        assert!(notifier.send(Some("bad url"), "hello").is_err());
    }

    #[test]
    fn email_notifier_rejects_invalid_from() {
        let notifier =
            EmailNotifier::new("localhost".to_owned(), 25, "not-an-email".to_owned(), None);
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
        );
        assert!(notifier.send(Some("bad"), "hello").is_err());
    }
}
