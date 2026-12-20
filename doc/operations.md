# Operations runbook

This runbook covers scheduled operation, failure visibility, state backup and
recovery, and troubleshooting. Deployment shapes are in `deployment.md`; keep
internal hosts, namespaces, and secret locations in private deployment notes.

## Offline validation

Run `sd-ticket-escalator check --config <path>` before deploying config,
rotating tokens, or enabling live mode. It validates config fields/URLs, token
and secret-file permissions, notifier credentials/file setup, optional LLM URL
resolution, and existing state schema without making network calls or writing
state.

## Run output and failure semantics

- `audit`, dry-run `run`, `digest`, and `live` runs print a concise `summary:`
  line to stderr with request counts, excluded counts, request failures,
  planned/executed/failed actions, and elapsed milliseconds. Digest Markdown
  stays on stdout.
- Read-only Service Desk/LLM requests retry up to 3 attempts on timeouts/429/
  5xx with bounded backoff and `Retry-After` support. Write POSTs are not
  blindly retried; linked-ticket recovery uses persisted pending state.
- Per-request read failures are reported as `FAILED ...` (and a digest
  "Request failures" section), remaining requests are still processed, and the
  process exits non-zero if any failure occurred.
- Action failures are isolated and reported; successful progress is saved.
  State-save failures stop further actions and exit non-zero so operators can
  recover without duplicate side effects.

## Scheduled job failure alerting

The binary exits non-zero on configuration, permission, network, partial
request, action, or persistence failures. Configure monitoring/alerts for
failed scheduled Jobs on the generic Kubernetes CronJobs (for example a
CronJob failure event alert or a monitor on Job status/exit code), and route
journald/systemd failures for timer deployments. Include the Job name,
namespace, exit status, and a command to fetch logs; do not include tokens,
webhook URLs, or ticket bodies in alert payloads.

Inspect a failed run with `kubectl logs job/<job-name>` (or
`journalctl --user -u sd-ticket-escalator-run.service`) and correlate the
`FAILED ...` lines with the `summary:` line. LLM outage warnings fail open to
deterministic classification; Service Desk GET failures after retries are
reported per request.

## State backup and restore

State lives at `[runtime] state_file` (for example
`/var/lib/sd-ticket-escalator/state.json` on the PVC). It is written atomically
with mode `0600` and contains requester labels and ticket URLs.

1. Suspend scheduled writers (suspend both CronJobs or stop/disable timers).
2. Confirm no live run is active; wait for any running Job to finish.
3. Copy `state.json` from the PVC to a protected backup location with mode
   `0600` (or create a volume snapshot). Preserve the file, do not edit it.
4. To restore, place the backup as `state.json` at the configured path with
   mode `0600`, then run `sd-ticket-escalator check --config <config>` and a
   dry-run `run` to verify parsing and planned actions.
5. Resume jobs/timers and verify one run's summary/log output. If a linked
   ticket pending record persists, follow the failure report guidance (manually
   verify Service Desk state before clearing pending fields; never delete
   state just to silence a failure).

## Troubleshooting matrix

- `reading token file` / `reading config`: check path exists and use mode
  `0600` (or group-readable `0440` for Kubernetes projected mounts); the
  binary rejects world-readable/group-writable files.
- HTTP 401: token is missing/expired; refresh the token file or Kubernetes
  Secret and re-run `check` plus dry-run.
- HTTP 403/scope issues: verify account visibility and
  `included_reporters`/`included_organizations` settings.
- HTTP 429/timeouts: retries already run; check endpoint health and whether
  another run overlaps (live state lock fails fast).
- LLM outage/malformed response: warnings go to stderr and deterministic
  classification proceeds; verify optional endpoint config with `check`.
- Missing notification target: configure `notifications.team_channels` for the
  team or `default`; live sends still require explicit approval.
- Corrupt or old state: verify permissions, schema version, and restore from
  backup/snapshot; older legacy files without schema version load as current.
- Pending linked-ticket recovery message: inspect Service Desk for a ticket
  whose key was not saved; avoid rerunning live until resolved.
- Stop writes immediately: set `[escalation] live = false` or suspend jobs and
  verify with dry-run `run`.
