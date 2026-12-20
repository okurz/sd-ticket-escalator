use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, anyhow};
use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use serde_json::{Value, json};

use crate::classify::{Classification, classify};
use crate::config::{Config, EscalationConfig, QuietPeriod, ServiceDeskConfig};
use crate::llm::{
    LlmClient, LlmDecisionRecord, LlmVerdict, SUPPRESS_MIN_CONFIDENCE_PERCENT, TriageInput,
};
use crate::notifier::{Notifier, resolve_target};
use crate::sd::{
    ApiUser, Comment, CreateRequestPayload, Request, RequestTypeField, ServiceDeskApi, ticket_url,
};
use crate::snooze::{active_snooze_until, automated_footer};
use crate::state::State;

#[derive(Debug)]
pub struct PersistError(pub anyhow::Error);

impl std::fmt::Display for PersistError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl std::error::Error for PersistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

pub const REMINDER_MARKER: &str = "[sd-ticket-escalator:reminder]";
pub const LINKED_TICKET_MARKER: &str = "[sd-ticket-escalator:linked-ticket]";

#[derive(Debug, Clone, PartialEq)]
pub enum EscalationAction {
    Reminder {
        request_key: String,
        body: String,
    },
    LinkedTicket {
        request_key: String,
        payload: CreateRequestPayload,
        age_days: u32,
        threshold_days: u32,
        addressee: String,
    },
    CompleteLinkedTicket {
        request_key: String,
        linked_ticket_key: String,
        age_days: u32,
        threshold_days: u32,
        addressee: String,
    },
    ChatNudge {
        request_key: String,
        team: String,
        channel: Option<String>,
        message: String,
    },
}

impl EscalationAction {
    pub fn stage_label(&self) -> &'static str {
        match self {
            Self::Reminder { .. } => "reminder comment",
            Self::LinkedTicket { .. } => "linked reminder ticket",
            Self::CompleteLinkedTicket { .. } => "linked reminder ticket comment",
            Self::ChatNudge { .. } => "chat nudge",
        }
    }

    pub fn request_key(&self) -> &str {
        match self {
            Self::Reminder { request_key, .. }
            | Self::LinkedTicket { request_key, .. }
            | Self::CompleteLinkedTicket { request_key, .. }
            | Self::ChatNudge { request_key, .. } => request_key,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RequestAssessment {
    pub request_key: String,
    pub url: String,
    pub requester: String,
    pub teams: Vec<String>,
    pub impact: Option<String>,
    pub urgency: Option<String>,
    pub classification: Classification,
    pub age_days: u32,
    pub threshold_days: u32,
    pub next_action: Option<EscalationAction>,
    pub reminder_sent: bool,
    pub linked_ticket_key: Option<String>,
    pub chat_nudge_sent: bool,
    pub snoozed_until: Option<Date>,
    pub llm_decision: Option<LlmDecisionRecord>,
    pub llm_suppressed: bool,
}

impl RequestAssessment {
    pub fn summary_line(&self) -> String {
        let action = self
            .next_action
            .as_ref()
            .map(EscalationAction::stage_label)
            .unwrap_or("none");
        let teams = if self.teams.is_empty() {
            "unassigned".to_owned()
        } else {
            self.teams.join(",")
        };
        let snooze = self
            .snoozed_until
            .map(|date| format!("; snoozed_until={date}"))
            .unwrap_or_default();
        let llm = self
            .llm_decision
            .as_ref()
            .map(|decision| {
                let reason = decision.reason.replace(['\r', '\n'], " ");
                format!(
                    "; llm={}; llm_confidence={}%; llm_suppressed={}; llm_reason={}",
                    decision.decision.as_str(),
                    decision.confidence_percent,
                    self.llm_suppressed,
                    reason
                )
            })
            .unwrap_or_default();
        format!(
            "{}: state={}; age_days={}; threshold_days={}; next={}; requester={}; teams={}{}{}",
            self.url,
            self.classification.label(),
            self.age_days,
            self.threshold_days,
            action,
            self.requester,
            teams,
            snooze,
            llm
        )
    }
}

pub fn plan_requests(
    api: &dyn ServiceDeskApi,
    config: &Config,
    state: &State,
    now_ms: i64,
) -> Result<Vec<RequestAssessment>> {
    plan_requests_with_llm(api, config, state, now_ms, None)
}

pub fn plan_requests_with_llm(
    api: &dyn ServiceDeskApi,
    config: &Config,
    state: &State,
    now_ms: i64,
    llm: Option<&dyn LlmClient>,
) -> Result<Vec<RequestAssessment>> {
    let api = CachingServiceDeskApi::new(api);
    let mut requests = api.list_requests()?;
    requests.sort_by(|left, right| left.key.cmp(&right.key));
    let mut assessments = Vec::new();
    for request in requests {
        if is_excluded_status(&request, &config.service_desk.exclude_statuses)
            || config.service_desk.is_ignored(&request.key)
            || !reporter_matches_scope(&request.reporter, &config.service_desk)
        {
            continue;
        }
        let comments = api.list_comments(&request.key)?;
        assessments.push(assess_request(
            &api, config, state, &request, &comments, now_ms, llm,
        )?);
    }
    Ok(assessments)
}

struct CachingServiceDeskApi<'a> {
    inner: &'a dyn ServiceDeskApi,
    request_type_fields: RefCell<HashMap<String, Vec<RequestTypeField>>>,
}

impl<'a> CachingServiceDeskApi<'a> {
    fn new(inner: &'a dyn ServiceDeskApi) -> Self {
        Self {
            inner,
            request_type_fields: RefCell::new(HashMap::new()),
        }
    }
}

impl ServiceDeskApi for CachingServiceDeskApi<'_> {
    fn list_requests(&self) -> Result<Vec<Request>> {
        self.inner.list_requests()
    }

    fn list_comments(&self, request_key: &str) -> Result<Vec<Comment>> {
        self.inner.list_comments(request_key)
    }

    fn get_request_type_fields(&self, request_type_id: &str) -> Result<Vec<RequestTypeField>> {
        if let Some(fields) = self
            .request_type_fields
            .borrow()
            .get(request_type_id)
            .cloned()
        {
            return Ok(fields);
        }
        let fields = self.inner.get_request_type_fields(request_type_id)?;
        self.request_type_fields
            .borrow_mut()
            .insert(request_type_id.to_owned(), fields.clone());
        Ok(fields)
    }

    fn add_comment(&self, request_key: &str, body: &str) -> Result<()> {
        self.inner.add_comment(request_key, body)
    }

    fn create_request(&self, payload: &CreateRequestPayload) -> Result<crate::sd::CreatedRequest> {
        self.inner.create_request(payload)
    }
}

