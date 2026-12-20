use std::collections::BTreeSet;
use std::fs;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use crate::cli::{Cli, Command};
use crate::config::{Config, NotificationBackend};
use crate::digest::render_digest;
use crate::llm::{LlmClient, build_llm_client};
use crate::notifier::{Notifier, build_notifier};
use crate::planner::{
    EscalationAction, PersistError, PlanOutcome, execute_action_with_persist,
    plan_requests_with_llm_outcome,
};
use crate::sd::{HttpServiceDeskClient, ServiceDeskApi, UreqTransport};
use crate::security::check_sensitive_file_permissions;
use crate::state::{ReminderEvent, State, acquire_state_lock};
use crate::tracking::render_process_update;

pub fn run(cli: Cli, config: Config) -> Result<()> {
    config.validate()?;
    let state_path = config.runtime.state_path()?;
    if cli.command == Command::ProcessUpdate {
        let state = State::load(&state_path)?;
        let events = pending_process_events(&state, &config);
        let output = render_process_update(&events)
            .unwrap_or_else(|| "No pending reminder events for process tracking.\n".to_owned());
        print!("{output}");
        return Ok(());
    }
    if cli.command == Command::Check {
        let started = Instant::now();
        let output = check_configuration(&config)?;
        print!("{output}");
        eprintln!(
            "summary: check=ok elapsed_ms={}",
            started.elapsed().as_millis()
        );
        return Ok(());
    }
    let dry_run = cli.dry_run(&config);
    let token = load_token(&config)?;
    let transport =
        UreqTransport::with_insecure_http(token, config.service_desk.allow_insecure_http);
    let api = HttpServiceDeskClient::new(
        config.service_desk.base_url.clone(),
        config.service_desk.service_desk_id,
        transport,
    );
    let now_ms = Timestamp::now().as_millisecond();
    let live = cli.command == Command::Run && !dry_run;
    let _lock = if live {
        Some(acquire_state_lock(&state_path)?)
    } else {
        None
    };
    let mut state = State::load(&state_path)?;
    let notifier = if live {
        Some(build_notifier(&config.notifications)?)
    } else {
        None
    };
    let llm = build_llm_client(&config.llm);
    let mut save_state = |state: &State| state.save(&state_path);
    let mut noop_persist = |_state: &State| Ok(());
    let persist: &mut dyn FnMut(&State) -> Result<()> = if live {
        &mut save_state
    } else {
        &mut noop_persist
    };
    let started = Instant::now();
    let result = execute_with_api_with_llm_result(
        &api,
        notifier.as_deref(),
        ExecutionRequest {
            mode: ExecutionMode {
                command: cli.command,
                dry_run,
            },
            config: &config,
            state: &mut state,
            now_ms,
            llm: llm.as_deref(),
            persist,
        },
    )?;
    print!("{}", result.output);
    eprintln!(
        "summary: requests={} excluded={} request_failures={} actions_planned={} actions_executed={} actions_failed={} elapsed_ms={}",
        result.total_requests,
        result.excluded_requests,
        result.request_failures,
        result.actions_planned,
        result.actions_executed,
        result.actions_failed,
        started.elapsed().as_millis()
    );
    if !result.failures.is_empty() {
        bail!(
            "run failed for {} error(s):\n{}",
            result.failures.len(),
            result.failures.join("\n")
        );
    }
    Ok(())
}

pub fn load_token(config: &Config) -> Result<String> {
    let path = config.service_desk.token_path()?;
    check_sensitive_file_permissions(&path)
        .with_context(|| format!("reading token file {}", path.display()))?;
    let token = fs::read_to_string(&path)
        .with_context(|| format!("reading token file {}", path.display()))?;
    let token = token.trim();
    if token.is_empty() {
        bail!("token file {} is empty", path.display());
    }
    Ok(token.to_owned())
}

