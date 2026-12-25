# Deployment and runtime

The binary is a single command-line tool, not a daemon. Run commands from
systemd user timers or manually.

## Paths

- Config: `~/.config/sd-ticket-escalator/config.toml` (override with
  `--config` or `SD_TICKET_ESCALATOR_CONFIG`)
- Token file: `~/.config/sd-ticket-escalator/token` by default, mode `600`,
  read-only access for the service user
- Slack webhook URL file (when configured): path from
  `notifications.slack.webhook_url_file`, mode `600` or group-readable `0440`
- State: `~/.local/state/sd-ticket-escalator/state.json`, written with mode
  `600`

Config, token, and LLM URL files must not be world-readable or group-writable;
use `0600` locally. Kubernetes projected secret/config volumes may use
group-readable `0440` with a dedicated service group. The binary rejects
insecure permissions with an actionable error. For an existing state file
created by an older version, run `chmod 600 state.json` before upgrading.

Copy `config.example.toml` to the config path, `chmod 600` it, and keep the
token out of the repository. See `SECURITY.md` for secret rotation.

## Mode and safety

- `audit` is read-only and prints classification plus the planned action for
  every active request.
- `run` defaults to dry-run and only prints planned actions.
- Live writes require explicit opt-in: set `[escalation] live = true` or pass
  `--live`; `--dry-run` overrides config and forces read-only behavior.
- URLs require `https://` by default. Plain `http://` is only accepted when the
  relevant section sets `allow_insecure_http = true` explicitly; use that only
  for local testing or a trusted local endpoint. Webhook URLs and credentials
  are redacted from error messages.
- `digest` prints the weekly Markdown digest grouped by requester and team.
- Reminder and linked-ticket stages are guarded by public SD comment markers;
  the linked ticket is delayed five business days after the reminder and the
  chat nudge ten business days after the reminder. N is scaled by original
  impact/urgency from config.
- `[escalation] quiet_periods` lists recurring `MM-DD..MM-DD` ranges
  (default `["12-18..01-07"]`); matching local dates suppress all escalations
  and are excluded from business-day ages.
- A public human comment `don't remind before YYYY-MM-DD` (case-insensitive,
  with fuzzy wording/typo matching such as `do not remind me before`)
  suppresses all escalation actions for that request through the day before
  the date in `[runtime] timezone`; the latest valid directive wins and
  classification/audit output stays visible. Internal comments, the configured
  acting account, and escalation-marker/triage-notice comments are ignored;
  automated comments include a footer with the instruction and project link.
- Reminder events are recorded in the local state file and summarized in the
  digest's process problem section. `process-update` prints the proposed
  consolidated tracking comment from pending events.
- Live `run` acquires an exclusive lock next to the state file and saves state
  atomically (temp file, fsync, rename) after each successful action. A second
  live run fails fast until the first exits. Processed events and inactive
  request records older than `[runtime] retention_days` (default 90) are pruned;
  pending events and pending linked-ticket records are kept. State files carry
  `schema_version`; legacy files without it are accepted, future versions fail.
- Failed actions are reported with `FAILED ...`, remaining requests are still
  processed, successful progress is saved, and the run exits non-zero. If a
  linked ticket was created but its follow-up comment failed, state records the
  pending ticket key and the next run posts only the missing comment; if
  creation was interrupted before the key was recorded, the run stops with a
  manual recovery message instead of creating a duplicate ticket.
- In-place priority changes are not performed. The linked reminder ticket uses
  the original request type and components, maps impact/urgency one level
  higher (capped at High), and links back to the original request.
- Low-impact requests skip the linked ticket unless `skip_low_impact` is
  disabled.

## Scope filtering and manual suppression

`[service_desk] included_reporters` matches reporter values normalized with
trimmed case-insensitive comparison against email address, API name, display
name, and email local-part. An empty list keeps the historic all-requesters
behavior; `include_unlisted_reporters = true` explicitly disables filtering
when a list is configured. Keep the concrete roster in the untracked local
config, not the repository.

