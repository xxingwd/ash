//! Schedule trigger parsing, validation, and occurrence calculation.
use crate::storage::Result;
use ash_core::AshError;
use chrono::{DateTime, Datelike};
use chrono_tz::Tz;
use croner::Cron;
use serde::{Deserialize, Serialize};

const CALENDAR_YEARS: i32 = 400;
const MAX_DST_RETRIES: usize = 1024;
const MAX_FORWARD_OCCURRENCES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleTrigger {
    Interval {
        seconds: u32,
    },
    Once {
        at: i64,
    },
    Cron {
        expression: String,
        timezone: String,
    },
}

impl ScheduleTrigger {
    pub(crate) fn first(&self, now: i64) -> Result<i64> {
        match self {
            Self::Interval { seconds } => first_interval(*seconds, now),
            Self::Once { at } => {
                if *at <= now {
                    return Err(config("一次性任务的执行时间必须在未来"));
                }
                Ok(*at)
            }
            Self::Cron {
                expression,
                timezone,
            } => {
                let schedule = CronSchedule::parse(expression, timezone, now)?;
                schedule.next_after(now)
            }
        }
    }

    pub(crate) fn occurrence(&self, next_at: i64, now: i64) -> Result<(i64, Option<i64>)> {
        if next_at > now {
            return Err(config("定时任务尚未到期"));
        }
        match self {
            Self::Interval { seconds } => occurrence_interval(*seconds, next_at, now),
            Self::Once { at } => {
                if *at > now {
                    return Err(config("一次性任务尚未到期"));
                }
                if *at < next_at {
                    return Err(config("一次性任务的执行时间早于计划时间"));
                }
                Ok((*at, None))
            }
            Self::Cron {
                expression,
                timezone,
            } => {
                let schedule = CronSchedule::parse(expression, timezone, now)?;
                schedule.occurrence(next_at, now)
            }
        }
    }
}

fn config(message: impl Into<String>) -> AshError {
    let message: String = message.into();
    AshError::Config(message.into())
}

fn interval_period(seconds: u32) -> Result<i64> {
    if seconds == 0 {
        return Err(config("间隔秒数必须大于零"));
    }
    Ok(i64::from(seconds) * 1000)
}

fn first_interval(seconds: u32, now: i64) -> Result<i64> {
    let period = interval_period(seconds)?;
    now.checked_add(period)
        .ok_or_else(|| config("间隔时间超出可表示范围"))
}

fn occurrence_interval(seconds: u32, next_at: i64, now: i64) -> Result<(i64, Option<i64>)> {
    let period = interval_period(seconds)?;
    let elapsed = now
        .checked_sub(next_at)
        .ok_or_else(|| config("定时间隔超出可表示范围"))?;
    let steps = elapsed / period;
    let due = steps
        .checked_mul(period)
        .and_then(|offset| next_at.checked_add(offset))
        .ok_or_else(|| config("定时间隔超出可表示范围"))?;
    let next = due
        .checked_add(period)
        .ok_or_else(|| config("定时间隔超出可表示范围"))?;
    Ok((due, Some(next)))
}

struct CronSchedule {
    cron: Cron,
    timezone: Tz,
}

impl CronSchedule {
    fn parse(expression: &str, timezone: &str, now: i64) -> Result<Self> {
        if !expression.is_ascii() || expression.split_whitespace().count() != 5 {
            return Err(config("Cron 表达式必须是五段 ASCII 文本"));
        }
        let timezone: Tz = timezone
            .parse()
            .map_err(|_| config(format!("无法识别时区: {timezone}")))?;
        let cron = Cron::new(expression)
            .parse()
            .map_err(|error| config(format!("无效的 Cron 表达式: {error}")))?;
        let now = local_datetime(now, &timezone)?;
        ensure_time_fields(&cron)?;
        ensure_calendar_match(&cron, now.year())?;
        Ok(Self { cron, timezone })
    }

    fn local(&self, at: i64) -> Result<DateTime<Tz>> {
        local_datetime(at, &self.timezone)
    }