pub fn assess_request(
    api: &dyn ServiceDeskApi,
    config: &Config,
    state: &State,
    request: &Request,
    comments: &[Comment],
    now_ms: i64,
    llm: Option<&dyn LlmClient>,
) -> Result<RequestAssessment> {
    let classification_result = classify(request, comments);
    let threshold_days = effective_threshold_days(&config.escalation, request);
    let age_days = elapsed_days(
        classification_result.reference_ms,
        now_ms,
        config.escalation.business_days,
        &config.runtime.timezone,
        &config.escalation.quiet_periods,
    )?;
    let record = state
        .requests
        .get(&request.key)
        .cloned()
        .unwrap_or_default();
    let reminder_marker_ms = marker_comment(comments, REMINDER_MARKER).map(|(millis, _)| millis);
    let linked_marker = marker_comment(comments, LINKED_TICKET_MARKER);
    let reminder_sent_ms = reminder_marker_ms.or(record.reminder_sent_at_ms);
    let linked_ticket_key = linked_marker
        .as_ref()
        .and_then(|(_, key)| key.clone())
        .or(record.linked_ticket_key.clone());
    let pending_linked = record.linked_ticket_pending && linked_marker.is_none();
    let chat_nudge_sent = record.chat_nudge_sent_at_ms.is_some();

    let llm_decision = if config.llm.enabled
        && classification_result.classification.needs_escalation()
        && let Some(client) = llm
    {
        let input = TriageInput::from_request(
            request,
            comments,
            config.llm.max_comments,
            config.llm.max_body_chars,
        );
        let fingerprint = input.cache_key(&config.llm.model);
        if let Some(cached) = record
            .llm_decision
            .clone()
            .filter(|decision| decision.fingerprint == fingerprint)
        {
            Some(cached)
        } else {
            match client.triage(&input) {
                Ok(verdict) => Some(LlmDecisionRecord {
                    fingerprint,
                    decision: verdict.decision,
                    reason: verdict.reason,
                    confidence_percent: verdict.confidence_percent,
                    decided_at_ms: now_ms,
                }),
                Err(error) => {
                    eprintln!(
                        "warning: LLM triage failed for {}: {error:#}; continuing with deterministic classification",
                        request.key
                    );
                    None
                }
            }
        }
    } else {
        None
    };
    let llm_suppressed = config.llm.enabled
        && !config.llm.force_substantive(&request.key)
        && llm_decision.as_ref().is_some_and(|decision| {
            decision.decision == LlmVerdict::ParkedNoReplyNeeded
                && decision.confidence_percent >= SUPPRESS_MIN_CONFIDENCE_PERCENT
        });

    let service_desk_id = if request.service_desk_id.is_empty() {
        config.service_desk.service_desk_id.to_string()
    } else {
        request.service_desk_id.clone()
    };
    let url = ticket_url(
        &config.service_desk.base_url,
        &service_desk_id,
        &request.key,
    );
    let today = local_date(now_ms, &config.runtime.timezone)?;
    let snoozed_until = active_snooze_until(comments, &config.service_desk.acting_account, today);
    let quiet = config.escalation.is_quiet_date(today);
    let next_action = if quiet || snoozed_until.is_some() || llm_suppressed {
        None
    } else if pending_linked {
        let key = linked_ticket_key.as_deref().ok_or_else(|| {
            anyhow!(
                "linked ticket creation for {} was interrupted before its key was recorded; inspect Service Desk and clear linked_ticket_pending in state",
                request.key
            )
        })?;
        Some(EscalationAction::CompleteLinkedTicket {
            request_key: request.key.clone(),
            linked_ticket_key: key.to_owned(),
            age_days,
            threshold_days,
            addressee: fallback_addressee(config, request),
        })
    } else if classification_result.classification.needs_escalation() {
        if let Some(reminder_ms) = reminder_sent_ms {
            plan_after_reminder(
                api,
                config,
                request,
                &url,
                age_days,
                threshold_days,
                reminder_ms,
                linked_ticket_key.as_deref(),
                chat_nudge_sent,
                now_ms,
            )?
        } else if age_days >= threshold_days {
            Some(EscalationAction::Reminder {
                request_key: request.key.clone(),
                body: reminder_comment_body(
                    config,
                    request,
                    &url,
                    age_days,
                    threshold_days,
                    &classification_result.classification,
                ),
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok(RequestAssessment {
        request_key: request.key.clone(),
        url,
        requester: requester_label(request),
        teams: request.components(),
        impact: request.field_label("customfield_10202"),
        urgency: request.field_label("customfield_10208"),
        classification: classification_result.classification,
        age_days,
        threshold_days,
        next_action,
        reminder_sent: reminder_sent_ms.is_some(),
        linked_ticket_key,
        chat_nudge_sent,
        snoozed_until,
        llm_decision,
        llm_suppressed,
    })
}

#[allow(clippy::too_many_arguments)]
fn plan_after_reminder(
    api: &dyn ServiceDeskApi,
    config: &Config,
    request: &Request,
    url: &str,
    age_days: u32,
    threshold_days: u32,
    reminder_ms: i64,
    linked_ticket_key: Option<&str>,
    chat_nudge_sent: bool,
    now_ms: i64,
) -> Result<Option<EscalationAction>> {
    let linked_eligible = linked_ticket_key.is_none()
        && !(config.escalation.linked_ticket.skip_low_impact && is_low_impact(request));
    if linked_eligible {
        let linked_due = elapsed_days(
            reminder_ms,
            now_ms,
            config.escalation.business_days,
            &config.runtime.timezone,
            &config.escalation.quiet_periods,
        )? >= config.escalation.linked_ticket_offset_days;
        if linked_due {
            return build_linked_ticket_action(api, config, request, url, age_days, threshold_days)
                .map(Some);
        }
        return Ok(None);
    }

    if chat_nudge_sent {
        return Ok(None);
    }
    let chat_due = elapsed_days(
        reminder_ms,
        now_ms,
        config.escalation.business_days,
        &config.runtime.timezone,
        &config.escalation.quiet_periods,
    )? >= config.escalation.chat_nudge_offset_days;
    if chat_due {
        Ok(Some(build_chat_nudge_action(
            config,
            request,
            url,
            age_days,
            threshold_days,
        )))
    } else {
        Ok(None)
    }
}

fn build_linked_ticket_action(
    api: &dyn ServiceDeskApi,
    config: &Config,
    request: &Request,
    url: &str,
    age_days: u32,
    threshold_days: u32,
) -> Result<EscalationAction> {
    let linked_config = &config.escalation.linked_ticket;
    let impact = request.field_label("customfield_10202");
    let urgency = request.field_label("customfield_10208");
    let target_impact = upgrade_label(&linked_config.impact_upgrade, impact.as_deref());
    let target_urgency = upgrade_label(&linked_config.urgency_upgrade, urgency.as_deref());
    let request_type_id = linked_config
        .request_type_id
        .clone()
        .unwrap_or_else(|| request.request_type_id.clone());
    let metadata = api.get_request_type_fields(&request_type_id)?;
    let mut fields: BTreeMap<String, Value> = BTreeMap::new();
    for field in &request.request_field_values {
        if matches!(
            field.field_id.as_str(),
            "summary" | "description" | "attachment"
        ) {
            continue;
        }
        if matches!(
            field.field_id.as_str(),
            "customfield_10202" | "customfield_10208"
        ) {
            continue;
        }
        let converted = convert_field_value(&field.value);
        if !converted.is_null() && converted != json!([]) {
            fields.insert(field.field_id.clone(), converted);
        }
    }
    if let Some(target) = target_impact {
        let id = choice_id(&metadata, "customfield_10202", &target).with_context(|| {
            format!("cannot resolve impact choice {target} for request type {request_type_id}")
        })?;
        fields.insert("customfield_10202".to_owned(), json!({"id": id}));
    }
    if let Some(target) = target_urgency {
        let id = choice_id(&metadata, "customfield_10208", &target).with_context(|| {
            format!("cannot resolve urgency choice {target} for request type {request_type_id}")
        })?;
        fields.insert("customfield_10208".to_owned(), json!({"id": id}));
    }
    let summary = format!("Reminder for {}: {}", request.key, request.summary());
    fields.insert("summary".to_owned(), json!(summary));
    let addressee = fallback_addressee(config, request);
    fields.insert(
        "description".to_owned(),
        json!(linked_ticket_description(
            &addressee,
            request,
            url,
            age_days,
            threshold_days,
            impact.as_deref(),
            urgency.as_deref()
        )),
    );
    let service_desk_id = if request.service_desk_id.is_empty() {
        config.service_desk.service_desk_id.to_string()
    } else {
        request.service_desk_id.clone()
    };
    Ok(EscalationAction::LinkedTicket {
        request_key: request.key.clone(),
        payload: CreateRequestPayload {
            service_desk_id,
            request_type_id,
            request_field_values: fields,
        },
        age_days,
        threshold_days,
        addressee,
    })
}

fn build_chat_nudge_action(
    config: &Config,
    request: &Request,
    url: &str,
    age_days: u32,
    threshold_days: u32,
) -> EscalationAction {
    let team = request
        .components()
        .into_iter()
        .next()
        .unwrap_or_else(|| "Unassigned".to_owned());
    let channel = resolve_target(config, &team);
    let message = format!(
        "SD request {} ({}) has no substantive public reply after {} days (threshold {} business days). Team: {}. Blocked: {}. Please follow up.",
        url,
        request.summary(),
        age_days,
        threshold_days,
        team,
        request.summary()
    );
    EscalationAction::ChatNudge {
        request_key: request.key.clone(),
        team,
        channel,
        message,
    }
}

pub fn execute_action(
    api: &dyn ServiceDeskApi,
    notifier: &dyn Notifier,
    state: &mut State,
    action: &EscalationAction,
    now_ms: i64,
) -> Result<()> {
    let mut noop = |_state: &State| Ok(());
    execute_action_with_persist(api, notifier, state, action, now_ms, &mut noop)
}

pub fn execute_action_with_persist(
    api: &dyn ServiceDeskApi,
    notifier: &dyn Notifier,
    state: &mut State,
    action: &EscalationAction,
    now_ms: i64,
    persist: &mut dyn FnMut(&State) -> Result<()>,
) -> Result<()> {
    match action {
        EscalationAction::Reminder { request_key, body } => {
            api.add_comment(request_key, body)?;
            state.record_mut(request_key).reminder_sent_at_ms = Some(now_ms);
            persist_state(state, persist)?;
        }
        EscalationAction::LinkedTicket {
            request_key,
            payload,
            age_days,
            threshold_days,
            addressee,
        } => {
            let record = state.record_mut(request_key);
            record.linked_ticket_pending = true;
            record.linked_ticket_key = None;
            record.linked_ticket_sent_at_ms = None;
            persist_state(state, persist)?;
            let created = api.create_request(payload)?;
            let record = state.record_mut(request_key);
            record.linked_ticket_key = Some(created.issue_key.clone());
            persist_state(state, persist)?;
            let body = linked_ticket_comment_body(
                addressee,
                request_key,
                &created.issue_key,
                *age_days,
                *threshold_days,
            );
            api.add_comment(request_key, &body)?;
            let record = state.record_mut(request_key);
            record.linked_ticket_pending = false;
            record.linked_ticket_sent_at_ms = Some(now_ms);
            persist_state(state, persist)?;
        }
        EscalationAction::CompleteLinkedTicket {
            request_key,
            linked_ticket_key,
            age_days,
            threshold_days,
            addressee,
        } => {
            let body = linked_ticket_comment_body(
                addressee,
                request_key,
                linked_ticket_key,
                *age_days,
                *threshold_days,
            );
            api.add_comment(request_key, &body)?;
            let record = state.record_mut(request_key);
            record.linked_ticket_pending = false;
            record.linked_ticket_key = Some(linked_ticket_key.clone());
            record.linked_ticket_sent_at_ms = Some(now_ms);
            persist_state(state, persist)?;
        }
        EscalationAction::ChatNudge {
            request_key,
            channel,
            message,
            ..
        } => {
            notifier.send(channel.as_deref(), message)?;
            state.record_mut(request_key).chat_nudge_sent_at_ms = Some(now_ms);
            persist_state(state, persist)?;
        }
    }
    Ok(())
}

fn persist_state(state: &State, persist: &mut dyn FnMut(&State) -> Result<()>) -> Result<()> {
    persist(state).map_err(|error| anyhow::Error::new(PersistError(error)))
}

pub fn effective_threshold_days(config: &EscalationConfig, request: &Request) -> u32 {
    let mut matched = Vec::new();
    if let Some(label) = request.field_label("customfield_10202")
        && let Some(days) = lookup_case_insensitive(&config.threshold_days_by_impact, &label)
    {
        matched.push(*days);
    }
    if let Some(label) = request.field_label("customfield_10208")
        && let Some(days) = lookup_case_insensitive(&config.threshold_days_by_urgency, &label)
    {
        matched.push(*days);
    }
    matched.into_iter().min().unwrap_or(config.threshold_days)
}

pub fn elapsed_days(
    reference_ms: i64,
    now_ms: i64,
    business_days: bool,
    timezone: &str,
    quiet_periods: &[QuietPeriod],
) -> Result<u32> {
    if now_ms <= reference_ms {
        return Ok(0);
    }
    let tz = TimeZone::get(timezone).with_context(|| format!("unknown timezone {timezone}"))?;
    let reference = Timestamp::from_millisecond(reference_ms)
        .context("invalid reference timestamp")?
        .to_zoned_datetime(tz.clone())
        .date();
    let now = Timestamp::from_millisecond(now_ms)
        .context("invalid current timestamp")?
        .to_zoned_datetime(tz)
        .date();
    if !business_days {
        return Ok((now - reference).get_days().max(0) as u32);
    }
    let mut days = 0;
    let mut date = reference;
    while date < now {
        date = date.tomorrow().context("date overflow")?;
        if !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
            && !quiet_periods.iter().any(|period| period.contains(date))
        {
            days += 1;
        }
    }
    Ok(days)
}

fn local_date(ms: i64, timezone: &str) -> Result<Date> {
    let tz = TimeZone::get(timezone).with_context(|| format!("unknown timezone {timezone}"))?;
    let timestamp = Timestamp::from_millisecond(ms).context("invalid timestamp")?;
    Ok(timestamp.to_zoned_datetime(tz).date())
}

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

fn fallback_addressee(config: &Config, request: &Request) -> String {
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

fn is_excluded_status(request: &Request, excluded: &[String]) -> bool {
    excluded
        .iter()
        .any(|status| status.eq_ignore_ascii_case(&request.current_status.status))
}

fn reporter_matches_scope(reporter: &ApiUser, config: &ServiceDeskConfig) -> bool {
    if config.include_unlisted_reporters || config.included_reporters.is_empty() {
        return true;
    }
    config
        .included_reporters
        .iter()
        .any(|candidate| reporter_matches_entry(reporter, candidate))
}

fn reporter_matches_entry(reporter: &ApiUser, candidate: &str) -> bool {
    let candidate = normalize_reporter_value(candidate);
    if candidate.is_empty() {
        return false;
    }
    let fields = [
        reporter.email_address.as_str(),
        reporter.name.as_str(),
        reporter.display_name.as_str(),
    ];
    if fields
        .into_iter()
        .any(|field| normalize_reporter_value(field) == candidate)
    {
        return true;
    }
    reporter
        .email_address
        .split_once('@')
        .is_some_and(|(local, _)| normalize_reporter_value(local) == candidate)
}

fn normalize_reporter_value(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn requester_label(request: &Request) -> String {
    if !request.reporter.email_address.is_empty() {
        return request.reporter.email_address.clone();
    }
    if !request.reporter.name.is_empty() {
        return request.reporter.name.clone();
    }
    request.reporter.display_name.clone()
}

fn is_low_impact(request: &Request) -> bool {
    request
        .field_label("customfield_10202")
        .map(|label| label.eq_ignore_ascii_case("Low"))
        .unwrap_or(false)
}

fn lookup_case_insensitive<'a>(map: &'a BTreeMap<String, u32>, key: &str) -> Option<&'a u32> {
    map.iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

fn upgrade_label(map: &BTreeMap<String, String>, label: Option<&str>) -> Option<String> {
    let label = label?;
    map.iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(label))
        .map(|(_, target)| target.clone())
        .or_else(|| Some(label.to_owned()))
}

fn choice_id(metadata: &[RequestTypeField], field_id: &str, label: &str) -> Result<String> {
    let field = metadata
        .iter()
        .find(|field| field.field_id == field_id)
        .with_context(|| format!("missing field metadata for {field_id}"))?;
    field
        .valid_values
        .iter()
        .find(|choice| choice.label.eq_ignore_ascii_case(label))
        .map(|choice| choice.value.clone())
        .with_context(|| format!("missing choice {label} for {field_id}"))
}

fn convert_field_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let converted: Vec<Value> = items
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(Value::as_str)
                        .map(|id| json!({"id": id}))
                        .or_else(|| {
                            if (item.is_object() && item.get("id").is_none())
                                || matches!(
                                    item,
                                    Value::String(_) | Value::Number(_) | Value::Bool(_)
                                )
                            {
                                Some(item.clone())
                            } else {
                                None
                            }
                        })
                })
                .collect();
            if converted.is_empty() {
                Value::Null
            } else {
                Value::Array(converted)
            }
        }
        Value::Object(map) => match map.get("id").and_then(Value::as_str) {
            Some(id) => json!({"id": id}),
            None => value.clone(),
        },
        _ => value.clone(),
    }
}