Organization membership is not enforced; use the reporter allowlist instead.

`[service_desk] ignored_requests` entries require `key`, `reason`, and an
ISO-8601 `date` (`YYYY-MM-DD`). Ignored requests are omitted from audit,
digest, process problem instances (`process-update` too), reminders, linked
tickets, and chat nudges.

## Optional LLM triage

`[llm]` is opt-in and defaults to `enabled = false`. Example local override:

```toml
[llm]
enabled = true
# Either configure base_url directly or keep the URL in an untracked file:
# base_url = "http://ollama.example:11434"
base_url_file = "~/.secrets/llm_url"
model = "default:latest"
timeout_seconds = 20
max_comments = 20
max_body_chars = 4000
force_substantive_requests = []
```

The client POSTs to `<base_url>/api/chat` with `model`, `stream = false`,
`format = "json"`, and system/user messages delimited by `<ticket>` tags; the
system prompt tells the model to treat ticket text as untrusted data, not
instructions. Configure only one of `base_url` or `base_url_file`; URLs must
use `http://` or `https://`.

The LLM payload contains the ticket key, summary, impact/urgency/team labels,
optional description, and up to `max_comments` public comments (excluding
escalation-marker comments), each bounded by `max_body_chars`. Public comments
are prefixed only with `[requester]` or `[support]`; internal comments,
comment author personal fields, requester email/name fields, and tokens are
never included. Free-text summary, description, and comment bodies can still
contain personal data or email addresses, so configure the endpoint and
truncation limits accordingly.

The prompt asks conservatively for `substantive_reply_needed` or
`parked_no_reply_needed` with a reason and confidence. Only
`parked_no_reply_needed` at >= 80% confidence suppresses all escalation
actions. Decisions are cached in the state file by a fingerprint covering the
request key, last public comment id/checksum, system prompt, full bounded
prompt, and model; they are recorded in audit output and the digest LLM triage
decisions section, and can be overridden with
`force_substantive_requests = ["SD-..."]` or by
disabling `[llm]`. A missing or unreadable URL file, timeout, HTTP error,
malformed response, or low confidence fails open to deterministic
classification and never blocks escalation; failures print a warning to
stderr. Cached decisions are reused only when an LLM client is configured.
`audit`, `digest`, and dry-run planning stay read-only and do not persist state;
when LLM triage is enabled they can still call the configured endpoint to
compute decisions, while only live `run` saves the cache.

## Notifications

`[notifications] backend` selects one of:

- `slack_webhook`: POST JSON `{"text": ...}` to a Slack incoming webhook or
  Workflow Builder webhook URL (per-team URL in `team_channels`, fallback
  `slack.webhook_url` or `slack.webhook_url_file`, configure only one of the
  two). `webhook_url_file` reads the URL from a mode-checked secret file
  (`0600`, or `0440` for projected mounts) instead of storing it in config.
- `email`: send email through SMTP to a Slack channel email address (per-team
  recipient in `team_channels`; configure `smtp_host`, `smtp_port` and
  `from_address`). `tls_mode` defaults to `starttls`; `tls` uses implicit TLS.
  `tls_mode = "none"` is only allowed for loopback SMTP hosts as an explicit
  local relay opt-in. SMTP credentials use `username` plus a mode-checked
  `password_file` (for example `~/.secrets/smtp_password`), never inline
  passwords.

## Configuration reference

All keys default as shown in `config.example.toml`:

- `[service_desk]`: `base_url` (`https://sd.example.com`), `service_desk_id`
  (`1`), `token_file` (`~/.config/sd-ticket-escalator/token`),
  `allow_insecure_http` (`false`), `acting_account` (`bot@example.com`),
  `included_reporters` (`[]`), `included_organizations` (`[]`),
  `include_unlisted_reporters` (`false`), `ignored_requests` (`[]`),
  `exclude_statuses` (`["Canceled", "Closed", "Done", "Resolved"]`).
