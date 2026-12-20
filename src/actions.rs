//! Escalation action definitions and side-effecting execution.

use anyhow::Result;

use crate::messages::linked_ticket_comment_body;
use crate::notifier::Notifier;
use crate::sd::{CreateRequestPayload, ServiceDeskApi};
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
