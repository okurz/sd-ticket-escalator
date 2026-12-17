# Deployment and runtime

The binary is a single command-line tool, not a daemon. Run commands from
systemd user timers or manually.

## Paths

- Config: `~/.config/sd-ticket-escalator/config.toml` (override with
  `--config` or `SD_TICKET_ESCALATOR_CONFIG`)
- Token file: `~/.config/sd-ticket-escalator/token` by default, mode `600`, read-only
  access for the service user
- State: `~/.local/state/sd-ticket-escalator/state.json`

Copy `config.example.toml` to the config path and keep the token out of the
repository.

## Mode and safety

- `audit` is read-only and prints classification plus the planned action for
  every active request.
- `run` defaults to dry-run and only prints planned actions.
- Live writes require explicit opt-in: set `[escalation] live = true` or pass
  `--live`; `--dry-run` overrides config and forces read-only behavior.
- `digest` prints the weekly Markdown digest grouped by requester and team.
- Reminder and linked-ticket stages are guarded by public SD comment markers;
  the linked ticket is delayed five business days after the reminder and the
  chat nudge ten business days after the reminder. N is scaled by original
  impact/urgency from config.
- Reminder events are recorded in the local state file and summarized in the
  digest's process problem section. `process-update` prints the proposed
  consolidated tracking comment from pending events.
- In-place priority changes are not performed. The linked reminder ticket uses
  the original request type and components, maps impact/urgency one level
  higher (capped at High), and links back to the original request.
- Low-impact requests skip the linked ticket unless `skip_low_impact` is
  disabled.

## Notifications

`[notifications] backend` selects one of:

- `slack_webhook`: POST JSON `{"text": ...}` to a Slack incoming webhook or
  Workflow Builder webhook URL (per-team URL in `team_channels`, fallback
  `slack.webhook_url`).
- `email`: send email through SMTP to a Slack channel email address (per-team
  recipient in `team_channels`; configure `smtp_host`, `smtp_port` and
  `from_address`).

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
