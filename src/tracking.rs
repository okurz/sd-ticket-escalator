use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::snooze::automated_footer;
use crate::state::ReminderEvent;

pub fn render_process_update(events: &[&ReminderEvent]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let dates: BTreeSet<String> = events
        .iter()
        .filter_map(|event| {
            Timestamp::from_millisecond(event.timestamp_ms)
                .ok()
                .map(|time| time.to_zoned_datetime(TimeZone::UTC).date().to_string())
        })
        .collect();
    let mut by_team: BTreeMap<String, Vec<&ReminderEvent>> = BTreeMap::new();
    for event in events {
        let team = event
            .teams
            .first()
            .cloned()
            .unwrap_or_else(|| "unassigned".to_owned());
        by_team.entry(team).or_default().push(event);
    }
    let mut output = String::new();
    output.push_str(&format!(
        "Automated update from sd-ticket-escalator: {} Service Desk request(s) needed a reminder because they had no substantive public reply within the configured threshold. Tracking these as process/workflow problem instances.\n\nDate(s): {}\nTotal: {}\n\nBy team:\n",
        events.len(),
        dates.into_iter().collect::<Vec<_>>().join(", "),
        events.len()
    ));
    for (team, mut entries) in by_team {
        entries.sort_by(|left, right| left.request_key.cmp(&right.request_key));
        output.push_str(&format!("* {team} ({})\n", entries.len()));
        for event in entries {
            output.push_str(&format!(
                "** [{}|{}] - {}, age {}d, threshold {}d, impact={}, urgency={}\n",
                event.request_key,
                event.url,
                event.classification,
                event.age_days,
                event.threshold_days,
                event.impact.as_deref().unwrap_or("unknown"),
                event.urgency.as_deref().unwrap_or("unknown")
            ));
        }
    }
    output.push_str(&format!(
        "\nReminder comments were posted on each individual request. This comment tracks the process problem instances only.\n\n{}\n",
        automated_footer()
    ));
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(key: &str, teams: Vec<&str>) -> ReminderEvent {
        ReminderEvent {
            timestamp_ms: 1_797_505_017_000,
            request_key: key.to_owned(),
            url: format!("https://sd.example.com/servicedesk/customer/portal/1/{key}"),
            classification: "triage notice only".to_owned(),
            age_days: 402,
            threshold_days: 3,
            impact: Some("Medium".to_owned()),
            urgency: Some("Medium".to_owned()),
            teams: teams.into_iter().map(str::to_owned).collect(),
            requester: "requester@example.com".to_owned(),
        }
    }

    #[test]
    fn empty_events_have_no_update() {
        let empty: Vec<&ReminderEvent> = Vec::new();
        assert_eq!(render_process_update(&empty), None);
    }

    #[test]
    fn groups_events_by_team_with_links_and_counts() {
        let events = [
            event("SD-2", vec!["Email"]),
            event("SD-1", vec!["Email"]),
            event("SD-3", vec![]),
        ];
        let refs: Vec<&ReminderEvent> = events.iter().collect();
        let comment = render_process_update(&refs).unwrap();
        assert!(comment.contains(crate::snooze::PROJECT_LINK));
        assert!(comment.contains(crate::snooze::SNOOZE_INSTRUCTION));
        assert!(comment.ends_with(&format!("{}\n", automated_footer())));
        assert!(comment.contains("Total: 3"));
        assert!(comment.contains("* Email (2)"));
        assert!(comment.contains("* unassigned (1)"));
        assert!(
            comment.contains("[SD-1|https://sd.example.com/servicedesk/customer/portal/1/SD-1]")
        );
        assert!(comment.contains("impact=Medium, urgency=Medium"));
        let email_pos = comment.find("* Email").unwrap();
        let sd1_pos = comment.find("[SD-1|").unwrap();
        let sd2_pos = comment.find("[SD-2|").unwrap();
        assert!(email_pos < sd1_pos && sd1_pos < sd2_pos);
    }
}
