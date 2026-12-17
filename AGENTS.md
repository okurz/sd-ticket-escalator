# sd-ticket-escalator Agent Guidelines

Rust CLI tool for auditing and escalating unanswered Service Desk requests.
Uses: Rust, cargo, rustfmt, clippy, gitlint, pre-commit.

## Build & Test Commands

- `make help`: list available targets.
- `make tidy`: format code and apply clippy fixes.
- `make checkstyle`: run rustfmt, clippy with warnings as errors, and lockfile
  checks.
- `make test`: run tests and all style checks.
- `make build`: build the project with the locked dependency set.

## Verification

- Always verify `make test` exits 0 and inspect the final output for failures.
- Do NOT suppress linter warnings or add exclusions just to bypass checks;
  refactor instead.
- Every behavior change needs corresponding test coverage. Prefer unit tests
  near pure logic and integration tests for the CLI and HTTP boundaries.

## Maintainability

- Keep modules small and focused; prefer private helpers for internal logic.
- Comment only the _why_ of complex logic and external API constraints, never
  _what_ the code does.
- Keep test names self-explanatory instead of in-file comments.

## Commit Guidelines

- Use conventional commit titles; keep the subject within 50 columns and wrap
  the body at 80 columns.
- For non-trivial changes, state motivation, design choices, and user benefit
  in the body when the diff does not already make them obvious.

## Constraints

- Never commit tokens, credentials, local config overrides, or state files.
- Never run commands that delete unversioned files without confirmation.
