//! The schedules of jobs (`jobs.<name>.schedule` in `app.yaml`): five cron fields in UTC.
//!
//! `minute hour day-of-month month day-of-week`; each field is a list (`,`) of `*`, `n`, `a-b`,
//! `*/step` or `a-b/step`. The day of the week is 0 to 7 (0 and 7 are Sunday). As in Vixie cron,
//! when both day fields are restricted (neither starts with `*`), a day matches when either one
//! does. There are no names (`MON`), no `@daily` and no seconds: the schema refuses them.

use time::{Date, Duration, OffsetDateTime, Time};

/// How far back [`Cron::last_due`] looks at most.
const LOOK_BACK_DAYS: i64 = 32;
/// The length of the calendar's cycle that [`Cron::parse`] searches for a first due day: 8 years
/// hold a 29 February also around a year like 2100.
const EVER_DAYS: i64 = 8 * 366 + 1;

/// A parsed schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    /// The minutes of a day that match, ascending (never empty).
    minutes: Vec<u16>,
    days: u32,
    months: u16,
    weekdays: u8,
    /// Neither day field starts with `*`: a day matches when either one does.
    either_day: bool,
}

/// Why a schedule is not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CronError {
    /// Not five fields.
    Fields,
    /// A field that is not a list of numbers, ranges and steps within its bounds.
    Field(&'static str),
    /// No day of the calendar matches (`0 0 31 2 *`).
    Never,
}

impl std::fmt::Display for CronError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CronError::Fields => f.write_str("a schedule has five fields"),
            CronError::Field(name) => write!(f, "the {name} field of the schedule is not valid"),
            CronError::Never => f.write_str("the schedule is never due"),
        }
    }
}

/// The numbers of one field as bits.
fn field(s: &str, name: &'static str, min: u32, max: u32) -> Result<u64, CronError> {
    let bad = CronError::Field(name);
    let number = |v: &str| -> Result<u32, CronError> {
        if v.is_empty() || v.len() > 3 || !v.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad);
        }
        v.parse::<u32>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or(bad)
    };
    let mut bits = 0u64;
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            None => (part, None),
            Some((r, st)) => {
                let ok = !st.is_empty() && st.len() <= 3 && st.bytes().all(|b| b.is_ascii_digit());
                let st: usize = if ok { st.parse().map_err(|_| bad)? } else { 0 };
                if st == 0 {
                    return Err(bad);
                }
                (r, Some(st))
            }
        };
        let (from, to) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let n = number(range)?;
            // `5/10` is not a form of the schedule: the start of a step is a range or `*`.
            if step.is_some() {
                return Err(bad);
            }
            (n, n)
        };
        if from > to {
            return Err(bad);
        }
        for n in (from..=to).step_by(step.unwrap_or(1)) {
            bits |= 1 << n;
        }
    }
    Ok(bits)
}

impl Cron {
    pub fn parse(s: &str) -> Result<Self, CronError> {
        let f: Vec<&str> = s.split(' ').collect();
        let [minute, hour, day, month, weekday] = f[..] else {
            return Err(CronError::Fields);
        };
        let minute = field(minute, "minute", 0, 59)?;
        let hour = field(hour, "hour", 0, 23)?;
        let days = field(day, "day of month", 1, 31)?;
        let months = field(month, "month", 1, 12)?;
        let mut weekdays = field(weekday, "day of week", 0, 7)?;
        if weekdays & (1 << 7) != 0 {
            weekdays |= 1;
        }
        let minutes = (0..24u16 * 60)
            .filter(|m| hour & (1 << (m / 60)) != 0 && minute & (1 << (m % 60)) != 0)
            .collect();
        let cron = Self {
            minutes,
            days: days as u32,
            months: months as u16,
            weekdays: (weekdays & 0x7f) as u8,
            either_day: !day.starts_with('*') && !weekday.starts_with('*'),
        };
        let start = Date::from_ordinal_date(2096, 1).expect("a date");
        if !(0..EVER_DAYS).any(|d| cron.day_matches(start + Duration::days(d))) {
            return Err(CronError::Never);
        }
        Ok(cron)
    }

    fn day_matches(&self, d: Date) -> bool {
        let day = self.days & (1 << d.day()) != 0;
        let weekday = self.weekdays & (1 << d.weekday().number_days_from_sunday()) != 0;
        self.months & (1 << u8::from(d.month())) != 0
            && if self.either_day {
                day || weekday
            } else {
                day && weekday
            }
    }

    /// The newest due time in `(after, now]`, at most [`LOOK_BACK_DAYS`] back.
    pub fn last_due(&self, after: OffsetDateTime, now: OffsetDateTime) -> Option<OffsetDateTime> {
        let now = now.to_offset(time::UtcOffset::UTC);
        let today = now.date();
        let minute_now = u16::from(now.hour()) * 60 + u16::from(now.minute());
        for back in 0..=LOOK_BACK_DAYS {
            let day = today.checked_sub(Duration::days(back))?;
            let start = day.with_time(Time::MIDNIGHT).assume_utc();
            if start + Duration::days(1) <= after {
                return None;
            }
            if !self.day_matches(day) {
                continue;
            }
            let last = if back == 0 { minute_now } else { u16::MAX };
            if let Some(m) = self.minutes.iter().rev().find(|m| **m <= last) {
                let due = start + Duration::minutes(i64::from(*m));
                return (due > after).then_some(due);
            }
        }
        None
    }