    /// Returns the first cron occurrence strictly after `after`.
    ///
    /// Croner maps ambiguous local times during a DST fold to the earlier instant.
    /// When that instant is not after the cursor, continue past that local time
    /// until the absolute time advances, so callers never receive a past time.
    fn next_after(&self, after: i64) -> Result<i64> {
        let mut cursor = after;
        let mut previous_local = None;
        for _ in 0..MAX_DST_RETRIES {
            let start = self.local(cursor)?;
            let next = self
                .cron
                .find_next_occurrence(&start, false)
                .map_err(|error| config(format!("无法计算下一次 Cron 触发时间: {error}")))?;
            let local = next.naive_local();
            if previous_local.is_some_and(|previous| local <= previous) {
                return Err(config("Cron 触发时间在时区转换后无法推进"));
            }
            let at = next.timestamp_millis();
            if at > after {
                return Ok(at);
            }
            previous_local = Some(local);
            cursor = at;
        }
        Err(config("Cron 触发时间在时区转换后无法推进"))
    }

    fn occurrence(&self, next_at: i64, now: i64) -> Result<(i64, Option<i64>)> {
        let before_next = next_at
            .checked_sub(1)
            .ok_or_else(|| config("Cron 触发时间超出可表示范围"))?;
        let mut due = self.next_after(before_next)?;
        if due > now {
            return Err(config("Cron 任务没有已到期的触发时间"));
        }
        for _ in 0..MAX_FORWARD_OCCURRENCES {
            let next = self.next_after(due)?;
            if next > now {
                return Ok((due, Some(next)));
            }
            due = next;
        }
        let latest = self.latest_at_or_before(now, due)?;
        let next = self.next_after(now)?;
        Ok((latest, Some(next)))
    }

    /// Finds the latest occurrence at or before `now`, given a known occurrence
    /// `anchor` that is also at or before `now`. Occurrences are whole seconds.
    fn latest_at_or_before(&self, now: i64, anchor: i64) -> Result<i64> {
        let anchor_seconds = anchor.div_euclid(1000);
        let mut lower = anchor_seconds
            .checked_sub(1)
            .ok_or_else(|| config("Cron 搜索范围超出可表示范围"))?;
        let mut upper = now.div_euclid(1000);
        let mut latest = anchor;
        while upper - lower > 1 {
            let mid = lower + (upper - lower) / 2;
            let at = self.next_after(
                mid.checked_mul(1000)
                    .ok_or_else(|| config("Cron 搜索范围超出可表示范围"))?,
            )?;
            if at <= now {
                lower = mid;
                latest = at;
            } else {
                upper = mid;
            }
        }
        Ok(latest)
    }
}

fn local_datetime(at: i64, timezone: &Tz) -> Result<DateTime<Tz>> {
    let utc = DateTime::from_timestamp_millis(at).ok_or_else(|| config("时间超出可表示范围"))?;
    Ok(utc.with_timezone(timezone))
}

fn ensure_time_fields(cron: &Cron) -> Result<()> {
    let valid = matches!(cron.pattern.next_hour_match(0), Ok(Some(_)))
        && matches!(cron.pattern.next_minute_match(0), Ok(Some(_)))
        && matches!(cron.pattern.next_second_match(0), Ok(Some(_)));
    if valid {
        Ok(())
    } else {
        Err(config("Cron 表达式没有可用的时间字段"))
    }
}

/// Reject expressions whose month/day constraints never match in a full
/// Gregorian cycle before croner scans forward day by day toward year 5000.
fn ensure_calendar_match(cron: &Cron, start_year: i32) -> Result<()> {
    for offset in 0..CALENDAR_YEARS {
        let year = start_year
            .checked_add(offset)
            .ok_or_else(|| config("Cron 日历范围超出可表示范围"))?;
        for month in 1..=12 {
            match cron.pattern.month_match(month) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => return Err(config(format!("无效的 Cron 月份: {error}"))),
            }
            for day in 1..=days_in_month(year, month) {
                match cron.pattern.day_match(year, month, day) {
                    Ok(true) => return Ok(()),
                    Ok(false) => {}
                    Err(error) => return Err(config(format!("无效的 Cron 日期: {error}"))),
                }
            }
        }
    }
    Err(config("Cron 表达式没有可执行日期"))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 31,
    }
}

fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
        Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    fn cron(expression: &str, timezone: &str) -> ScheduleTrigger {
        ScheduleTrigger::Cron {
            expression: expression.into(),
            timezone: timezone.into(),
        }
    }

    #[test]
    fn trigger_serialization_is_tagged_and_strict() {
        let triggers = vec![
            ScheduleTrigger::Interval { seconds: 5 },
            ScheduleTrigger::Once {
                at: 1_700_000_000_000,
            },
            cron("0 9 * * *", "Asia/Shanghai"),
        ];
        insta::assert_json_snapshot!(triggers, @r#"
        [
          {
            "kind": "interval",
            "seconds": 5
          },
          {
            "kind": "once",
            "at": 1700000000000
          },
          {
            "kind": "cron",
            "expression": "0 9 * * *",
            "timezone": "Asia/Shanghai"
          }
        ]
        "#);
        let decoded: Vec<ScheduleTrigger> = serde_json::from_value(json!([
            {"kind": "interval", "seconds": 5},
            {"kind": "once", "at": 1_700_000_000_000i64},
            {"kind": "cron", "expression": "0 9 * * *", "timezone": "Asia/Shanghai"}
        ]))
        .unwrap();
        assert_eq!(decoded, triggers);
    }

    #[test]
    fn trigger_deserialization_rejects_unknown_or_missing_fields() {
        for invalid in [
            r#"{"kind":"interval","seconds":5,"extra":true}"#,
            r#"{"kind":"once","at":10,"seconds":5}"#,
            r#"{"kind":"cron","expression":"0 9 * * *"}"#,
            r#"{"kind":"cron","expression":"0 9 * * *","timezone":"UTC","extra":1}"#,
            r#"{"kind":"unknown"}"#,
            r#"{"kind":"interval","seconds":-1}"#,
            r#"{"kind":"interval"}"#,
            r#"{"seconds":5}"#,
        ] {
            assert!(
                serde_json::from_str::<ScheduleTrigger>(invalid).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn interval_requires_positive_seconds_and_computes_first() {
        let trigger = ScheduleTrigger::Interval { seconds: 90 };
        assert_eq!(trigger.first(1_000).unwrap(), 91_000);
        assert!(ScheduleTrigger::Interval { seconds: 0 }.first(0).is_err());
        assert!(ScheduleTrigger::Interval { seconds: 1 }
            .first(i64::MAX)
            .is_err());
    }

    #[test]
    fn interval_occurrence_returns_latest_due_and_next() {
        let trigger = ScheduleTrigger::Interval { seconds: 2 };
        assert_eq!(
            trigger.occurrence(1_000, 1_000).unwrap(),
            (1_000, Some(3_000))
        );
        assert_eq!(
            trigger.occurrence(1_000, 3_500).unwrap(),
            (3_000, Some(5_000))
        );
        assert_eq!(
            trigger.occurrence(1_000, 5_000).unwrap(),
            (5_000, Some(7_000))
        );
        assert!(trigger.occurrence(1_000, 999).is_err());
        assert!(trigger.occurrence(1_000, i64::MAX).is_err());
        assert!(ScheduleTrigger::Interval { seconds: 0 }
            .occurrence(0, 1_000)
            .is_err());
    }

    #[test]
    fn once_first_requires_future_time() {
        let trigger = ScheduleTrigger::Once { at: 2_000 };
        assert_eq!(trigger.first(1_000).unwrap(), 2_000);
        assert!(trigger.first(2_000).is_err());
        assert!(trigger.first(3_000).is_err());
    }

    #[test]
    fn once_occurrence_expires_once_without_next() {
        let trigger = ScheduleTrigger::Once { at: 2_000 };
        assert_eq!(trigger.occurrence(2_000, 2_000).unwrap(), (2_000, None));
        assert_eq!(trigger.occurrence(2_000, 5_000).unwrap(), (2_000, None));
        assert_eq!(trigger.occurrence(1_500, 2_000).unwrap(), (2_000, None));
        assert!(trigger.occurrence(2_000, 1_999).is_err());
        assert!(trigger.occurrence(2_500, 5_000).is_err());
    }

    #[test]
    fn cron_first_uses_expression_timezone_and_strict_future() {
        let utc_cron = cron("0 9 * * *", "UTC");
        let now = utc(2026, 1, 15, 8, 30, 0);
        assert_eq!(utc_cron.first(now).unwrap(), utc(2026, 1, 15, 9, 0, 0));
        assert_eq!(
            utc_cron.first(utc(2026, 1, 15, 9, 0, 0)).unwrap(),
            utc(2026, 1, 16, 9, 0, 0)
        );

        let new_york = cron("0 9 * * *", "America/New_York");
        assert_eq!(
            new_york.first(utc(2026, 1, 15, 0, 0, 0)).unwrap(),
            utc(2026, 1, 15, 14, 0, 0)
        );
        assert_eq!(
            new_york.first(utc(2026, 7, 15, 0, 0, 0)).unwrap(),
            utc(2026, 7, 15, 13, 0, 0)
        );
    }

    #[test]
    fn cron_occurrence_skips_missed_periods_and_keeps_next_future() {
        let trigger = cron("* * * * *", "UTC");
        let base = utc(2026, 1, 15, 12, 0, 0);
        assert_eq!(
            trigger.occurrence(base, base + 5_000).unwrap(),
            (base, Some(base + 60_000))
        );
        assert_eq!(
            trigger.occurrence(base, base + 190_000).unwrap(),
            (base + 180_000, Some(base + 240_000))
        );
        assert_eq!(
            trigger.occurrence(base + 30_000, base + 130_000).unwrap(),
            (base + 120_000, Some(base + 180_000))
        );
        assert!(trigger.occurrence(base, base - 1).is_err());
    }

    #[test]
    fn cron_occurrence_handles_long_downtime() {
        let trigger = cron("* * * * *", "UTC");
        let start = utc(2026, 1, 1, 0, 0, 0);
        let now = utc(2026, 1, 2, 0, 0, 30);
        assert_eq!(
            trigger.occurrence(start, now).unwrap(),
            (utc(2026, 1, 2, 0, 0, 0), Some(utc(2026, 1, 2, 0, 1, 0)))
        );
    }

    #[test]
    fn cron_handles_dst_gaps_and_folds_without_returning_past_times() {
        let fold = cron("30 1 * * *", "America/New_York");
        let now = utc(2026, 11, 1, 6, 15, 0);
        let next = fold.first(now).unwrap();
        assert_eq!(next, utc(2026, 11, 2, 6, 30, 0));
        assert!(next > now);

        let every_minute = cron("* * * * *", "America/New_York");
        let next = every_minute.first(now).unwrap();
        assert_eq!(next, utc(2026, 11, 1, 7, 0, 0));
        assert!(next > now);

        let gap = cron("30 2 * * *", "America/New_York");
        let now = utc(2026, 3, 8, 6, 0, 0);
        assert_eq!(gap.first(now).unwrap(), utc(2026, 3, 8, 7, 0, 0));
    }

    #[test]
    fn cron_occurrence_uses_scheduled_instant_across_dst_fold() {
        let trigger = cron("30 1 * * *", "America/New_York");
        let scheduled = utc(2026, 11, 1, 5, 30, 0);
        let now = utc(2026, 11, 1, 6, 45, 0);
        assert_eq!(
            trigger.occurrence(scheduled, now).unwrap(),
            (scheduled, Some(utc(2026, 11, 2, 6, 30, 0)))
        );
    }

    #[test]
    fn cron_accepts_rare_but_valid_calendar_expression() {
        let trigger = cron("0 0 * 2 5#5", "UTC");
        let now = utc(2026, 1, 1, 0, 0, 0);
        assert_eq!(trigger.first(now).unwrap(), utc(2036, 2, 29, 0, 0, 0));
    }

    #[test]
    fn cron_rejects_invalid_expression_and_timezone() {
        let now = utc(2026, 1, 15, 0, 0, 0);
        for (expression, timezone) in [
            ("", "UTC"),
            ("0 9 * *", "UTC"),
            ("0 0 9 * * *", "UTC"),
            ("@daily", "UTC"),
            ("0 0 31 2 *", "UTC"),
            ("0 0 * * ,", "UTC"),
            ("0 , * * *", "UTC"),
            ("0 9 * * *", ""),
            ("0 9 * * *", "Not/AZone"),
            ("0 9 * * *", "UTC "),
            ("0 9 * * * 非", "UTC"),
        ] {
            let trigger = cron(expression, timezone);
            assert!(trigger.first(now).is_err(), "{expression} {timezone}");
            assert!(
                trigger.occurrence(now, now + 60_000).is_err(),
                "{expression} {timezone}"
            );
        }
    }

    #[test]
    fn trigger_rejects_out_of_range_clock() {
        let trigger = cron("0 9 * * *", "UTC");
        assert!(trigger.first(i64::MAX).is_err());
        assert!(trigger.first(i64::MIN).is_err());
        assert!(trigger.occurrence(i64::MIN, 0).is_err());
    }
}
