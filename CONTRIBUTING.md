# Contributing

## Prerequisites

- Rust 1.88 or newer (MSRV; CI also checks 1.88.0).
- `cargo-deny` for security checks, plus `yamllint`, `actionlint`, and
  `kubeconform` for static asset checks. `cargo-llvm-cov` runs the coverage
  gate. CI installs pinned versions of these tools.

## Local checks

`make test` is the canonical quality gate for local and CI use:

```sh
make test        # unit/integration tests, style, security, static checks
make checkstyle  # rustfmt, Clippy with warnings denied, lockfile, rustdoc
make coverage    # tests with the 90% line coverage gate
make tidy        # format and apply Clippy fixes
make setup-hooks # install pre-commit hooks
```

CI invokes the same Makefile targets (`check-fmt`, `check-clippy`,
`check-lock`, `check-doc`, `test-unit`, `check-msrv`, `check-static`,
`coverage`) plus `cargo-deny` and commit-range linting. Keep checks green in CI
without suppressing warnings or weakening tests.

## Commit and PR expectations

- Use Conventional Commits; `gitlint` lints commits locally and in CI. Keep
  commit subjects concise and explain motivation/design/user impact when the
  diff does not show it.
- Sign commits as configured in this checkout.
- Keep changes atomic; every behavior change needs tests. Do not make live
  Service Desk, Slack, SMTP, or LLM network calls in tests.
- PRs should describe motivation, live-write/risk impact, and verification
  (`make test`). Mergify evaluates PR merge conditions from `.mergify.yml`;
  required checks include commit lint, fmt, clippy, test, security, static,
  coverage, and MSRV jobs.
- Never commit tokens, webhook URLs, SMTP passwords, local config overrides,
  or state files. Use mode `0600` locally and redact ticket/secret data from
  issues and logs.

## Documentation and design

- `doc/architecture.md`: module responsibilities, data flow, safety invariants,
  and how to extend escalation stages/config.
- `doc/deployment.md` and `doc/operations.md`: deployment, validation,
  failure handling, backup/restore, and troubleshooting.
- `SECURITY.md`: private vulnerability reporting and secret rotation.

When adding config fields, update `config.example.toml`, validation, tests, and
`doc/deployment.md`. Keep state changes backward-compatible and bump schema
only for incompatible changes.
