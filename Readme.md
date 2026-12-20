# sd-ticket-escalator

Audits Service Desk requests and escalates requests that stay without a
substantive reply, without turning SD into a spam channel.

The tool classifies active requests from their public comment stream, ignores
triage notices and internal notes, and plans an escalation ladder on the same
request history:

1. Reminder comment at N days (N configured and scaled by impact/urgency).
2. Linked higher-priority reminder ticket at N+5 days.
3. Optional chat/email notification nudge at N+10 days (requires configured
   backend and live approval; not an escalation substitute).
4. Weekly digest grouped by requester and team.

Formal High/High escalation follow-up stages are proposed but not implemented.
Live writes stay disabled by default and require explicit approval.

## Usage

```sh
sd-ticket-escalator audit          # read-only classification and planned actions
sd-ticket-escalator run            # dry-run by default; --live or config live=true writes
sd-ticket-escalator digest         # Markdown weekly digest with process problem instances
sd-ticket-escalator process-update # proposed consolidated tracking comment from local history
sd-ticket-escalator check          # offline config, secret-file, notifier, state validation
```

Global flags: `--config PATH`, `--live`, `--dry-run` (overrides config live
mode). `audit` and `digest` are always read-only.

## Configuration

Copy `config.example.toml` to `~/.config/sd-ticket-escalator/config.toml`
(keep the local override untracked) and adjust host, accounts, token path and
notification settings. Default paths: config
`~/.config/sd-ticket-escalator/config.toml`, token
`~/.config/sd-ticket-escalator/token` (mode `600`), state
`~/.local/state/sd-ticket-escalator/state.json`.

`[escalation] quiet_periods` lists recurring `MM-DD..MM-DD` ranges
(default `["12-18..01-07"]`); matching dates suppress all escalation actions
and do not count as business days.

Reminder comments address the configured `[escalation.team_mentions]` for the
request component when present, else an individual assignee, else
`[escalation] fallback_addressee`, else the Service Desk team for the
component. Shared organizations and missing assignees are not treated as
individual mentions. The linked escalation ticket uses the fallback addressee
because the first reminder went unanswered.

A public human comment on a request can pause all escalation actions with
`don't remind before YYYY-MM-DD` (case-insensitive). Common wording variants
such as `do not remind me before` and minor typos are accepted. For example,
`don't remind before 2027-01-15` suppresses actions through 2027-01-14 and
allows them again on 2027-01-15 in the `[runtime] timezone`. The latest valid
directive wins and classification/audit output stays visible. Automated
reminder and process-update comments include a footer with this instruction
and the project link.

`[service_desk] included_reporters` limits auditing and escalation to requests
whose reporter email, API name, display name, or email local-part matches an
entry (case-insensitive). An empty list includes all reporters;
`include_unlisted_reporters = true` explicitly disables the scope filter.
`ignored_requests = [{ key = "SD-1", reason = "why", date = "YYYY-MM-DD" }]`
manually suppresses requests from audit, digest, reminders, linked tickets,
nudges, and process tracking.

Optional `[llm]` triage is disabled by default (`enabled = false`). When
enabled and reachable, the `/api/chat` payload includes the ticket key,
summary, impact/urgency/team labels, optional description, and the last
`max_comments` public non-escalation-marker comments prefixed only with
`[requester]` or `[support]` role labels; each field is bounded by
`max_body_chars`. Internal comments, comment author personal fields, and tokens
are not included, but free-text ticket fields can themselves contain personal
data or email addresses. `base_url_file` can point to an untracked URL file
such as `~/.secrets/llm_url`. Only confident `parked_no_reply_needed`
decisions (>= 80%) suppress all escalation actions; low confidence, errors,
timeouts, malformed responses, or a missing endpoint fall open to
deterministic classification. Decisions are cached in state by the full
prompt fingerprint (request key, last public comment id/checksum, system
prompt, and bounded ticket text) plus model, shown in audit/digest, and can be
overridden per request with `force_substantive_requests` or by disabling LLM
triage.

Notification backends: Slack webhook/Workflow URL or SMTP email-to-Slack
channel, with per-team destination mapping. Deployment and systemd user timer
examples are in `doc/deployment.md` and `contrib/systemd/`.

## Architecture

See [doc/architecture.md](doc/architecture.md) for module responsibilities,
data flow, and safety invariants, and [doc/operations.md](doc/operations.md)
for validation, failure handling, backup/restore, and troubleshooting.

## Security

See [SECURITY.md](SECURITY.md) for private vulnerability reporting and secret
handling. See [CONTRIBUTING.md](CONTRIBUTING.md) for setup, checks, and PR
expectations. Tokens, LLM URL files, and config files must not be world-readable;
state files are written with mode `0600`.

## Development

Run `make help` for available targets.

MSRV is Rust 1.88 (edition 2024 with let-chains).

```sh
make test        # tests, style, security, YAML/Actions/manifest checks
make checkstyle  # formatting, Clippy, lockfile, rustdoc checks
make coverage    # tests with 90% line coverage gate (cargo-llvm-cov)
make tidy        # format and apply Clippy fixes
make setup-hooks # install pre-commit hooks
```

Static checks need `yamllint`, `actionlint`, `kubeconform`, and security checks
need `cargo-deny`; CI installs pinned versions.
