//! Bounded retry policy for idempotent read-only operations.

use std::fmt;
use std::time::Duration;

use anyhow::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: usize,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
        }
    }
}

#[derive(Debug)]
pub struct RetryableError {
    pub retry_after: Option<Duration>,
    pub message: String,
}

impl fmt::Display for RetryableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RetryableError {}

pub fn is_retryable(error: &Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<RetryableError>().is_some())
}

pub fn retry_after(error: &Error) -> Option<Duration> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RetryableError>())
        .and_then(|retryable| retryable.retry_after)
}

pub fn retry_read<T>(
    policy: &RetryPolicy,
    mut operation: impl FnMut() -> Result<T>,
    mut sleep: impl FnMut(Duration),
) -> Result<T> {
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 1;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt >= max_attempts || !is_retryable(&error) => return Err(error),
            Err(error) => {
                let delay = retry_after(&error)
                    .unwrap_or_else(|| {
                        policy
                            .base_delay
                            .saturating_mul(1u32 << (attempt - 1).min(16))
                    })
                    .min(policy.max_delay);
                sleep(delay);
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn retryable(message: &str, retry_after: Option<Duration>) -> Error {
        Error::new(RetryableError {
            retry_after,
            message: message.to_owned(),
        })
    }

    #[test]
    fn retries_until_success_and_records_backoff() {
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(10),
        };
        let calls = Cell::new(0);
        let mut sleeps = Vec::new();
        let result = retry_read(
            &policy,
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(retryable("temporary", None))
                } else {
                    Ok("ok")
                }
            },
            |delay| sleeps.push(delay),
        );
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 3);
        assert_eq!(sleeps, vec![Duration::from_secs(1), Duration::from_secs(2)]);
    }

    #[test]
    fn honors_retry_after_and_stops_after_max_attempts() {
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(5),
        };
        let calls = Cell::new(0);
        let mut sleeps = Vec::new();
        let result: Result<()> = retry_read(
            &policy,
            || {
                calls.set(calls.get() + 1);
                Err(retryable("rate limited", Some(Duration::from_secs(30))))
            },
            |delay| sleeps.push(delay),
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 3);
        assert_eq!(sleeps, vec![Duration::from_secs(5), Duration::from_secs(5)]);
    }

    #[test]
    fn does_not_retry_non_retryable_errors() {
        let calls = Cell::new(0);
        let mut sleeps = Vec::new();
        let result: Result<()> = retry_read(
            &RetryPolicy::default(),
            || {
                calls.set(calls.get() + 1);
                anyhow::bail!("permanent")
            },
            |delay| sleeps.push(delay),
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
        assert!(sleeps.is_empty());
    }
}