pub fn check_configuration(config: &Config) -> Result<String> {
    config.validate()?;
    let token_path = config.service_desk.token_path()?;
    load_token(config)?;
    if !config.llm.base_url.trim().is_empty() || config.llm.base_url_file.is_some() {
        config.llm.resolve_base_url()?;
    }
    let _notifier = build_notifier(&config.notifications)?;
    let state_path = config.runtime.state_path()?;
    let state_status = if state_path.exists() {
        let state = State::load(&state_path)?;
        format!(
            "state: {} ok (schema_version={})",
            state_path.display(),
            state.schema_version
        )
    } else {
        format!("state: {} not created yet", state_path.display())
    };
    let backend = match config.notifications.backend {
        NotificationBackend::SlackWebhook => "slack_webhook",
        NotificationBackend::Email => "email",
    };
    let llm_status = if config.llm.enabled {
        "enabled"
    } else {
        "disabled"
    };
    Ok(format!(
        "configuration valid\nservice desk: {}\ntoken: {} ok\n{}\nllm: {}\nnotifications: {}\n",
        config.service_desk.base_url,
        token_path.display(),
        state_status,
        llm_status,
        backend
    ))
}

pub struct RunResult {
    pub output: String,
    pub failures: Vec<String>,
    pub total_requests: usize,
    pub excluded_requests: usize,
    pub request_failures: usize,
    pub actions_planned: usize,
    pub actions_executed: usize,
    pub actions_failed: usize,
}

pub fn execute_with_api(
    api: &dyn ServiceDeskApi,
    notifier: Option<&dyn Notifier>,
    command: Command,
    dry_run: bool,
    config: &Config,
    state: &mut State,
    now_ms: i64,
) -> Result<String> {
    let llm = build_llm_client(&config.llm);
    execute_with_api_with_llm(
        api,
        notifier,
        ExecutionMode { command, dry_run },
        config,
        state,
        now_ms,
        llm.as_deref(),
    )
}

#[derive(Clone, Copy)]
struct ExecutionMode {
    command: Command,
    dry_run: bool,
}

fn execute_with_api_with_llm(
    api: &dyn ServiceDeskApi,
    notifier: Option<&dyn Notifier>,
    mode: ExecutionMode,
    config: &Config,
    state: &mut State,
    now_ms: i64,
    llm: Option<&dyn LlmClient>,
) -> Result<String> {
    let mut noop_persist = |_state: &State| Ok(());
    Ok(execute_with_api_with_llm_result(
        api,
        notifier,
        ExecutionRequest {
            mode,
            config,
            state,
            now_ms,
            llm,
            persist: &mut noop_persist,
        },
    )?
    .output)
}

struct ExecutionRequest<'a> {
    mode: ExecutionMode,
    config: &'a Config,
    state: &'a mut State,
    now_ms: i64,
    llm: Option<&'a dyn LlmClient>,
    persist: &'a mut dyn FnMut(&State) -> Result<()>,
}

fn empty_run_result(output: String) -> RunResult {
    RunResult {
        output,
        failures: Vec::new(),
        total_requests: 0,
        excluded_requests: 0,
        request_failures: 0,
        actions_planned: 0,
        actions_executed: 0,
        actions_failed: 0,
    }
}

