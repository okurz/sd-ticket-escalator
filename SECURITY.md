# Security policy

## Reporting a vulnerability

Do not open a public issue for security problems. Report suspected
vulnerabilities privately through GitHub Security Advisories for
`okurz/sd-ticket-escalator`:

https://github.com/okurz/sd-ticket-escalator/security/advisories/new

Include the affected version or commit, a concise description, reproduction
steps with secrets/tokens removed, and any suggested mitigation. Never paste
Service Desk tokens, Slack webhook URLs, SMTP passwords, or unredacted ticket
content into reports.

## Supported versions

The project is deployed from pinned `main` commit images (`sha-*`). Security
fixes land on `main`; older deployment tags are not maintained separately
unless explicitly stated in deployment notes.

## Secret handling and rotation

- Service Desk tokens, LLM URL files, SMTP passwords, and config files with
  credentials must not be world-readable. Use mode `0600` locally; Kubernetes
  projected secret/config volumes may use group-readable `0440` with a
  dedicated service group.
- Never commit tokens, webhook URLs, or state files. Rotate a leaked Service
  Desk token or Slack webhook immediately in the source system, update the
  token file/Secret, and re-run a dry-run verification.
- If a token or webhook URL was committed or printed in logs, rotate it,
  remove it from repository history as needed, and verify no stale copies
  remain in deployment manifests or state.
- Report disclosure of ticket personal data or LLM prompt data through the
  same private advisory channel.