    /// The first due time after `t`.
    pub fn next_after(&self, t: OffsetDateTime) -> Option<OffsetDateTime> {
        let t = t.to_offset(time::UtcOffset::UTC);
        let mut day = t.date();
        for _ in 0..EVER_DAYS {
            if self.day_matches(day) {
                let start = day.with_time(Time::MIDNIGHT).assume_utc();
                let mut dues = self
                    .minutes
                    .iter()
                    .map(|m| start + Duration::minutes(i64::from(*m)));
                if let Some(due) = dues.find(|d| *d > t) {
                    return Some(due);
                }
            }
            day = day.next_day()?;
        }
        None
    }

    /// The shortest time between two due times of the schedule, in minutes, as if every day
    /// matched.
    pub fn shortest_gap_minutes(&self) -> u16 {
        let wrap = 24 * 60 - self.minutes[self.minutes.len() - 1] + self.minutes[0];
        self.minutes
            .windows(2)
            .map(|w| w[1] - w[0])
            .chain([wrap])
            .min()
            .unwrap_or(24 * 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn due(s: &str, after: OffsetDateTime, now: OffsetDateTime) -> Option<OffsetDateTime> {
        Cron::parse(s).unwrap().last_due(after, now)
    }

    #[test]
    fn the_newest_due_time_after_the_last_one() {
        let long_ago = datetime!(2026-01-01 0:00 UTC);
        let now = datetime!(2026-12-22 10:07:31 UTC); // a Tuesday
        for (s, want) in [
            ("*/5 * * * *", Some(datetime!(2026-12-22 10:05 UTC))),
            ("7 10 * * *", Some(datetime!(2026-12-22 10:07 UTC))),
            ("8 10 * * *", Some(datetime!(2026-12-21 10:08 UTC))),
            ("0 3 * * *", Some(datetime!(2026-12-22 3:00 UTC))),
            ("0 0 1 * *", Some(datetime!(2026-12-01 0:00 UTC))),
            ("30 6 * * 0", Some(datetime!(2026-12-20 6:30 UTC))),
            ("30 6 * * 7", Some(datetime!(2026-12-20 6:30 UTC))),
            ("15,45 8-9 * * 1-5", Some(datetime!(2026-12-22 9:45 UTC))),
            ("0 0-20/10 * * *", Some(datetime!(2026-12-22 10:00 UTC))),
            // Both day fields restricted: either one.
            ("0 0 21 * 5", Some(datetime!(2026-12-21 0:00 UTC))),
            // One starts with `*`: both.
            ("0 0 */2 * 1", Some(datetime!(2026-12-21 0:00 UTC))),
            // Due less often than the look back.
            ("0 0 1 6 *", None),
        ] {
            assert_eq!(due(s, long_ago, now), want, "{s}");
        }
        // Exactly at the due time, and never the same one twice.
        let at = datetime!(2026-12-22 3:00 UTC);
        assert_eq!(due("0 3 * * *", at - Duration::seconds(1), at), Some(at));
        assert_eq!(due("0 3 * * *", at, now), None);
        assert_eq!(
            due("0 3 * * *", at, at + Duration::hours(24)),
            Some(at + Duration::hours(24))
        );
        // Another offset of the same moment.
        let shifted = now.to_offset(time::macros::offset!(+2));
        assert_eq!(
            due("0 10 * * *", long_ago, shifted),
            Some(datetime!(2026-12-22 10:00 UTC))
        );
    }

    #[test]
    fn the_next_due_time() {
        let now = datetime!(2026-12-22 10:07:31 UTC);
        for (s, want) in [
            ("*/5 * * * *", datetime!(2026-12-22 10:10 UTC)),
            ("7 10 * * *", datetime!(2026-12-23 10:07 UTC)),
            ("0 0 1 * *", datetime!(2027-01-01 0:00 UTC)),
            ("0 0 29 2 *", datetime!(2028-02-29 0:00 UTC)),
        ] {
            let c = Cron::parse(s).unwrap();
            assert_eq!(c.next_after(now), Some(want), "{s}");
            assert_eq!(c.last_due(now, want), Some(want), "{s}");
            assert!(c.next_after(want).unwrap() > want, "{s}");
        }
    }

    #[test]
    fn schedules_that_are_not_valid() {
        for s in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "1/5 * * * *",
            "1,, * * * *",
            "-1 * * * *",
            "+1 * * * *",
            "a * * * *",
            "* * * * MON",
            "1--2 * * * *",
            "*/ * * * *",
            "** * * * *",
            "9999999999999 * * * *",
            "*  * * * *",
        ] {
            assert!(Cron::parse(s).is_err(), "{s}");
        }
        assert_eq!(Cron::parse("0 0 31 2 *"), Err(CronError::Never));
        assert_eq!(Cron::parse("0 0 30 2 *"), Err(CronError::Never));
        assert!(Cron::parse("0 0 29 2 *").is_ok());
    }

    #[test]
    fn the_shortest_gap() {
        for (s, want) in [
            ("* * * * *", 1),
            ("*/5 * * * *", 5),
            ("*/7 * * * *", 4), // 56 to 0
            ("0 3 * * *", 1440),
            ("0,2 3 * * *", 2),
            ("59 23 * * *", 1440),
            ("0,59 0,23 * * *", 1), // 23:59 to 0:00
        ] {
            assert_eq!(Cron::parse(s).unwrap().shortest_gap_minutes(), want, "{s}");
        }
    }
}
