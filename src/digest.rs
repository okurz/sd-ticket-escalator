use std::collections::BTreeMap;

use crate::planner::{EscalationAction, RequestAssessment};

pub fn render_digest(assessments: &[RequestAssessment]) -> String {
    let items: Vec<&RequestAssessment> = assessments
        .iter()
        .filter(|assessment| {
            assessment.classification.needs_escalation() && !assessment.llm_suppressed
        })
        .collect();
    let mut output = String::from("# SD ticket escalator weekly digest\n");
    if items.is_empty() {
        output.push_str("\nNo open requests without a substantive reply.\n");
    } else {
        output.push_str("\n## By requester\n");
        let mut by_requester: BTreeMap<&str, Vec<&RequestAssessment>> = BTreeMap::new();
        for assessment in &items {
            by_requester
                .entry(assessment.requester.as_str())
                .or_default()
                .push(assessment);
        }
        for (requester, entries) in by_requester {
            output.push_str(&format!("\n### {requester}\n"));
            for assessment in entries {
                output.push_str(&format!("- {}\n", detail_line(assessment)));
            }
        }

        output.push_str("\n## By team\n");
        let mut by_team: BTreeMap<String, Vec<&RequestAssessment>> = BTreeMap::new();
        for assessment in &items {
            if assessment.teams.is_empty() {
                by_team
                    .entry("unassigned".to_owned())
                    .or_default()
                    .push(assessment);
            } else {
                for team in &assessment.teams {
                    by_team.entry(team.clone()).or_default().push(assessment);
                }
            }
        }
        for (team, entries) in by_team {
            output.push_str(&format!("\n### {team}\n"));
            for assessment in entries {
                output.push_str(&format!(
                    "- {} (requester: {})\n",
                    detail_line(assessment),
                    assessment.requester
                ));
            }
        }
    }

    let process_instances: Vec<&RequestAssessment> = assessments
        .iter()
        .filter(|assessment| {
            !assessment.llm_suppressed
                && (assessment.reminder_sent
                    || matches!(
                        assessment.next_action,
                        Some(EscalationAction::Reminder { .. })
                    ))
        })
        .collect();
    if !process_instances.is_empty() {
        output.push_str("\n## Process problem instances\n");
        for assessment in process_instances {
            let teams = if assessment.teams.is_empty() {
                "unassigned".to_owned()
            } else {
                assessment.teams.join(", ")
            };
            output.push_str(&format!(
                "- [{}]({}): state={}, age={} days, threshold={} days, impact={}, urgency={}, teams={}, requester={}\n",
                assessment.request_key,
                assessment.url,
                assessment.classification.label(),
                assessment.age_days,
                assessment.threshold_days,
                assessment.impact.as_deref().unwrap_or("unknown"),
                assessment.urgency.as_deref().unwrap_or("unknown"),
                teams,
                assessment.requester
            ));
        }
    }

    let llm_decisions: Vec<&RequestAssessment> = assessments
        .iter()
        .filter(|assessment| assessment.llm_decision.is_some())
        .collect();
    if !llm_decisions.is_empty() {
        output.push_str("\n## LLM triage decisions\n");
        for assessment in llm_decisions {
            let decision = assessment
                .llm_decision
                .as_ref()
                .expect("filtered to decisions");
            let reason = decision.reason.replace(['\r', '\n'], " ");
            output.push_str(&format!(
                "- [{}]({}): decision={}, confidence={}%, outcome={}, reason={}\n",
                assessment.request_key,
                assessment.url,
                decision.decision.as_str(),
                decision.confidence_percent,
                if assessment.llm_suppressed {
                    "suppressed"
                } else {
                    "kept"
                },
                reason
            ));
        }
    }
    output
}

