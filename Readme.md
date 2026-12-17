# sd-ticket-escalator

Audits Service Desk requests and escalates requests that stay without a
substantive reply, without turning SD into a spam channel.

The tool is planned as a Rust CLI: a read-only daily audit classifies every
visible open request from its public comment stream, and later opt-in steps
escalate the same request with one reminder, a priority raise, and a chat nudge
instead of creating duplicate tickets.

## Development

Run `make help` for the available targets.

```sh
make test       # tests and style checks
make checkstyle # formatting, Clippy, lockfile check
make tidy       # format and apply Clippy fixes
make setup-hooks # install pre-commit hooks
```
