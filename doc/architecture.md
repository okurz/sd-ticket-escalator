# Architecture

`sd-ticket-escalator` is a single-shot Rust CLI that audits Service Desk
requests and performs explicitly approved escalation actions. There is no
daemon or database; operational schedules run subcommands from systemd or
Kubernetes CronJobs.

## Module map

- `cli` / `main`: typed clap commands (`audit`, `run`, `digest`,
  `process-update`) and global `--config`, `--live`, `--dry-run` flags.
- `config`: typed TOML settings with unknown-field rejection, defaults, URL
  validation, and tilde/XDG path expansion.
- `security`: sensitive-file permission checks, HTTPS validation with explicit
  `allow_insecure_http` opt-in, secret file reads, and URL redaction.
- `sd`: Service Desk REST client behind `ServiceDeskApi`/`Transport` traits,
  pagination caps, bounded HTTP responses, and path-key validation.
- `classify`: deterministic public-comment classifier (triage notices and
  escalation markers are ignored; requester/approver states are explicit).
- `snooze`: public `don't remind before YYYY-MM-DD` parser and footer text.
- `planner`: scope/status filtering, request assessment, linked/chat planning,
  and per-run request-type metadata cache.
- `calendar`: timezone-aware local dates and business-day/quiet-period age
  calculation.
- `sd_fields`: Service Desk priority/label/choice conversion helpers.
- `messages`: reminder, linked-ticket, and footer message rendering.
- `actions`: escalation action definitions and side-effecting execution with
  incremental state persistence.
- `llm`: opt-in Ollama `/api/chat` triage, bounded prompt construction,
  fail-open parsing, and fingerprint cache keys.
- `notifier`: Slack webhook and SMTP email transports with target resolution.
- `state`: versioned JSON state, atomic writes, exclusive locking, and
  retention pruning.
- `digest` / `tracking`: weekly Markdown digest and consolidated process
  update rendering.
- `app`: command orchestration, live-run lock/persistence, failure isolation,
  and exit status.

## Data flow

```text
app::run
  config.validate -> token permissions -> optional state lock -> State::load
  plan_requests_with_llm
    list_requests (paged)
    filter excluded status / ignored key / reporter scope
    list_comments -> classify -> calendar age -> LLM cache/triage -> snooze/quiet
    build next EscalationAction (reminder, linked ticket, comment completion, nudge)
  audit/dry-run: format read-only output, never save state
  live run: execute actions with persistence after each successful step,
            summarize failures, prune state, print output, exit non-zero on failure
  digest: render Markdown
  process-update: render pending reminder events
```

## Safety invariants

- `audit`, `digest`, dry-run, and `process-update` never perform external
  writes or save state. Live writes require `--live` or `[escalation] live =
  true`; `--dry-run` always wins.
- Service Desk comments carry stable markers; local state plus markers keep
  reminder and linked-ticket stages idempotent. Linked-ticket creation persists
  an intent and created key before posting the follow-up comment, so retries
  complete the comment instead of creating a duplicate ticket.
- State writes are atomic and `0600`; live runs hold an exclusive lock. State
  contains request keys, URLs, requester labels, event history, and LLM
  decision metadata, bounded by `[runtime] retention_days`.
- LLM triage is opt-in, bounded, and fail-open; only confident
  `parked_no_reply_needed` decisions suppress actions, and operators can
  override per request.
- Warnings and failure summaries go to stderr/output without logging tokens,
  webhook secrets, or ticket bodies.
- URL schemes and secret-file permissions fail closed unless explicitly opted
  in.

## Adding an escalation stage or config field

1. Extend config types/defaults and `config.example.toml`; update
   `Config::validate` and docs.
2. Add action variant and message rendering; persist any new state fields with
   backward-compatible serde defaults and bump `STATE_SCHEMA_VERSION` only for
   incompatible changes.
3. Implement the side effect in `actions` with persistence ordering that
   prevents duplicates on partial failure.
4. Add fixture/mock tests for planning, failure recovery, and dry-run output;
   keep live sends out of tests. Update `doc/deployment.md` and deployment
   manifest assertions when config or manifests change.

## Testing

`make test` runs unit/integration tests, rustfmt, Clippy with warnings denied,
lock/doc checks, `cargo-deny`, YAML lint, actionlint, and kubeconform.
`make coverage` enforces the line coverage threshold with `cargo-llvm-cov`.
All network behavior is exercised through mock transports or local fixture
servers; no test performs live Service Desk, Slack, SMTP, or LLM requests.
