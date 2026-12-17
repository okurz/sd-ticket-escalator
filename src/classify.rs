use serde_json::Value;

use crate::sd::{ApiUser, Comment, Request};

pub const ESCALATION_MARKER_PREFIX: &str = "[sd-ticket-escalator:";
pub const TRIAGE_NOTICE_PHRASE: &str = "the ticket has been assigned to the responsible team";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classification {
    NeverAnswered,
    TriageNoticeOnly,
    ItOwesReply,
    WaitingOnRequester,
    WaitingOnApprovers { approvers: Vec<String> },
}

impl Classification {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NeverAnswered => "never answered",
            Self::TriageNoticeOnly => "triage notice only",
            Self::ItOwesReply => "IT owes a reply",
            Self::WaitingOnRequester => "waiting on requester",
            Self::WaitingOnApprovers { .. } => "waiting on approvers",
        }
    }

    pub fn needs_escalation(&self) -> bool {
        matches!(
            self,
            Self::NeverAnswered | Self::TriageNoticeOnly | Self::ItOwesReply
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassificationResult {
    pub classification: Classification,
    pub reference_ms: i64,
    pub public_comment_count: usize,
    pub substantive_reply_count: usize,
}

pub fn classify(request: &Request, comments: &[Comment]) -> ClassificationResult {
    let created_ms = request.created_date.millis().unwrap_or_default();
    let approvers = request_approvers(request);
    if !approvers.is_empty() {
        return ClassificationResult {
            classification: Classification::WaitingOnApprovers { approvers },
            reference_ms: created_ms,
            public_comment_count: comments.iter().filter(|comment| comment.public).count(),
            substantive_reply_count: 0,
        };
    }

    let mut sorted: Vec<&Comment> = comments.iter().filter(|comment| comment.public).collect();
    sorted.sort_by_key(|comment| comment.created.millis().unwrap_or_default());

    let mut saw_triage_notice = false;
    let mut effective: Vec<(i64, &Comment)> = Vec::new();
    for comment in sorted {
        let lowered = comment.body.to_ascii_lowercase();
        if lowered.contains(TRIAGE_NOTICE_PHRASE) {
            saw_triage_notice = true;
            continue;
        }
        if comment.body.contains(ESCALATION_MARKER_PREFIX) {
            continue;
        }
        let millis = comment.created.millis().unwrap_or_default();
        effective.push((millis, comment));
    }

    let substantive_reply_count = effective
        .iter()
        .filter(|(_, comment)| !is_requester(&comment.author, &request.reporter))
        .count();
    let public_comment_count = comments.iter().filter(|comment| comment.public).count();

    if substantive_reply_count == 0 {
        return ClassificationResult {
            classification: if saw_triage_notice {
                Classification::TriageNoticeOnly
            } else {
                Classification::NeverAnswered
            },
            reference_ms: created_ms,
            public_comment_count,
            substantive_reply_count,
        };
    }

    let (last_ms, last_comment) = effective
        .last()
        .expect("substantive reply implies effective comment");
    let classification = if is_requester(&last_comment.author, &request.reporter) {
        Classification::ItOwesReply
    } else {
        Classification::WaitingOnRequester
    };
    ClassificationResult {
        classification,
        reference_ms: *last_ms,
        public_comment_count,
        substantive_reply_count,
    }
}

pub fn request_approvers(request: &Request) -> Vec<String> {
    let mut approvers = Vec::new();
    for field in &request.request_field_values {
        let lower_label = field.label.to_ascii_lowercase();
        if field.field_id == "customfield_10201"
            || lower_label.contains("approver")
            || lower_label.contains("line manager")
        {
            approvers.extend(extract_approvers(&field.value));
        }
    }
    approvers
}

fn extract_approvers(value: &Value) -> Vec<String> {
    match value {
        Value::Null => Vec::new(),
        Value::String(text) => {
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![text.trim().to_owned()]
            }
        }
        Value::Array(items) => items.iter().flat_map(extract_approver_item).collect(),
        Value::Object(_) => extract_approver_item(value),
        _ => Vec::new(),
    }
}

fn extract_approver_item(value: &Value) -> Vec<String> {
    if let Some(text) = value.as_str() {
        return extract_approvers(&Value::String(text.to_owned()));
    }
    let object = match value.as_object() {
        Some(object) => object,
        None => return Vec::new(),
    };
    for key in ["displayName", "emailAddress", "name", "value"] {
        if let Some(text) = object.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return vec![text.trim().to_owned()];
        }
    }
    Vec::new()
}