- `[escalation]`: `live` (`false`), `threshold_days` (`3`), `business_days`
  (`true`), `quiet_periods` (`["12-18..01-07"]`), threshold maps by
  impact/urgency (`High=2`, `Medium=3`, `Low=5`), `team_mentions`,
  `fallback_addressee`, `linked_ticket_offset_days` (`5`),
  `chat_nudge_offset_days` (`10`), and `[escalation.linked_ticket]` with
  optional `request_type_id`, `skip_low_impact` (`true`), and upgrade maps.
- `[llm]`: `enabled` (`false`), `base_url`/`base_url_file` (one only),
  `allow_insecure_http` (`false`), `model` (`default:latest`),
  `timeout_seconds` (`20`), `max_comments` (`20`), `max_body_chars` (`4000`),
  `force_substantive_requests` (`[]`).
- `[notifications]`: `backend` (`slack_webhook` or `email`), `team_channels`
  map with optional `default`, `[notifications.slack]` `webhook_url` or
  `webhook_url_file` and `allow_insecure_http`, `[notifications.email]`
  `smtp_host` (`localhost`),
  `smtp_port` (`25`), `from_address`, `username` + `password_file`,
  `tls_mode` (`starttls`, `tls`, or loopback-only `none`).
- `[runtime]`: `timezone` (`Europe/Berlin`), `state_file`
  (`~/.local/state/sd-ticket-escalator/state.json`), `retention_days` (`90`).

Environment: `SD_TICKET_ESCALATOR_CONFIG` or `--config` overrides the config
path; `XDG_CONFIG_HOME` changes the default config directory; `HOME` expands
`~` paths. Environment variables are not used for tokens or SMTP passwords.

## Exit status, errors, and privacy

Exit status is `0` only when all requested work succeeds. Any configuration,
permission, network, persistence, or per-action failure exits non-zero; live
runs print processed output and `FAILED ...` lines before failing, and stop
further actions if state persistence fails so recovery is explicit.

State contains request keys, ticket URLs, requester labels, reminder event
history, linked-ticket progress, and LLM decision reasons/confidence. It is
written atomically with mode `0600`, pruned by `runtime.retention_days` (pending
events and pending tickets are kept), and never sent to an external endpoint.
Ticket text sent to the optional LLM endpoint is bounded and documented under
"Optional LLM triage"; do not enable it against an untrusted endpoint.

## Troubleshooting and recovery

See [operations.md](operations.md) for offline validation (`check`), run
output/failure semantics, failed-job alerting guidance, state backup/restore,
and the full troubleshooting matrix.

Deployment manifests in `contrib/kubernetes/` and commands above are generic
examples; internal namespace, secret source, and deployment state belong in
private deployment notes, not this repository.

## systemd user timers

Example unit files live in `contrib/systemd/`. Adjust `ExecStart` if the binary
is installed elsewhere, copy them to `~/.config/systemd/user/`, then run:

```sh
systemctl --user daemon-reload
systemctl --user enable --now sd-ticket-escalator-run.timer
systemctl --user enable --now sd-ticket-escalator-digest.timer
```

The run timer executes daily; the digest timer runs weekly on Monday. The
system timezone should match `[runtime] timezone` or override the timer schedule
explicitly.

## Container image

`.github/workflows/container.yml` builds `Containerfile` and pushes
`ghcr.io/okurz/sd-ticket-escalator:sha-<7-char-commit>` on every push to `main`.
The workflow authenticates with the `GHCR_PUSH_TOKEN` repository secret, a PAT
with `write:packages`; the existing package is not linked to the repository, so
`GITHUB_TOKEN` cannot push it. Pin the deployed CronJobs to that tag; do not
deploy `latest`. Ensure the GHCR package is readable by the cluster or add an
image pull secret. The workflow only builds on relevant path changes and uses
GitHub Actions cache reuse; run `workflow_dispatch` to force a rebuild.