fn marker_comment(comments: &[Comment], marker: &str) -> Option<(i64, Option<String>)> {
    let mut matches: Vec<&Comment> = comments
        .iter()
        .filter(|comment| comment.public && comment.body.contains(marker))
        .collect();
    matches.sort_by_key(|comment| comment.created.millis().unwrap_or_default());
    let comment = matches.last()?;
    let millis = comment.created.millis().unwrap_or_default();
    let key = if marker == LINKED_TICKET_MARKER {
        comment
            .body
            .split_once(marker)
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .filter(|token| token.starts_with("SD-"))
            .map(str::to_owned)
    } else {
        None
    };
    Some((millis, key))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use crate::classify::Classification;
    use crate::llm::TriageVerdict;
    use crate::notifier::Notifier;
    use crate::sd::{ApiTimestamp, ApiUser, CurrentStatus, RequestField};

    struct MockApi {
        requests: Vec<Request>,
        comments: HashMap<String, Vec<Comment>>,
        fields: HashMap<String, Vec<RequestTypeField>>,
        added_comments: RefCell<Vec<(String, String)>>,
        created: RefCell<Vec<CreateRequestPayload>>,
        fail_comment: std::cell::Cell<bool>,
        field_fetches: RefCell<Vec<String>>,
    }

    impl MockApi {
        fn new(requests: Vec<Request>, comments: HashMap<String, Vec<Comment>>) -> Self {
            Self {
                requests,
                comments,
                fields: HashMap::new(),
                added_comments: RefCell::new(Vec::new()),
                created: RefCell::new(Vec::new()),
                fail_comment: std::cell::Cell::new(false),
                field_fetches: RefCell::new(Vec::new()),
            }
        }

        fn with_fields(mut self, request_type_id: &str, fields: Vec<RequestTypeField>) -> Self {
            self.fields.insert(request_type_id.to_owned(), fields);
            self
        }
    }

    impl ServiceDeskApi for MockApi {
        fn list_requests(&self) -> Result<Vec<Request>> {
            Ok(self.requests.clone())
        }

        fn list_comments(&self, request_key: &str) -> Result<Vec<Comment>> {
            Ok(self.comments.get(request_key).cloned().unwrap_or_default())
        }

        fn get_request_type_fields(&self, request_type_id: &str) -> Result<Vec<RequestTypeField>> {
            self.field_fetches
                .borrow_mut()
                .push(request_type_id.to_owned());
            Ok(self
                .fields
                .get(request_type_id)
                .cloned()
                .unwrap_or_default())
        }

        fn add_comment(&self, request_key: &str, body: &str) -> Result<()> {
            if self.fail_comment.get() {
                anyhow::bail!("comment failed");
            }
            self.added_comments
                .borrow_mut()
                .push((request_key.to_owned(), body.to_owned()));
            Ok(())
        }

        fn create_request(
            &self,
            payload: &CreateRequestPayload,
        ) -> Result<crate::sd::CreatedRequest> {
            self.created.borrow_mut().push(payload.clone());
            Ok(crate::sd::CreatedRequest {
                issue_key: "SD-99".to_owned(),
            })
        }
    }

    struct MockNotifier {
        sent: RefCell<Vec<(Option<String>, String)>>,
    }

    impl MockNotifier {
        fn new() -> Self {
            Self {
                sent: RefCell::new(Vec::new()),
            }
        }
    }

    impl Notifier for MockNotifier {
        fn send(&self, target: Option<&str>, message: &str) -> Result<()> {
            self.sent
                .borrow_mut()
                .push((target.map(str::to_owned), message.to_owned()));
            Ok(())
        }
    }

    struct MockLlm {
        verdict: std::result::Result<TriageVerdict, String>,
        calls: std::cell::Cell<usize>,
        inputs: RefCell<Vec<TriageInput>>,
    }

    impl MockLlm {
        fn new(decision: LlmVerdict, reason: &str, confidence_percent: u8) -> Self {
            Self {
                verdict: Ok(TriageVerdict {
                    decision,
                    reason: reason.to_owned(),
                    confidence_percent,
                }),
                calls: std::cell::Cell::new(0),
                inputs: RefCell::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                verdict: Err("LLM outage".to_owned()),
                calls: std::cell::Cell::new(0),
                inputs: RefCell::new(Vec::new()),
            }
        }
    }

    impl LlmClient for MockLlm {
        fn triage(&self, input: &TriageInput) -> Result<TriageVerdict> {
            self.calls.set(self.calls.get() + 1);
            self.inputs.borrow_mut().push(input.clone());
            self.verdict
                .clone()
                .map_err(|message| anyhow::anyhow!(message))
        }
    }

    fn ms(iso8601: &str) -> i64 {
        Timestamp::strptime("%Y-%m-%dT%H:%M:%S%z", iso8601)
            .unwrap()
            .as_millisecond()
    }

    fn user(name: &str) -> ApiUser {
        ApiUser {
            name: name.to_owned(),
            email_address: name.to_owned(),
            display_name: name.to_owned(),
            ..ApiUser::default()
        }
    }

    fn request(key: &str, created_ms: i64, impact: &str, urgency: &str) -> Request {
        Request {
            key: key.to_owned(),
            request_type_id: "18".to_owned(),
            service_desk_id: "1".to_owned(),
            created_date: ApiTimestamp {
                epoch_millis: Some(created_ms),
                iso8601: String::new(),
            },
            current_status: CurrentStatus {
                status: "Waiting for support".to_owned(),
            },
            reporter: user("requester@example.com"),
            request_field_values: vec![
                RequestField {
                    field_id: "summary".to_owned(),
                    label: "Summary".to_owned(),
                    value: json!("Help needed"),
                },
                RequestField {
                    field_id: "components".to_owned(),
                    label: "Select a system".to_owned(),
                    value: json!([{"id": "10005", "name": "Email"}]),
                },
                RequestField {
                    field_id: "customfield_10202".to_owned(),
                    label: "Impact".to_owned(),
                    value: json!({"id": "10005", "value": impact}),
                },
                RequestField {
                    field_id: "customfield_10208".to_owned(),
                    label: "Urgency".to_owned(),
                    value: json!({"id": "10022", "value": urgency}),
                },
                RequestField {
                    field_id: "assignee".to_owned(),
                    label: "Assignee".to_owned(),
                    value: json!("Assignee One"),
                },
            ],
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

    fn metadata() -> Vec<RequestTypeField> {
        vec![
            RequestTypeField {
                field_id: "customfield_10202".to_owned(),
                name: "Impact".to_owned(),
                valid_values: vec![
                    crate::sd::ValidValue {
                        value: "10004".to_owned(),
                        label: "High".to_owned(),
                    },
                    crate::sd::ValidValue {
                        value: "10005".to_owned(),
                        label: "Medium".to_owned(),
                    },
                    crate::sd::ValidValue {
                        value: "10006".to_owned(),
                        label: "Low".to_owned(),
                    },
                ],
            },
            RequestTypeField {
                field_id: "customfield_10208".to_owned(),
                name: "Urgency".to_owned(),
                valid_values: vec![
                    crate::sd::ValidValue {
                        value: "10021".to_owned(),
                        label: "High".to_owned(),
                    },
                    crate::sd::ValidValue {
                        value: "10022".to_owned(),
                        label: "Medium".to_owned(),
                    },
                    crate::sd::ValidValue {
                        value: "10023".to_owned(),
                        label: "Low".to_owned(),
                    },
                ],
            },
        ]
    }

    fn config() -> Config {
        let mut config = Config::default();
        config.escalation.business_days = false;
        config.runtime.timezone = "UTC".to_owned();
        config
    }

    #[test]
    fn threshold_scales_by_impact_and_urgency() {
        let config = config();
        let high = request("SD-1", 0, "High", "Low");
        let medium = request("SD-2", 0, "Medium", "Medium");
        let low = request("SD-3", 0, "Low", "Low");
        assert_eq!(effective_threshold_days(&config.escalation, &high), 2);
        assert_eq!(effective_threshold_days(&config.escalation, &medium), 3);
        assert_eq!(effective_threshold_days(&config.escalation, &low), 5);
    }

    #[test]
    fn elapsed_days_counts_calendar_and_business_days() {
        let friday = ms("2026-12-18T12:00:00+0000");
        let monday = ms("2026-12-21T12:00:00+0000");
        assert_eq!(elapsed_days(friday, monday, true, "UTC", &[]).unwrap(), 1);
        assert_eq!(elapsed_days(friday, monday, false, "UTC", &[]).unwrap(), 3);
        assert_eq!(elapsed_days(monday, friday, true, "UTC", &[]).unwrap(), 0);
        assert!(elapsed_days(friday, monday, true, "Not/AZone", &[]).is_err());
    }

    #[test]
    fn elapsed_days_excludes_quiet_periods_from_business_days() {
        let config = Config::default();
        let before = ms("2026-12-16T12:00:00+0000");
        let quiet_day = ms("2026-12-24T12:00:00+0000");
        let last_quiet_day = ms("2027-01-07T12:00:00+0000");
        let after = ms("2027-01-08T12:00:00+0000");
        assert_eq!(
            elapsed_days(
                before,
                quiet_day,
                true,
                "UTC",
                &config.escalation.quiet_periods
            )
            .unwrap(),
            1
        );
        assert_eq!(
            elapsed_days(
                before,
                last_quiet_day,
                true,
                "UTC",
                &config.escalation.quiet_periods
            )
            .unwrap(),
            1
        );
        assert_eq!(
            elapsed_days(before, after, true, "UTC", &config.escalation.quiet_periods).unwrap(),
            2
        );
    }

    #[test]
    fn quiet_period_suppresses_actions() {
        let config = config();
        let created = ms("2026-12-01T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        for quiet in ["2026-12-18T12:00:00+0000", "2027-01-07T12:00:00+0000"] {
            let assessments = plan_requests(&api, &config, &State::default(), ms(quiet)).unwrap();
            assert!(assessments[0].next_action.is_none());
        }
        let before = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2026-12-17T12:00:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            before[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
        let after = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-08T12:00:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            after[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn plans_reminder_when_never_answered_past_threshold() {
        let config = config();
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 1);
        let assessment = &assessments[0];
        assert_eq!(assessment.classification, Classification::NeverAnswered);
        assert_eq!(assessment.threshold_days, 3);
        assert!(assessment.age_days >= 3);
        match &assessment.next_action {
            Some(EscalationAction::Reminder { request_key, body }) => {
                assert_eq!(request_key, "SD-1");
                assert!(body.starts_with("Service Desk team (Email): "));
                assert!(!body.contains("@Assignee One"));
                assert!(body.contains(REMINDER_MARKER));
                assert!(body.contains("threshold 3"));
            }
            other => panic!("unexpected action {other:?}"),
        }
    }

    #[test]
    fn reminder_uses_configured_team_mention_over_assignee() {
        let mut config = config();
        config
            .escalation
            .team_mentions
            .insert("Email".to_owned(), "@email-team".to_owned());
        let mut request = request("SD-1", 0, "Medium", "Medium");
        set_assignee(&mut request, "okurz");
        let body = reminder_comment_body(
            &config,
            &request,
            "https://sd.example.com/SD-1",
            5,
            3,
            &Classification::NeverAnswered,
        );
        assert!(body.starts_with("@email-team Automated reminder"));
    }

    #[test]
    fn reminder_mentions_individual_assignee_when_no_team_mention() {
        let config = config();
        let mut request = request("SD-1", 0, "Medium", "Medium");
        set_assignee(&mut request, "okurz");
        let body = reminder_comment_body(
            &config,
            &request,
            "https://sd.example.com/SD-1",
            5,
            3,
            &Classification::NeverAnswered,
        );
        assert!(body.starts_with("@okurz Automated reminder"));
    }

    #[test]
    fn reminder_uses_fallback_addressee_when_assignee_is_unusable() {
        let mut config = config();
        config.escalation.fallback_addressee =
            Some("Service Desk SUSE (servicedesk@example.test)".to_owned());
        let mut request = request("SD-1", 0, "Medium", "Medium");
        set_assignee(&mut request, "OSD Admins");
        let body = reminder_comment_body(
            &config,
            &request,
            "https://sd.example.com/SD-1",
            5,
            3,
            &Classification::NeverAnswered,
        );
        assert!(
            body.starts_with("Service Desk SUSE (servicedesk@example.test) Automated reminder")
        );
    }

    #[test]
    fn reminder_does_not_mention_shared_organization_as_assignee() {
        let mut config = config();
        config
            .service_desk
            .included_organizations
            .push("OSD Admins".to_owned());
        let mut request = request("SD-1", 0, "Medium", "Medium");
        set_assignee(&mut request, "OSD Admins");
        let body = reminder_comment_body(
            &config,
            &request,
            "https://sd.example.com/SD-1",
            5,
            3,
            &Classification::NeverAnswered,
        );
        assert!(body.starts_with("Service Desk team (Email): "));
        assert!(!body.contains("@OSD Admins"));
    }

    #[test]
    fn reminder_addresses_service_desk_when_component_and_assignee_are_missing() {
        let config = config();
        let mut request = request("SD-1", 0, "Medium", "Medium");
        request
            .request_field_values
            .retain(|field| field.field_id != "components" && field.field_id != "assignee");
        let body = reminder_comment_body(
            &config,
            &request,
            "https://sd.example.com/SD-1",
            5,
            3,
            &Classification::NeverAnswered,
        );
        assert!(body.starts_with("Service Desk team: Automated reminder"));
    }

    fn set_assignee(request: &mut Request, assignee: &str) {
        let field = request
            .request_field_values
            .iter_mut()
            .find(|field| field.field_id == "assignee")
            .expect("fixture has assignee");
        field.value = json!(assignee);
    }

    #[test]
    fn excludes_inactive_statuses() {
        let mut config = config();
        let mut resolved = request("SD-2", 0, "Medium", "Medium");
        resolved.current_status.status = "Resolved".to_owned();
        let mut done = request("SD-3", 0, "Medium", "Medium");
        done.current_status.status = "Done".to_owned();
        let api = MockApi::new(
            vec![request("SD-1", 0, "Medium", "Medium"), resolved, done],
            HashMap::new(),
        );
        let assessments = plan_requests(&api, &config, &State::default(), 10_000_000_000).unwrap();
        assert_eq!(assessments.len(), 1);
        assert_eq!(assessments[0].request_key, "SD-1");
        config.service_desk.exclude_statuses.clear();
        let assessments = plan_requests(&api, &config, &State::default(), 10_000_000_000).unwrap();
        assert_eq!(assessments.len(), 3);
    }

    #[test]
    fn waiting_on_requester_has_no_action() {
        let config = config();
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment("1", "it@example.com", 2_000, "Please confirm")],
        );
        let api = MockApi::new(vec![request("SD-1", 1_000, "High", "High")], comments);
        let assessments =
            plan_requests(&api, &config, &State::default(), 1_000_000_000_000).unwrap();
        assert_eq!(
            assessments[0].classification,
            Classification::WaitingOnRequester
        );
        assert!(assessments[0].next_action.is_none());
    }

    #[test]
    fn plans_linked_ticket_after_reminder_with_upgraded_priority() {
        let mut config = config();
        config.escalation.fallback_addressee = Some("Service Desk SUSE".to_owned());
        let created = ms("2026-12-01T12:00:00+0000");
        let reminder_ms = ms("2026-12-10T12:00:00+0000");
        let now = ms("2026-12-17T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "bot@example.com",
                reminder_ms,
                &format!("Reminder {REMINDER_MARKER}"),
            )],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments)
            .with_fields("18", metadata());
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        let assessment = &assessments[0];
        assert!(assessment.reminder_sent);
        match &assessment.next_action {
            Some(EscalationAction::LinkedTicket { payload, .. }) => {
                assert_eq!(payload.service_desk_id, "1");
                assert_eq!(payload.request_type_id, "18");
                assert_eq!(
                    payload.request_field_values["customfield_10202"],
                    json!({"id": "10004"})
                );
                assert_eq!(
                    payload.request_field_values["customfield_10208"],
                    json!({"id": "10021"})
                );
                assert_eq!(
                    payload.request_field_values["components"],
                    json!([{"id": "10005"}])
                );
                assert_eq!(
                    payload.request_field_values["summary"],
                    json!("Reminder for SD-1: Help needed")
                );
                let description = payload.request_field_values["description"]
                    .as_str()
                    .unwrap();
                assert!(description.starts_with("Service Desk SUSE Linked higher-priority"));
                assert!(description.contains("SD-1"));
                assert!(description.contains("threshold 3 business days"));
            }
            other => panic!("unexpected action {other:?}"),
        }
    }

    #[test]
    fn low_impact_skips_linked_ticket_and_later_plans_chat_nudge() {
        let request = request("SD-1", ms("2026-12-01T12:00:00+0000"), "Low", "Low");
        let reminder_ms = ms("2026-12-02T12:00:00+0000");
        let now = ms("2026-12-15T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "bot@example.com",
                reminder_ms,
                REMINDER_MARKER,
            )],
        );
        let mut config = config();
        config
            .notifications
            .team_channels
            .insert("Email".to_owned(), "email-channel@example.test".to_owned());
        let api = MockApi::new(vec![request], comments);
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        match &assessments[0].next_action {
            Some(EscalationAction::ChatNudge {
                team,
                channel,
                message,
                ..
            }) => {
                assert_eq!(team, "Email");
                assert_eq!(channel.as_deref(), Some("email-channel@example.test"));
                assert!(message.contains("SD-1"));
                assert!(message.contains("Blocked: Help needed"));
            }
            other => panic!("unexpected action {other:?}"),
        }
    }

    #[test]
    fn linked_ticket_marker_and_state_make_actions_idempotent() {
        let config = config();
        let created = ms("2026-11-01T12:00:00+0000");
        let reminder_ms = ms("2026-11-10T12:00:00+0000");
        let linked_ms = ms("2026-11-20T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment("1", "bot@example.com", reminder_ms, REMINDER_MARKER),
                comment(
                    "2",
                    "bot@example.com",
                    linked_ms,
                    &format!("{LINKED_TICKET_MARKER} SD-77"),
                ),
            ],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments[0].linked_ticket_key.as_deref(), Some("SD-77"));
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::ChatNudge { .. })
        ));
        let mut state = State::default();
        state.record_mut("SD-1").chat_nudge_sent_at_ms = Some(now);
        let assessments = plan_requests(&api, &config, &state, now).unwrap();
        assert!(assessments[0].next_action.is_none());
    }

    #[test]
    fn execute_actions_updates_api_notifier_and_state() {
        let api = MockApi::new(vec![], HashMap::new());
        let notifier = MockNotifier::new();
        let mut state = State::default();
        let now = 123_456_i64;
        let reminder = EscalationAction::Reminder {
            request_key: "SD-1".to_owned(),
            body: "body".to_owned(),
        };
        execute_action(&api, &notifier, &mut state, &reminder, now).unwrap();
        assert_eq!(
            api.added_comments.borrow().as_slice(),
            &[("SD-1".to_owned(), "body".to_owned())]
        );
        assert_eq!(state.requests["SD-1"].reminder_sent_at_ms, Some(now));

        let linked = EscalationAction::LinkedTicket {
            request_key: "SD-1".to_owned(),
            payload: CreateRequestPayload {
                service_desk_id: "1".to_owned(),
                request_type_id: "18".to_owned(),
                request_field_values: BTreeMap::new(),
            },
            age_days: 10,
            threshold_days: 3,
            addressee: "Service Desk team: ".to_owned(),
        };
        execute_action(&api, &notifier, &mut state, &linked, now).unwrap();
        assert_eq!(api.created.borrow().len(), 1);
        assert_eq!(
            state.requests["SD-1"].linked_ticket_key.as_deref(),
            Some("SD-99")
        );
        assert!(
            api.added_comments.borrow()[1]
                .1
                .starts_with("Service Desk team: ")
        );
        assert!(api.added_comments.borrow()[1].1.contains("SD-99"));

        let nudge = EscalationAction::ChatNudge {
            request_key: "SD-1".to_owned(),
            team: "Email".to_owned(),
            channel: Some("channel".to_owned()),
            message: "nudge".to_owned(),
        };
        execute_action(&api, &notifier, &mut state, &nudge, now).unwrap();
        assert_eq!(
            notifier.sent.borrow().as_slice(),
            &[(Some("channel".to_owned()), "nudge".to_owned())]
        );
        assert_eq!(state.requests["SD-1"].chat_nudge_sent_at_ms, Some(now));
        assert_eq!(nudge.request_key(), "SD-1");
        assert_eq!(nudge.stage_label(), "chat nudge");
    }

    #[test]
    fn future_snooze_suppresses_escalation_until_date_and_stays_visible_in_audit() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let directive_ms = ms("2027-01-09T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "requester@example.com",
                directive_ms,
                "Don't remind before 2027-01-20",
            )],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let until = Date::new(2027, 1, 20).unwrap();
        for now in [
            ms("2027-01-10T12:00:00+0000"),
            ms("2027-01-19T12:00:00+0000"),
        ] {
            let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
            let assessment = &assessments[0];
            assert!(assessment.classification.needs_escalation());
            assert!(assessment.next_action.is_none());
            assert_eq!(assessment.snoozed_until, Some(until));
            assert!(assessment.summary_line().contains("state="));
            assert!(
                assessment
                    .summary_line()
                    .contains("snoozed_until=2027-01-20")
            );
        }
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-20T12:00:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
        assert_eq!(assessments[0].snoozed_until, None);
    }

    #[test]
    fn expired_snooze_allows_actions_again() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "requester@example.com",
                ms("2027-01-05T12:00:00+0000"),
                "don't remind before 2027-01-08",
            )],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-10T12:00:00+0000"),
        )
        .unwrap();
        assert_eq!(assessments[0].snoozed_until, None);
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn latest_valid_snooze_wins_over_older_directives() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let now = ms("2027-01-10T12:00:00+0000");

        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment(
                    "1",
                    "requester@example.com",
                    ms("2027-01-03T12:00:00+0000"),
                    "don't remind before 2027-01-25",
                ),
                comment(
                    "2",
                    "requester@example.com",
                    ms("2027-01-04T12:00:00+0000"),
                    "don't remind before 2027-01-08",
                ),
            ],
        );
        let api_with_latest_expired =
            MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments =
            plan_requests(&api_with_latest_expired, &config, &State::default(), now).unwrap();
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));

        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment(
                    "1",
                    "requester@example.com",
                    ms("2027-01-03T12:00:00+0000"),
                    "don't remind before 2027-01-08",
                ),
                comment(
                    "2",
                    "requester@example.com",
                    ms("2027-01-04T12:00:00+0000"),
                    "don't remind before 2027-01-25",
                ),
            ],
        );
        let api_with_latest_future =
            MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments =
            plan_requests(&api_with_latest_future, &config, &State::default(), now).unwrap();
        assert!(assessments[0].next_action.is_none());
    }

    #[test]
    fn snooze_suppresses_linked_ticket_after_reminder_marker() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let reminder_ms = ms("2027-01-02T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment("1", "bot@example.com", reminder_ms, REMINDER_MARKER),
                comment(
                    "2",
                    "requester@example.com",
                    ms("2027-01-12T12:00:00+0000"),
                    "don't remind before 2027-01-25",
                ),
            ],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments)
            .with_fields("18", metadata());
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-15T12:00:00+0000"),
        )
        .unwrap();
        assert!(assessments[0].reminder_sent);
        assert!(assessments[0].next_action.is_none());
        assert_eq!(
            assessments[0].snoozed_until,
            Some(Date::new(2027, 1, 25).unwrap())
        );
        let after = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-26T12:00:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            after[0].next_action,
            Some(EscalationAction::LinkedTicket { .. })
        ));
    }

    #[test]
    fn snooze_suppresses_chat_nudge_after_linked_ticket_marker() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment(
                    "1",
                    "bot@example.com",
                    ms("2027-01-02T12:00:00+0000"),
                    REMINDER_MARKER,
                ),
                comment(
                    "2",
                    "bot@example.com",
                    ms("2027-01-10T12:00:00+0000"),
                    &format!("{LINKED_TICKET_MARKER} SD-77"),
                ),
                comment(
                    "3",
                    "requester@example.com",
                    ms("2027-01-12T12:00:00+0000"),
                    "don't remind before 2027-01-25",
                ),
            ],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-15T12:00:00+0000"),
        )
        .unwrap();
        assert_eq!(assessments[0].linked_ticket_key.as_deref(), Some("SD-77"));
        assert!(assessments[0].next_action.is_none());
        let after = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-26T12:00:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            after[0].next_action,
            Some(EscalationAction::ChatNudge { .. })
        ));
    }

    #[test]
    fn bot_and_internal_snooze_comments_are_ignored() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![
                comment(
                    "1",
                    "bot@example.com",
                    ms("2027-01-09T12:00:00+0000"),
                    "The Ticket has been assigned to the responsible Team; don't remind before 2027-01-25",
                ),
                comment(
                    "2",
                    "requester@example.com",
                    ms("2027-01-09T12:00:00+0000"),
                    "don't remind before 2027-01-25",
                ),
            ],
        );
        comments.get_mut("SD-1").unwrap()[1].public = false;
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-10T12:00:00+0000"),
        )
        .unwrap();
        assert_eq!(assessments[0].snoozed_until, None);
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn snooze_boundary_uses_runtime_timezone() {
        let mut config = config();
        config.runtime.timezone = "Europe/Berlin".to_owned();
        let created = ms("2027-01-01T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "requester@example.com",
                ms("2027-01-05T12:00:00+0000"),
                "don't remind before 2027-01-20",
            )],
        );
        let api = MockApi::new(vec![request("SD-1", created, "Medium", "Medium")], comments);
        let before_local_midnight = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-19T22:30:00+0000"),
        )
        .unwrap();
        assert!(before_local_midnight[0].next_action.is_none());
        let after_local_midnight = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-19T23:30:00+0000"),
        )
        .unwrap();
        assert!(matches!(
            after_local_midnight[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn automated_comments_include_project_link_and_snooze_instruction() {
        let config = config();
        let created = ms("2027-01-01T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let assessments = plan_requests(
            &api,
            &config,
            &State::default(),
            ms("2027-01-10T12:00:00+0000"),
        )
        .unwrap();
        let Some(EscalationAction::Reminder { body, .. }) = &assessments[0].next_action else {
            panic!("expected reminder");
        };
        assert!(body.contains(crate::snooze::PROJECT_LINK));
        assert!(body.contains(crate::snooze::SNOOZE_INSTRUCTION));
        let linked_comment = linked_ticket_comment_body("@team ", "SD-1", "SD-9", 10, 3);
        assert!(linked_comment.contains(crate::snooze::PROJECT_LINK));
        assert!(linked_comment.contains(crate::snooze::SNOOZE_INSTRUCTION));
    }

    #[test]
    fn reporter_scope_filter_matches_normalized_email_and_name() {
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let mut outside = request("SD-2", created, "Medium", "Medium");
        outside.reporter = ApiUser {
            name: "other".to_owned(),
            email_address: "other@example.com".to_owned(),
            display_name: "Other Person".to_owned(),
            ..ApiUser::default()
        };
        let api = MockApi::new(
            vec![
                request("SD-1", created, "Medium", "Medium"),
                outside.clone(),
            ],
            HashMap::new(),
        );

        let mut config = config();
        config.service_desk.included_reporters = vec![" Requester@Example.com ".to_owned()];
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 1);
        assert_eq!(assessments[0].request_key, "SD-1");

        config.service_desk.included_reporters = vec!["requester".to_owned()];
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 1);

        config.service_desk.included_reporters = vec!["Other Person".to_owned()];
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 1);
        assert_eq!(assessments[0].request_key, "SD-2");

        config.service_desk.include_unlisted_reporters = true;
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 2);

        config.service_desk.include_unlisted_reporters = false;
        config.service_desk.included_reporters = vec!["requester@other.example".to_owned()];
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert!(assessments.is_empty());

        config.service_desk.included_reporters = vec!["nobody@example.com".to_owned()];
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert!(assessments.is_empty());
    }

    #[test]
    fn ignored_requests_are_excluded_from_planning() {
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![
                request("SD-1", created, "Medium", "Medium"),
                request("SD-2", created, "Medium", "Medium"),
            ],
            HashMap::new(),
        );
        let mut config = config();
        config
            .service_desk
            .ignored_requests
            .push(crate::config::IgnoredRequest {
                key: "SD-1".to_owned(),
                reason: "outside team".to_owned(),
                date: Date::new(2026, 12, 17).unwrap(),
            });
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 1);
        assert_eq!(assessments[0].request_key, "SD-2");
    }

    #[test]
    fn llm_parked_decision_suppresses_and_reuses_cached_state() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let llm = MockLlm::new(
            LlmVerdict::ParkedNoReplyNeeded,
            "Waiting on external vendor",
            90,
        );
        let state = State::default();
        let assessments = plan_requests_with_llm(&api, &config, &state, now, Some(&llm)).unwrap();
        let assessment = &assessments[0];
        assert!(assessment.llm_suppressed);
        assert!(assessment.next_action.is_none());
        assert_eq!(assessment.classification, Classification::NeverAnswered);
        assert_eq!(llm.calls.get(), 1);
        let stored = assessment.llm_decision.as_ref().unwrap();
        assert_eq!(stored.decision, LlmVerdict::ParkedNoReplyNeeded);
        assert_eq!(stored.reason, "Waiting on external vendor");
        assert_eq!(stored.confidence_percent, 90);
        assert!(stored.fingerprint.contains(":model="));
        assert!(assessment.summary_line().contains("llm_suppressed=true"));
        assert!(
            assessment
                .summary_line()
                .contains("llm_reason=Waiting on external vendor")
        );

        let mut cached_state = State::default();
        cached_state.record_mut("SD-1").llm_decision = Some(stored.clone());
        let assessments =
            plan_requests_with_llm(&api, &config, &cached_state, now, Some(&llm)).unwrap();
        assert!(assessments[0].llm_suppressed);
        assert_eq!(llm.calls.get(), 1);
    }

    #[test]
    fn llm_cache_invalidates_on_new_public_comment() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let first_comments = HashMap::from([(
            "SD-1".to_owned(),
            vec![comment(
                "1",
                "it@example.com",
                2_000,
                "The Ticket has been assigned to the responsible Team",
            )],
        )]);
        let first_api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            first_comments,
        );
        let llm = MockLlm::new(
            LlmVerdict::ParkedNoReplyNeeded,
            "Waiting on external vendor",
            90,
        );
        let state = State::default();
        let first = plan_requests_with_llm(&first_api, &config, &state, now, Some(&llm)).unwrap();
        let stored = first[0].llm_decision.as_ref().unwrap().clone();
        assert_eq!(llm.calls.get(), 1);

        let mut cached_state = State::default();
        cached_state.record_mut("SD-1").llm_decision = Some(stored.clone());
        let cached =
            plan_requests_with_llm(&first_api, &config, &cached_state, now, Some(&llm)).unwrap();
        assert!(cached[0].llm_suppressed);
        assert_eq!(llm.calls.get(), 1);

        let updated_comments = HashMap::from([(
            "SD-1".to_owned(),
            vec![
                comment(
                    "1",
                    "it@example.com",
                    2_000,
                    "The Ticket has been assigned to the responsible Team",
                ),
                comment("2", "requester@example.com", 3_000, "New follow-up"),
            ],
        )]);
        let updated_api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            updated_comments,
        );
        let updated =
            plan_requests_with_llm(&updated_api, &config, &cached_state, now, Some(&llm)).unwrap();
        assert_eq!(llm.calls.get(), 2);
        assert_ne!(
            updated[0].llm_decision.as_ref().unwrap().fingerprint,
            stored.fingerprint
        );
    }

    #[test]
    fn cached_decision_is_ignored_when_llm_client_is_unavailable() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let llm = MockLlm::new(
            LlmVerdict::ParkedNoReplyNeeded,
            "Waiting on external vendor",
            99,
        );
        let initial =
            plan_requests_with_llm(&api, &config, &State::default(), now, Some(&llm)).unwrap();
        let mut cached_state = State::default();
        cached_state.record_mut("SD-1").llm_decision =
            Some(initial[0].llm_decision.as_ref().unwrap().clone());
        let assessments = plan_requests_with_llm(&api, &config, &cached_state, now, None).unwrap();
        assert!(!assessments[0].llm_suppressed);
        assert!(assessments[0].llm_decision.is_none());
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn llm_low_confidence_and_outage_fail_open_to_deterministic_plan() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let low = MockLlm::new(LlmVerdict::ParkedNoReplyNeeded, "Probably parked", 79);
        let state = State::default();
        let assessments = plan_requests_with_llm(&api, &config, &state, now, Some(&low)).unwrap();
        assert!(!assessments[0].llm_suppressed);
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));

        let threshold = MockLlm::new(LlmVerdict::ParkedNoReplyNeeded, "Confident", 80);
        let assessments =
            plan_requests_with_llm(&api, &config, &state, now, Some(&threshold)).unwrap();
        assert!(assessments[0].llm_suppressed);
        assert!(assessments[0].next_action.is_none());

        let outage = MockLlm::failing();
        let assessments =
            plan_requests_with_llm(&api, &config, &state, now, Some(&outage)).unwrap();
        assert!(!assessments[0].llm_suppressed);
        assert!(assessments[0].llm_decision.is_none());
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
        assert!(!state.requests.contains_key("SD-1"));
    }

    #[test]
    fn llm_force_override_and_disabled_cache_keep_reminder() {
        let mut config = config();
        config.llm.enabled = true;
        config.llm.force_substantive_requests = vec!["sd-1".to_owned()];
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created, "Medium", "Medium")],
            HashMap::new(),
        );
        let llm = MockLlm::new(
            LlmVerdict::ParkedNoReplyNeeded,
            "Waiting on external vendor",
            99,
        );
        let state = State::default();
        let first = plan_requests_with_llm(&api, &config, &state, now, Some(&llm)).unwrap();
        assert!(!first[0].llm_suppressed);
        assert!(matches!(
            first[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
        let cached = first[0].llm_decision.as_ref().unwrap().clone();

        let mut cached_state = State::default();
        cached_state.record_mut("SD-1").llm_decision = Some(cached);
        config.llm.enabled = false;
        config.llm.force_substantive_requests.clear();
        let assessments =
            plan_requests_with_llm(&api, &config, &cached_state, now, Some(&llm)).unwrap();
        assert!(!assessments[0].llm_suppressed);
        assert!(assessments[0].llm_decision.is_none());
        assert!(matches!(
            assessments[0].next_action,
            Some(EscalationAction::Reminder { .. })
        ));
    }

    #[test]
    fn llm_false_positive_vendor_wait_fixture_suppresses_when_confident() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let mut comments = HashMap::new();
        comments.insert(
            "SD-206".to_owned(),
            vec![comment(
                "1",
                "it@example.com",
                2_000,
                "The Ticket has been assigned to the responsible Team\nThe external vendor may take a while; waiting on their reply",
            )],
        );
        let api = MockApi::new(
            vec![request("SD-206", created, "Medium", "Medium")],
            comments,
        );
        let llm = MockLlm::new(
            LlmVerdict::ParkedNoReplyNeeded,
            "Waiting on external vendor",
            93,
        );
        let state = State::default();
        let assessments = plan_requests_with_llm(&api, &config, &state, now, Some(&llm)).unwrap();
        assert!(assessments[0].llm_suppressed);
        assert!(assessments[0].next_action.is_none());
        let inputs = llm.inputs.borrow();
        assert_eq!(inputs.len(), 1);
        assert!(inputs[0].prompt_text.contains("SD-206"));
        assert!(
            inputs[0]
                .prompt_text
                .contains("external vendor may take a while")
        );
        assert!(inputs[0].prompt_text.starts_with("<ticket>"));
    }

    #[test]
    fn llm_true_positive_fixtures_keep_escalation() {
        let mut config = config();
        config.llm.enabled = true;
        let created = ms("2026-12-01T12:00:00+0000");
        let now = ms("2026-12-10T12:00:00+0000");
        let mut triage_comments = HashMap::new();
        triage_comments.insert(
            "SD-189".to_owned(),
            vec![comment(
                "1",
                "it@example.com",
                2_000,
                "The Ticket has been assigned to the responsible Team",
            )],
        );
        let mut followup_comments = HashMap::new();
        followup_comments.insert(
            "SD-241".to_owned(),
            vec![
                comment("1", "it@example.com", 2_000, "Need more details"),
                comment("2", "requester@example.com", 3_000, "Details attached"),
            ],
        );
        let api = MockApi::new(
            vec![
                request("SD-189", created, "Medium", "Medium"),
                request("SD-241", created, "Medium", "Medium"),
            ],
            HashMap::from_iter([
                ("SD-189".to_owned(), triage_comments["SD-189"].clone()),
                ("SD-241".to_owned(), followup_comments["SD-241"].clone()),
            ]),
        );
        let llm = MockLlm::new(
            LlmVerdict::SubstantiveReplyNeeded,
            "Needs a substantive public reply",
            95,
        );
        let state = State::default();
        let assessments = plan_requests_with_llm(&api, &config, &state, now, Some(&llm)).unwrap();
        assert_eq!(assessments.len(), 2);
        for assessment in assessments {
            assert!(!assessment.llm_suppressed);
            assert_eq!(
                assessment.llm_decision.as_ref().unwrap().decision,
                LlmVerdict::SubstantiveReplyNeeded
            );
            assert!(matches!(
                assessment.next_action,
                Some(EscalationAction::Reminder { .. })
            ));
        }
        let inputs = llm.inputs.borrow();
        assert_eq!(inputs.len(), 2);
        let triage_prompt = inputs
            .iter()
            .find(|input| input.prompt_text.contains("SD-189"))
            .unwrap();
        assert!(
            triage_prompt
                .prompt_text
                .contains("The Ticket has been assigned to the responsible Team")
        );
        let followup_prompt = inputs
            .iter()
            .find(|input| input.prompt_text.contains("SD-241"))
            .unwrap();
        assert!(followup_prompt.prompt_text.contains("Details attached"));
        assert!(followup_prompt.prompt_text.contains("[requester]"));
        assert!(
            !followup_prompt
                .prompt_text
                .contains("requester@example.com")
        );
    }

    #[test]
    fn summary_line_formats_assessment() {
        let assessment = RequestAssessment {
            request_key: "SD-1".to_owned(),
            url: "https://sd.example.com/servicedesk/customer/portal/1/SD-1".to_owned(),
            requester: "requester@example.com".to_owned(),
            teams: vec!["Email".to_owned()],
            impact: Some("Medium".to_owned()),
            urgency: Some("Medium".to_owned()),
            classification: Classification::NeverAnswered,
            age_days: 5,
            threshold_days: 3,
            next_action: None,
            reminder_sent: false,
            linked_ticket_key: None,
            chat_nudge_sent: false,
            snoozed_until: None,
            llm_decision: None,
            llm_suppressed: false,
        };
        let line = assessment.summary_line();
        assert!(line.contains("SD-1"));
        assert!(line.contains("state=never answered"));
        assert!(line.contains("next=none"));
        assert!(line.contains("teams=Email"));
    }

    #[test]
    fn interrupted_linked_ticket_resumes_comment_without_duplicate_ticket() {
        let config = config();
        let created_ms = ms("2026-11-01T12:00:00+0000");
        let now = ms("2026-11-20T12:00:00+0000");
        let api = MockApi::new(
            vec![request("SD-1", created_ms, "Medium", "Medium")],
            HashMap::new(),
        );
        let notifier = MockNotifier::new();
        let mut state = State::default();
        let linked = EscalationAction::LinkedTicket {
            request_key: "SD-1".to_owned(),
            payload: CreateRequestPayload {
                service_desk_id: "1".to_owned(),
                request_type_id: "18".to_owned(),
                request_field_values: BTreeMap::new(),
            },
            age_days: 10,
            threshold_days: 3,
            addressee: "Service Desk team: ".to_owned(),
        };
        api.fail_comment.set(true);
        let mut persisted = Vec::new();
        let mut persist = |state: &State| {
            persisted.push(state.clone());
            Ok(())
        };
        let error =
            execute_action_with_persist(&api, &notifier, &mut state, &linked, now, &mut persist)
                .unwrap_err();
        assert!(error.to_string().contains("comment failed"));
        assert_eq!(api.created.borrow().len(), 1);
        assert_eq!(persisted.len(), 2);
        let saved = persisted.last().unwrap();
        assert!(saved.requests["SD-1"].linked_ticket_pending);
        assert_eq!(
            saved.requests["SD-1"].linked_ticket_key.as_deref(),
            Some("SD-99")
        );
        let assessments = plan_requests(&api, &config, saved, now).unwrap();
        let Some(EscalationAction::CompleteLinkedTicket {
            request_key,
            linked_ticket_key,
            ..
        }) = &assessments[0].next_action
        else {
            panic!("expected linked ticket comment completion");
        };
        assert_eq!(request_key, "SD-1");
        assert_eq!(linked_ticket_key, "SD-99");
        api.fail_comment.set(false);
        let mut recovered = saved.clone();
        execute_action(
            &api,
            &notifier,
            &mut recovered,
            &assessments[0].next_action.clone().unwrap(),
            now,
        )
        .unwrap();
        assert_eq!(api.created.borrow().len(), 1);
        assert!(!recovered.requests["SD-1"].linked_ticket_pending);
        assert_eq!(
            recovered.requests["SD-1"].linked_ticket_sent_at_ms,
            Some(now)
        );
        assert_eq!(api.added_comments.borrow().len(), 1);
        assert!(api.added_comments.borrow()[0].1.contains("SD-99"));
    }

    #[test]
    fn pending_linked_ticket_without_key_requires_manual_recovery() {
        let config = config();
        let api = MockApi::new(vec![request("SD-1", 0, "Medium", "Medium")], HashMap::new());
        let mut state = State::default();
        state.record_mut("SD-1").linked_ticket_pending = true;
        let error = plan_requests(&api, &config, &state, 10_000_000_000).unwrap_err();
        assert!(error.to_string().contains("interrupted before its key"));
    }

    #[test]
    fn request_type_metadata_is_fetched_once_per_run() {
        let mut config = config();
        config.escalation.fallback_addressee = Some("Service Desk SUSE".to_owned());
        let created = ms("2026-12-01T12:00:00+0000");
        let reminder_ms = ms("2026-12-10T12:00:00+0000");
        let now = ms("2026-12-17T12:00:00+0000");
        let mut comments = HashMap::new();
        for key in ["SD-1", "SD-2"] {
            comments.insert(
                key.to_owned(),
                vec![comment(
                    "1",
                    "bot@example.com",
                    reminder_ms,
                    &format!("Reminder {REMINDER_MARKER}"),
                )],
            );
        }
        let api = MockApi::new(
            vec![
                request("SD-1", created, "Medium", "Medium"),
                request("SD-2", created, "Medium", "Medium"),
            ],
            comments,
        )
        .with_fields("18", metadata());
        let assessments = plan_requests(&api, &config, &State::default(), now).unwrap();
        assert_eq!(assessments.len(), 2);
        assert!(assessments.iter().all(|assessment| matches!(
            assessment.next_action,
            Some(EscalationAction::LinkedTicket { .. })
        )));
        assert_eq!(api.field_fetches.borrow().as_slice(), &["18".to_owned()]);
    }
}