pub fn is_requester(author: &ApiUser, reporter: &ApiUser) -> bool {
    same_user(author, reporter)
}

fn same_user(left: &ApiUser, right: &ApiUser) -> bool {
    let comparisons = [
        (left.email_address.as_str(), right.email_address.as_str()),
        (left.name.as_str(), right.name.as_str()),
        (left.key.as_str(), right.key.as_str()),
    ];
    comparisons
        .into_iter()
        .any(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sd::{ApiTimestamp, CurrentStatus, RequestField};
    use serde_json::json;

    fn user(name: &str) -> ApiUser {
        ApiUser {
            name: name.to_owned(),
            email_address: name.to_owned(),
            display_name: name.to_owned(),
            ..ApiUser::default()
        }
    }

    fn request(fields: Vec<RequestField>) -> Request {
        Request {
            key: "SD-1".to_owned(),
            request_type_id: "18".to_owned(),
            service_desk_id: "1".to_owned(),
            created_date: ApiTimestamp {
                epoch_millis: Some(1_000),
                iso8601: String::new(),
            },
            current_status: CurrentStatus {
                status: "Waiting for support".to_owned(),
            },
            reporter: user("requester@example.com"),
            request_field_values: fields,
        }
    }

    fn comment(id: &str, author: &str, millis: i64, body: &str) -> Comment {
        Comment {
            id: id.to_owned(),
            public: true,
            author: user(author),
            body: body.to_owned(),
            created: ApiTimestamp {
                epoch_millis: Some(millis),
                iso8601: String::new(),
            },
        }
    }

    #[test]
    fn never_answered_without_comments() {
        let result = classify(&request(vec![]), &[]);
        assert_eq!(result.classification, Classification::NeverAnswered);
        assert_eq!(result.reference_ms, 1_000);
        assert!(result.classification.needs_escalation());
    }

    #[test]
    fn triage_notice_is_not_a_substantive_reply() {
        let comments = vec![comment(
            "1",
            "it@example.com",
            2_000,
            "The Ticket has been assigned to the responsible Team",
        )];
        let result = classify(&request(vec![]), &comments);
        assert_eq!(result.classification, Classification::TriageNoticeOnly);
        assert_eq!(result.substantive_reply_count, 0);
        assert!(result.classification.needs_escalation());
    }

    #[test]
    fn substantive_it_reply_means_waiting_on_requester() {
        let comments = vec![comment("1", "it@example.com", 2_000, "Working on it")];
        let result = classify(&request(vec![]), &comments);
        assert_eq!(result.classification, Classification::WaitingOnRequester);
        assert!(!result.classification.needs_escalation());
    }

    #[test]
    fn requester_followup_after_reply_means_it_owes_reply() {
        let comments = vec![
            comment("1", "it@example.com", 2_000, "Need details"),
            comment("2", "requester@example.com", 3_000, "Details attached"),
        ];
        let result = classify(&request(vec![]), &comments);
        assert_eq!(result.classification, Classification::ItOwesReply);
        assert_eq!(result.reference_ms, 3_000);
    }

    #[test]
    fn internal_comments_are_ignored() {
        let mut internal = comment("1", "it@example.com", 2_000, "Internal notes");
        internal.public = false;
        let result = classify(&request(vec![]), &[internal]);
        assert_eq!(result.classification, Classification::NeverAnswered);
    }

    #[test]
    fn escalation_marker_comments_do_not_count_as_replies() {
        let comments = vec![comment(
            "1",
            "bot@example.com",
            2_000,
            "Reminder text [sd-ticket-escalator:reminder]",
        )];
        let result = classify(&request(vec![]), &comments);
        assert_eq!(result.classification, Classification::NeverAnswered);
    }

    #[test]
    fn approval_gate_wins_even_without_reply() {
        let fields = vec![RequestField {
            field_id: "customfield_10201".to_owned(),
            label: "Approvers".to_owned(),
            value: json!([{"displayName": "Manager One"}, {"displayName": "Manager Two"}]),
        }];
        let result = classify(&request(fields), &[]);
        assert_eq!(
            result.classification,
            Classification::WaitingOnApprovers {
                approvers: vec!["Manager One".to_owned(), "Manager Two".to_owned()]
            }
        );
        assert!(!result.classification.needs_escalation());
    }

    #[test]
    fn empty_approver_field_is_not_gating() {
        let fields = vec![RequestField {
            field_id: "customfield_10201".to_owned(),
            label: "Approvers".to_owned(),
            value: json!([]),
        }];
        let result = classify(&request(fields), &[]);
        assert_eq!(result.classification, Classification::NeverAnswered);
    }
}