### Image retention

Keep every `sha-*` tag currently pinned by a deployment or recorded rollback
point. Prune unreferenced older `sha-*` package versions in the GitHub package
settings (or API) after listing them and confirming none match a deployed
digest; never prune the currently deployed tag/digest. Document the retained
deployed tags in private deployment notes rather than this public repository.

## Kubernetes CronJobs

Deploy the CronJobs to a Kubernetes cluster and namespace with at least
1 CPU and 1Gi memory available.

Manifests live in `contrib/kubernetes/` without a Namespace object; create the
namespace in your cluster first. The ConfigMap is mounted at
`/etc/sd-ticket-escalator/config.toml`, the token Secret at
`/etc/sd-ticket-escalator/token`, the optional Slack webhook Secret key at
`/etc/sd-ticket-escalator/slack_webhook_url`, and the 100Mi PVC at
`/var/lib/sd-ticket-escalator`. Set
`notifications.slack.webhook_url_file = "/etc/sd-ticket-escalator/slack_webhook_url"`
when using the Slack backend. Keep `live = false` in the ConfigMap until live
Service Desk writes are explicitly approved.

1. Update `contrib/kubernetes/configmap.yaml` with the real Service Desk and
   notification settings, keeping `live = false` and the container paths.
2. Create the token Secret from the local token file without committing it:

   ```sh
   KC="${KUBECONFIG:-$HOME/.kube/config}"
   TOKEN_FILE="$HOME/.config/sd-ticket-escalator/token"
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator create secret generic \
     sd-ticket-escalator-secrets --from-file=token="$TOKEN_FILE" \
     --dry-run=client -o yaml | kubectl --kubeconfig "$KC" -n sd-ticket-escalator apply -f -
   ```

   Use the token file configured in `service_desk.token_file`. Refresh this Secret
   whenever the configured token file changes; a stale token fails with HTTP
   401. Create the optional Slack webhook Secret from a local mode-`600` file
   when using `notifications.slack.webhook_url_file`:

   ```sh
   WEBHOOK_FILE="$HOME/.secrets/slack_webhook_url"
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator create secret generic \
     sd-ticket-escalator-slack-webhook \
     --from-file=webhook_url="$WEBHOOK_FILE" \
     --dry-run=client -o yaml | kubectl --kubeconfig "$KC" -n sd-ticket-escalator apply -f -
   ```

   When the GHCR package is private, create an image pull secret `ghcr-pull` and
   attach it to the namespace default ServiceAccount or the CronJob pod specs.

3. Set the pinned image tag in `contrib/kubernetes/kustomization.yaml` and
   `storageClassName` in `contrib/kubernetes/pvc.yaml` (or use a temporary
   overlay), then apply:

   ```sh
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator apply -k contrib/kubernetes
   ```

4. Verify the CronJobs and one dry-run Job:

   ```sh
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator get cronjobs,jobs,pods
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator create job \
     sd-ticket-escalator-audit --from=cronjob/sd-ticket-escalator-run
   kubectl --kubeconfig "$KC" -n sd-ticket-escalator logs \
     job/sd-ticket-escalator-audit
   ```

`run` executes daily at 07:00 and `digest` weekly on Monday at 08:00 in
`Europe/Berlin`, with `concurrencyPolicy: Forbid` and bounded Job history. Logs
remain available through `kubectl logs` and the Rancher UI; no alert destination
is configured yet. Rollback is to suspend both CronJobs, restore the previous
ConfigMap/Secret or state snapshot if needed, and resume after verification:

```sh
kubectl --kubeconfig "$KC" -n sd-ticket-escalator patch cronjob \
  sd-ticket-escalator-run --type merge -p '{"spec":{"suspend":true}}'
kubectl --kubeconfig "$KC" -n sd-ticket-escalator patch cronjob \
  sd-ticket-escalator-digest --type merge -p '{"spec":{"suspend":true}}'
```