fn execute_with_api_with_llm_result(
    api: &dyn ServiceDeskApi,
    notifier: Option<&dyn Notifier>,
    request: ExecutionRequest<'_>,
) -> Result<RunResult> {
    let ExecutionRequest {
        mode,
        config,
        state,
        now_ms,
        llm,
        persist,
    } = request;
    let ExecutionMode { command, dry_run } = mode;
    if command == Command::ProcessUpdate {
        let events = pending_process_events(state, config);
        let output = render_process_update(&events)
            .unwrap_or_else(|| "No pending reminder events for process tracking.\n".to_owned());
        return Ok(empty_run_result(output));
    }
    let outcome = plan_requests_with_llm_outcome(api, config, &*state, now_ms, llm)?;
    let PlanOutcome {
        total_requests,
        excluded_requests,
        assessments,
        mut failures,
    } = outcome;
    let request_failures = failures.len();
    let actions_planned = assessments
        .iter()
        .filter(|assessment| assessment.next_action.is_some())
        .count();
    let mut actions_executed = 0;
    let mut actions_failed = 0;
    if command == Command::Run && !dry_run {
        let mut llm_changed = false;
        for assessment in &assessments {
            let record = state.record_mut(&assessment.request_key);
            match &assessment.llm_decision {
                Some(decision) if record.llm_decision.as_ref() != Some(decision) => {
                    record.llm_decision = Some(decision.clone());
                    llm_changed = true;
                }
                None if record.llm_decision.is_some() => {
                    record.llm_decision = None;
                    llm_changed = true;
                }
                _ => {}
            }
        }
        if llm_changed {
            persist(state).context("saving state after updating LLM decisions")?;
        }
    }
    match command {
        Command::Audit => {
            let mut output: String = assessments
                .iter()
                .map(|assessment| format!("{}\n", assessment.summary_line()))
                .collect();
            for failure in &failures {
                output.push_str(&format!("FAILED {failure}\n"));
            }
            Ok(RunResult {
                output,
                failures,
                total_requests,
                excluded_requests,
                request_failures,
                actions_planned,
                actions_executed,
                actions_failed,
            })
        }
        Command::Run => {
            let mut output = String::new();
            for failure in &failures {
                output.push_str(&format!("FAILED {failure}\n"));
            }
            if dry_run {
                for assessment in &assessments {
                    match &assessment.next_action {
                        Some(action) => output.push_str(&format!(
                            "DRY-RUN {}: {}\n",
                            action.stage_label(),
                            assessment.summary_line()
                        )),
                        None => output.push_str(&format!(
                            "DRY-RUN no action: {}\n",
                            assessment.summary_line()
                        )),
                    }
                }
                return Ok(RunResult {
                    output,
                    failures,
                    total_requests,
                    excluded_requests,
                    request_failures,
                    actions_planned,
                    actions_executed,
                    actions_failed,
                });
            }
            let notifier = notifier.context("live run requires a notifier")?;
            let mut stop_actions = false;
            for assessment in &assessments {
                if stop_actions {
                    break;
                }
                if let Some(action) = &assessment.next_action {
                    let action_result =
                        execute_action_with_persist(api, notifier, state, action, now_ms, persist);
                    match action_result {
                        Ok(()) => {
                            actions_executed += 1;
                            if matches!(action, EscalationAction::Reminder { .. }) {
                                state.record_reminder_event(ReminderEvent {
                                    timestamp_ms: now_ms,
                                    request_key: assessment.request_key.clone(),
                                    url: assessment.url.clone(),
                                    classification: assessment.classification.label().to_owned(),
                                    age_days: assessment.age_days,
                                    threshold_days: assessment.threshold_days,
                                    impact: assessment.impact.clone(),
                                    urgency: assessment.urgency.clone(),
                                    teams: assessment.teams.clone(),
                                    requester: assessment.requester.clone(),
                                });
                                if let Err(error) = persist(state) {
                                    actions_failed += 1;
                                    failures.push(format!(
                                        "saving reminder event for {} failed: {error:#}",
                                        assessment.request_key
                                    ));
                                    stop_actions = true;
                                    continue;
                                }
                            }
                            output.push_str(&format!(
                                "LIVE {}: {}\n",
                                action.stage_label(),
                                assessment.summary_line()
                            ));
                        }
                        Err(error) => {
                            actions_failed += 1;
                            if error.downcast_ref::<PersistError>().is_some() {
                                failures.push(format!(
                                    "persisting state after {} for {} failed: {error:#}",
                                    action.stage_label(),
                                    action.request_key()
                                ));
                                stop_actions = true;
                            } else {
                                let failure = format!(
                                    "{} for {} failed: {error:#}",
                                    action.stage_label(),
                                    action.request_key()
                                );
                                failures.push(failure.clone());
                                output.push_str(&format!("FAILED {failure}\n"));
                            }
                        }
                    }
                } else {
                    output.push_str(&format!("{}\n", assessment.summary_line()));
                }
            }
            if !stop_actions {
                let active_keys: BTreeSet<String> = assessments
                    .iter()
                    .map(|assessment| assessment.request_key.clone())
                    .collect();
                if state.prune(config.runtime.retention_days, now_ms, &active_keys)
                    && let Err(error) = persist(state)
                {
                    failures.push(format!("saving pruned state failed: {error:#}"));
                }
            }
            Ok(RunResult {
                output,
                failures,
                total_requests,
                excluded_requests,
                request_failures,
                actions_planned,
                actions_executed,
                actions_failed,
            })
        }
        Command::Digest => {
            let mut output = render_digest(&assessments);
            if !failures.is_empty() {
                output.push_str("\n## Request failures\n");
                for failure in &failures {
                    output.push_str(&format!("- {failure}\n"));
                }
            }
            Ok(RunResult {
                output,
                failures,
                total_requests,
                excluded_requests,
                request_failures,
                actions_planned,
                actions_executed,
                actions_failed,
            })
        }
        Command::ProcessUpdate | Command::Check => unreachable!("handled before planning"),
    }
}

