//! Reminder, linked-ticket, and process-update message formatting.

use crate::classify::Classification;
use crate::config::Config;
use crate::sd::Request;
use crate::snooze::automated_footer;

pub const REMINDER_MARKER: &str = "[sd-ticket-escalator:reminder]";
pub const LINKED_TICKET_MARKER: &str = "[sd-ticket-escalator:linked-ticket]";

pub fn reminder_comment_body(
    config: &Config,
    request: &Request,
    url: &str,
    age_days: u32,
    threshold_days: u32,
    classification: &Classification,
) -> String {
    let addressee = reminder_addressee(config, request);
    format!(
        "{addressee}Automated reminder from sd-ticket-escalator: {} has had no substantive public reply from the Service Desk for {} days (threshold {} business days; state: {}). Please provide a concrete update on next steps, or confirm the request is waiting on the requester. If this request belongs to another team, please assign it to the responsible team.\n{}\n\n{}",
        url,
        age_days,
        threshold_days,
        classification.label(),
        REMINDER_MARKER,
        automated_footer()
    )
}

fn reminder_addressee(config: &Config, request: &Request) -> String {
    let teams = request.components();
    if let Some(mention) = teams
        .iter()
        .find_map(|team| config.escalation.team_mentions.get(team))
    {
        return format!("{} ", mention.trim());
    }
    if let Some(assignee) = individual_assignee(config, request) {
        return format!("@{assignee} ");
    }
    fallback_addressee(config, request)
}

pub(crate) fn fallback_addressee(config: &Config, request: &Request) -> String {
    if let Some(fallback) = config.escalation.fallback_addressee.as_deref() {
        let fallback = fallback.trim();
        if !fallback.is_empty() {
            return format!("{fallback} ");
        }
    }
    let teams = request.components();
    if teams.is_empty() {
        "Service Desk team: ".to_owned()
    } else {
        format!("Service Desk team ({}): ", teams.join(", "))
    }
}

fn individual_assignee(config: &Config, request: &Request) -> Option<String> {
    let assignee = request.assignee()?;
    let assignee = assignee.trim();
    let is_organization = config
        .service_desk
        .included_organizations
        .iter()
        .any(|organization| organization.eq_ignore_ascii_case(assignee));
    if assignee.is_empty()
        || assignee.eq_ignore_ascii_case("unassigned")
        || assignee.chars().any(char::is_whitespace)
        || is_organization
    {
        return None;
    }
    Some(assignee.to_owned())
}

pub fn linked_ticket_description(
    addressee: &str,
    request: &Request,
    url: &str,
    age_days: u32,
    threshold_days: u32,
    impact: Option<&str>,
    urgency: Option<&str>,
) -> String {
    format!(
        "{addressee}Linked higher-priority reminder for SD request {}.\n\nOriginal request: {} - {} ({})\nOriginal impact: {}; original urgency: {}\nReason: no substantive public reply after {} days (threshold {} business days).\nThis ticket links back to {} and keeps the original history in one place.",
        request.key,
        request.key,
        request.summary(),
        url,
        impact.unwrap_or("unknown"),
        urgency.unwrap_or("unknown"),
        age_days,
        threshold_days,
        request.key
    )
}

pub fn linked_ticket_comment_body(
    addressee: &str,
    original_key: &str,
    new_key: &str,
    age_days: u32,
    threshold_days: u32,
) -> String {
    format!(
        "{addressee}Linked higher-priority reminder ticket {new_key} created for {original_key} after {age_days} days without substantive public reply (threshold {threshold_days} business days).\n{LINKED_TICKET_MARKER} {new_key}\n\n{}",
        automated_footer()
    )
}
