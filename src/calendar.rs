//! Local-date and business-day calculations using runtime timezone/quiet periods.

use anyhow::{Context, Result};
use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;

use crate::config::QuietPeriod;

pub fn elapsed_days(
    reference_ms: i64,
    now_ms: i64,
    business_days: bool,
    timezone: &str,
    quiet_periods: &[QuietPeriod],
) -> Result<u32> {
    if now_ms <= reference_ms {
        return Ok(0);
    }
    let tz = TimeZone::get(timezone).with_context(|| format!("unknown timezone {timezone}"))?;
    let reference = Timestamp::from_millisecond(reference_ms)
        .context("invalid reference timestamp")?
        .to_zoned_datetime(tz.clone())
        .date();
    let now = Timestamp::from_millisecond(now_ms)
        .context("invalid current timestamp")?
        .to_zoned_datetime(tz)
        .date();
    if !business_days {
        return Ok((now - reference).get_days().max(0) as u32);
    }
    let mut days = 0;
    let mut date = reference;
    while date < now {
        date = date.tomorrow().context("date overflow")?;
        if !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
            && !quiet_periods.iter().any(|period| period.contains(date))
        {
            days += 1;
        }
    }
    Ok(days)
}

pub(crate) fn local_date(ms: i64, timezone: &str) -> Result<Date> {
    let tz = TimeZone::get(timezone).with_context(|| format!("unknown timezone {timezone}"))?;
    let timestamp = Timestamp::from_millisecond(ms).context("invalid timestamp")?;
    Ok(timestamp.to_zoned_datetime(tz).date())
}