fn pending_process_events<'a>(state: &'a State, config: &Config) -> Vec<&'a ReminderEvent> {
    state
        .pending_process_events()
        .into_iter()
        .filter(|event| !config.service_desk.is_ignored(&event.request_key))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use crate::config::Config;
    use crate::sd::{
        ApiTimestamp, ApiUser, Comment, CreateRequestPayload, CreatedRequest, CurrentStatus,
        Request, RequestField, RequestTypeField,
    };

    struct MockApi {
        requests: Vec<Request>,
        comments: HashMap<String, Vec<Comment>>,
        added_comments: RefCell<Vec<(String, String)>>,
    }

    impl ServiceDeskApi for MockApi {
        fn list_requests(&self) -> Result<Vec<Request>> {
            Ok(self.requests.clone())
        }

        fn list_comments(&self, request_key: &str) -> Result<Vec<Comment>> {
            Ok(self.comments.get(request_key).cloned().unwrap_or_default())
        }

        fn get_request_type_fields(&self, _request_type_id: &str) -> Result<Vec<RequestTypeField>> {
            Ok(Vec::new())
        }

        fn add_comment(&self, request_key: &str, body: &str) -> Result<()> {
            self.added_comments
                .borrow_mut()
                .push((request_key.to_owned(), body.to_owned()));
            Ok(())
        }

        fn create_request(&self, _payload: &CreateRequestPayload) -> Result<CreatedRequest> {
            Ok(CreatedRequest {
                issue_key: "SD-99".to_owned(),
            })
        }
    }

    struct MockNotifier;

    impl Notifier for MockNotifier {
        fn send(&self, _target: Option<&str>, _message: &str) -> Result<()> {
            Ok(())
        }
    }

    fn request(key: &str, created_ms: i64) -> Request {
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
            reporter: ApiUser {
                name: "requester@example.com".to_owned(),
                email_address: "requester@example.com".to_owned(),
                display_name: "Requester".to_owned(),
                ..ApiUser::default()
            },
            request_field_values: vec![
                RequestField {
                    field_id: "summary".to_owned(),
                    label: "Summary".to_owned(),
                    value: serde_json::json!("Help needed"),
                },
                RequestField {
                    field_id: "components".to_owned(),
                    label: "Select a system".to_owned(),
                    value: serde_json::json!([{"id": "10005", "name": "Email"}]),
                },
                RequestField {
                    field_id: "customfield_10202".to_owned(),
                    label: "Impact".to_owned(),
                    value: serde_json::json!({"value": "Medium"}),
                },
                RequestField {
                    field_id: "customfield_10208".to_owned(),
                    label: "Urgency".to_owned(),
                    value: serde_json::json!({"value": "Medium"}),
                },
            ],
        }
    }

    fn config() -> Config {
        let mut config = Config::default();
        config.escalation.business_days = false;
        config.runtime.timezone = "UTC".to_owned();
        config
    }

    #[test]
    fn audit_prints_every_open_request() {
        let api = MockApi {
            requests: vec![request("SD-1", 0), request("SD-2", 0)],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        let output = execute_with_api(
            &api,
            None,
            Command::Audit,
            true,
            &config(),
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.contains("SD-1"));
        assert!(output.contains("SD-2"));
        assert!(output.contains("state=never answered"));
    }

    #[test]
    fn run_dry_run_prints_plan_without_writes_or_state() {
        let api = MockApi {
            requests: vec![request("SD-1", 0)],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        let output = execute_with_api(
            &api,
            None,
            Command::Run,
            true,
            &config(),
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.contains(
            "DRY-RUN reminder comment: https://sd.example.com/servicedesk/customer/portal/1/SD-1"
        ));
        assert!(api.added_comments.borrow().is_empty());
        assert!(state.requests.is_empty());
    }

    #[test]
    fn live_run_requires_notifier_and_executes() {
        let api = MockApi {
            requests: vec![request("SD-1", 0)],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        assert!(
            execute_with_api(
                &api,
                None,
                Command::Run,
                false,
                &config(),
                &mut state,
                10_000_000_000,
            )
            .is_err()
        );
        let notifier = MockNotifier;
        let output = execute_with_api(
            &api,
            Some(&notifier),
            Command::Run,
            false,
            &config(),
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.contains(
            "LIVE reminder comment: https://sd.example.com/servicedesk/customer/portal/1/SD-1"
        ));
        assert_eq!(api.added_comments.borrow().len(), 1);
        assert_eq!(
            state.requests["SD-1"].reminder_sent_at_ms,
            Some(10_000_000_000)
        );
        assert_eq!(state.events.len(), 1);
        assert_eq!(state.events[0].request_key, "SD-1");
        assert_eq!(state.events[0].classification, "never answered");
    }

    #[test]
    fn process_update_command_prints_pending_events() {
        let api = MockApi {
            requests: vec![],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        state.record_reminder_event(crate::state::ReminderEvent {
            timestamp_ms: 1_797_505_017_000,
            request_key: "SD-1".to_owned(),
            url: "https://sd.example.com/servicedesk/customer/portal/1/SD-1".to_owned(),
            classification: "never answered".to_owned(),
            age_days: 5,
            threshold_days: 3,
            impact: Some("Medium".to_owned()),
            urgency: Some("High".to_owned()),
            teams: vec!["Email".to_owned()],
            requester: "requester@example.com".to_owned(),
        });
        let output = execute_with_api(
            &api,
            None,
            Command::ProcessUpdate,
            true,
            &config(),
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.contains("Total: 1"));
        assert!(
            output.contains("[SD-1|https://sd.example.com/servicedesk/customer/portal/1/SD-1]")
        );
    }

    #[test]
    fn process_update_excludes_ignored_requests() {
        let api = MockApi {
            requests: vec![],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        for key in ["SD-1", "SD-2"] {
            state.record_reminder_event(crate::state::ReminderEvent {
                timestamp_ms: 1_797_505_017_000,
                request_key: key.to_owned(),
                url: format!("https://sd.example.com/servicedesk/customer/portal/1/{key}"),
                classification: "never answered".to_owned(),
                age_days: 5,
                threshold_days: 3,
                impact: Some("Medium".to_owned()),
                urgency: Some("High".to_owned()),
                teams: vec!["Email".to_owned()],
                requester: "requester@example.com".to_owned(),
            });
        }
        let mut config = config();
        config
            .service_desk
            .ignored_requests
            .push(crate::config::IgnoredRequest {
                key: "SD-1".to_owned(),
                reason: "outside team".to_owned(),
                date: jiff::civil::Date::new(2026, 12, 17).unwrap(),
            });
        let output = execute_with_api(
            &api,
            None,
            Command::ProcessUpdate,
            true,
            &config,
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.contains("Total: 1"));
        assert!(output.contains("[SD-2|"));
        assert!(!output.contains("[SD-1|"));
    }

    #[test]
    fn llm_audit_stays_read_only_and_live_run_caches_decision() {
        struct MockLlm {
            calls: RefCell<usize>,
        }

        impl LlmClient for MockLlm {
            fn triage(
                &self,
                _input: &crate::llm::TriageInput,
            ) -> Result<crate::llm::TriageVerdict> {
                *self.calls.borrow_mut() += 1;
                Ok(crate::llm::TriageVerdict {
                    decision: crate::llm::LlmVerdict::ParkedNoReplyNeeded,
                    reason: "External vendor".to_owned(),
                    confidence_percent: 92,
                })
            }
        }

        let api = MockApi {
            requests: vec![request("SD-1", 0)],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut config = config();
        config.llm.enabled = true;
        let llm = MockLlm {
            calls: RefCell::new(0),
        };
        let mut state = State::default();
        let output = execute_with_api_with_llm(
            &api,
            None,
            ExecutionMode {
                command: Command::Audit,
                dry_run: true,
            },
            &config,
            &mut state,
            10_000_000_000,
            Some(&llm),
        )
        .unwrap();
        assert!(output.contains("llm=parked_no_reply_needed"));
        assert!(output.contains("llm_suppressed=true"));
        assert!(output.contains("next=none"));
        assert_eq!(*llm.calls.borrow(), 1);
        assert!(state.requests.is_empty());

        let output = execute_with_api_with_llm(
            &api,
            Some(&MockNotifier),
            ExecutionMode {
                command: Command::Run,
                dry_run: false,
            },
            &config,
            &mut state,
            10_000_000_000,
            Some(&llm),
        )
        .unwrap();
        assert!(output.contains("llm_suppressed=true"));
        assert_eq!(*llm.calls.borrow(), 2);
        assert_eq!(
            state.requests["SD-1"]
                .llm_decision
                .as_ref()
                .unwrap()
                .confidence_percent,
            92
        );

        let output = execute_with_api_with_llm(
            &api,
            Some(&MockNotifier),
            ExecutionMode {
                command: Command::Run,
                dry_run: false,
            },
            &config,
            &mut state,
            10_000_000_000,
            Some(&llm),
        )
        .unwrap();
        assert!(output.contains("llm_suppressed=true"));
        assert_eq!(*llm.calls.borrow(), 2);
    }

    #[test]
    fn digest_command_renders_markdown() {
        let api = MockApi {
            requests: vec![request("SD-1", 0)],
            comments: HashMap::new(),
            added_comments: RefCell::new(Vec::new()),
        };
        let mut state = State::default();
        let output = execute_with_api(
            &api,
            None,
            Command::Digest,
            true,
            &config(),
            &mut state,
            10_000_000_000,
        )
        .unwrap();
        assert!(output.starts_with("# SD ticket escalator weekly digest"));
        assert!(output.contains("### requester@example.com"));
        assert!(output.contains("### Email"));
    }

    #[test]
    fn load_token_requires_non_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let mut config = Config::default();
        config.service_desk.token_file = missing;
        assert!(load_token(&config).is_err());
        let empty = dir.path().join("empty");
        fs::write(&empty, " \n").unwrap();
        config.service_desk.token_file = empty;
        assert!(load_token(&config).is_err());
        let valid = dir.path().join("valid");
        fs::write(&valid, "token-value\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&valid, fs::Permissions::from_mode(0o600)).unwrap();
        }
        config.service_desk.token_file = valid;
        assert_eq!(load_token(&config).unwrap(), "token-value");
    }

    #[test]
    fn check_configuration_validates_files_and_state_offline() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        fs::write(&token, "token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let state_path = dir.path().join("state.json");
        let mut cfg = config();
        cfg.service_desk.token_file = token;
        cfg.runtime.state_file = state_path.clone();
        let output = check_configuration(&cfg).unwrap();
        assert!(output.contains("configuration valid"));
        assert!(output.contains("not created yet"));
        assert!(output.contains("notifications: slack_webhook"));
        State::default().save(&state_path).unwrap();
        let output = check_configuration(&cfg).unwrap();
        assert!(output.contains("schema_version=1"));
    }
}