fn detail_line(assessment: &RequestAssessment) -> String {
    let action = assessment
        .next_action
        .as_ref()
        .map(EscalationAction::stage_label)
        .unwrap_or("none");
    let llm = assessment
        .llm_decision
        .as_ref()
        .map(|decision| format!(", llm={}", decision.decision.as_str()))
        .unwrap_or_default();
    format!(
        "[{}]({}): state={}, age={} days, threshold={} days, next={}{}",
        assessment.request_key,
        assessment.url,
        assessment.classification.label(),
        assessment.age_days,
        assessment.threshold_days,
        action,
        llm
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Classification;
    use crate::llm::{LlmDecisionRecord, LlmVerdict};

    fn assessment(
        key: &str,
        requester: &str,
        teams: Vec<&str>,
        classification: Classification,
    ) -> RequestAssessment {
        RequestAssessment {
            request_key: key.to_owned(),
            url: format!("https://sd.example.com/servicedesk/customer/portal/1/{key}"),
            requester: requester.to_owned(),
            teams: teams.into_iter().map(str::to_owned).collect(),
            impact: Some("Medium".to_owned()),
            urgency: Some("High".to_owned()),
            classification,
            age_days: 5,
            threshold_days: 3,
            next_action: None,
            reminder_sent: false,
            linked_ticket_key: None,
            chat_nudge_sent: false,
            snoozed_until: None,
            llm_decision: None,
            llm_suppressed: false,
        }
    }

    #[test]
    fn empty_digest_reports_nothing_open() {
        let digest = render_digest(&[]);
        assert!(digest.contains("No open requests without a substantive reply."));
    }

    #[test]
    fn digest_groups_by_requester_and_team() {
        let assessments = vec![
            assessment(
                "SD-1",
                "alice@example.com",
                vec!["Email", "Storage"],
                Classification::NeverAnswered,
            ),
            assessment(
                "SD-2",
                "bob@example.com",
                vec!["Email"],
                Classification::TriageNoticeOnly,
            ),
            assessment(
                "SD-3",
                "alice@example.com",
                vec!["Email"],
                Classification::WaitingOnRequester,
            ),
        ];
        let digest = render_digest(&assessments);
        assert!(digest.contains("### alice@example.com"));
        assert!(digest.contains("### bob@example.com"));
        assert!(digest.contains("### Email"));
        assert!(digest.contains("### Storage"));
        assert!(digest.contains("SD-1"));
        assert!(digest.contains("SD-2"));
        assert!(!digest.contains("SD-3"));
    }

    #[test]
    fn digest_marks_unassigned_team() {
        let assessments = vec![assessment(
            "SD-1",
            "alice@example.com",
            vec![],
            Classification::ItOwesReply,
        )];
        let digest = render_digest(&assessments);
        assert!(digest.contains("### unassigned"));
        assert!(digest.contains("state=IT owes a reply"));
    }

    #[test]
    fn digest_lists_process_problem_instances() {
        let mut reminder = assessment(
            "SD-1",
            "alice@example.com",
            vec!["Email"],
            Classification::NeverAnswered,
        );
        reminder.next_action = Some(EscalationAction::Reminder {
            request_key: "SD-1".to_owned(),
            body: "reminder".to_owned(),
        });
        let mut waiting = assessment(
            "SD-2",
            "bob@example.com",
            vec!["Email"],
            Classification::WaitingOnRequester,
        );
        waiting.reminder_sent = true;
        let digest = render_digest(&[reminder, waiting]);
        assert!(digest.contains("## Process problem instances"));
        let section = digest.split("## Process problem instances").nth(1).unwrap();
        assert!(section.contains("SD-1"));
        assert!(section.contains("SD-2"));
        assert!(section.contains("impact=Medium"));
        assert!(section.contains("urgency=High"));
    }

    #[test]
    fn digest_hides_llm_suppressed_requests_but_records_decisions() {
        let mut parked = assessment(
            "SD-1",
            "alice@example.com",
            vec!["Email"],
            Classification::NeverAnswered,
        );
        parked.reminder_sent = true;
        parked.llm_suppressed = true;
        parked.llm_decision = Some(LlmDecisionRecord {
            fingerprint: "sd-1:id=1".to_owned(),
            decision: LlmVerdict::ParkedNoReplyNeeded,
            reason: "Waiting on external vendor".to_owned(),
            confidence_percent: 90,
            decided_at_ms: 10,
        });
        let mut active = assessment(
            "SD-2",
            "bob@example.com",
            vec!["Email"],
            Classification::NeverAnswered,
        );
        active.llm_decision = Some(LlmDecisionRecord {
            fingerprint: "sd-2:id=2".to_owned(),
            decision: LlmVerdict::SubstantiveReplyNeeded,
            reason: "Triage notice only".to_owned(),
            confidence_percent: 95,
            decided_at_ms: 10,
        });

        let digest = render_digest(&[parked, active]);
        let actionable = digest.split("## LLM triage decisions").next().unwrap();
        assert!(!actionable.contains("SD-1"));
        assert!(!actionable.contains("## Process problem instances"));
        assert!(actionable.contains("SD-2"));
        assert!(actionable.contains("llm=substantive_reply_needed"));
        let section = digest.split("## LLM triage decisions").nth(1).unwrap();
        assert!(section.contains("SD-1"));
        assert!(section.contains("decision=parked_no_reply_needed"));
        assert!(section.contains("confidence=90%"));
        assert!(section.contains("outcome=suppressed"));
        assert!(section.contains("Waiting on external vendor"));
        assert!(section.contains("SD-2"));
        assert!(section.contains("outcome=kept"));
    }

    #[test]
    fn digest_with_only_llm_suppressed_requests_keeps_decisions_section() {
        let mut parked = assessment(
            "SD-1",
            "alice@example.com",
            vec!["Email"],
            Classification::NeverAnswered,
        );
        parked.reminder_sent = true;
        parked.llm_suppressed = true;
        parked.llm_decision = Some(LlmDecisionRecord {
            fingerprint: "sd-1:id=1".to_owned(),
            decision: LlmVerdict::ParkedNoReplyNeeded,
            reason: "Waiting on external vendor".to_owned(),
            confidence_percent: 90,
            decided_at_ms: 10,
        });
        let digest = render_digest(&[parked]);
        let actionable = digest.split("## LLM triage decisions").next().unwrap();
        assert!(actionable.contains("No open requests without a substantive reply."));
        assert!(!actionable.contains("SD-1"));
        assert!(!actionable.contains("## Process problem instances"));
        assert!(digest.contains("outcome=suppressed"));
    }
}
