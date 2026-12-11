use crate::CronError;
use jiff::{
    Timestamp, Zoned,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};

/// A five-field civil-time schedule, with Sunday numbered 0 or 7.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CronExpr {
    source: String,
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

impl CronExpr {
    /// # Errors
    /// The expression is not a supported five-field calendar schedule.
    pub fn parse(expr: &str) -> Result<Self, CronError> {
        let mut fields = expr.split_ascii_whitespace();
        let parts = std::array::from_fn::<_, 5, _>(|_| fields.next());
        if let [Some(minute), Some(hour), Some(day), Some(month), Some(weekday)] = parts
            && fields.next().is_none()
            && let (Some(minute), Some(hour), Some(day), Some(month), Some(weekday)) = (
                Field::parse(minute, 0, 59, &[]),
                Field::parse(hour, 0, 23, &[]),
                Field::parse(day, 1, 31, &[]),
                Field::parse(
                    month,
                    1,
                    12,
                    &[
                        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
                    ],
                ),
                Field::parse(weekday, 0, 7, &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]),
            )
        {
            return Ok(Self {
                source: expr.into(),
                minute,
                hour,
                day,
                month,
                weekday,
            });
        }
        Err(CronError::BadExpr("Use five valid cron fields.".into()))
    }

    /// Return the first existing civil match strictly after `at`.
    #[must_use]
    pub fn next_after(&self, at: Zoned) -> Option<Zoned> {
        let civil = at.datetime();
        let zone = at.time_zone().clone();
        let after = Timestamp::from(at);
        let mut date = civil.date();
        // The Gregorian calendar repeats after 400 years. This also bounds
        // the search for an expression such as February 30.
        for _ in 0..=146_097 {
            if self.matches_date(date)
                && let Some(next) = self.next_on(date, &zone, civil, after)
            {
                return Some(next);
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    fn matches_date(&self, date: Date) -> bool {
        let weekday = date.weekday().to_sunday_zero_offset();
        let weekday_matches = self.weekday.contains(weekday) || (weekday == 0 && self.weekday.contains(7));
        let day_matches = self.day.contains(date.day());
        let day = if self.day.wildcard || self.weekday.wildcard {
            day_matches && weekday_matches
        } else {
            day_matches || weekday_matches
        };
        self.month.contains(date.month()) && day
    }

    fn next_on(&self, date: Date, zone: &TimeZone, civil: DateTime, after: Timestamp) -> Option<Zoned> {
        for hour in (0..=23).filter(|&hour| self.hour.contains(hour)) {
            for minute in (0..=59).filter(|&minute| self.minute.contains(minute)) {
                let matching = date.at(hour, minute, 0, 0);
                if matching <= civil {
                    continue;
                }
                // Use the first instant in a fold. The round trip excludes
                // gaps, where the resolved instant has a different civil time.
                if let Ok(candidate) = zone.to_ambiguous_zoned(matching).earlier()
                    && candidate.datetime() == matching
                    && candidate.timestamp() > after
                {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

impl TryFrom<String> for CronExpr {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).map_err(|_| "invalid cron expression")
    }
}

impl From<CronExpr> for String {
    fn from(expr: CronExpr) -> Self {
        expr.source
    }
}

#[derive(Clone, Copy, Debug)]
struct Field {
    bits: u64,
    wildcard: bool,
}

impl Field {
    fn contains(self, value: i8) -> bool {
        self.bits & (1 << value) != 0
    }

    fn parse(text: &str, low: i8, high: i8, names: &[&str]) -> Option<Self> {
        let number = |value: &str| {
            let index = value.parse::<i8>().ok().or_else(|| {
                let index = names.iter().position(|name| name.eq_ignore_ascii_case(value))?;
                Some(low + i8::try_from(index).ok()?)
            })?;
            (low..=high).contains(&index).then_some(index)
        };
        let mut bits = 0;
        for part in text.split(',') {
            let (range, step) = if let Some((range, step)) = part.split_once('/') {
                (range, step.parse::<u8>().ok().filter(|&step| step != 0)?)
            } else {
                (part, 1)
            };
            let (start, end) = if range == "*" {
                (low, high)
            } else if let Some((start, end)) = range.split_once('-') {
                (number(start)?, number(end)?)
            } else {
                let start = number(range)?;
                (start, if part.contains('/') { high } else { start })
            };
            if start > end {
                return None;
            }
            for value in (start..=end).step_by(usize::from(step)) {
                bits |= 1 << value;
            }
        }
        Some(Self {
            bits,
            wildcard: text.starts_with('*'),
        })
    }
}
