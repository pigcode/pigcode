//! Zero-dependency 5-field cron, interval, and RFC3339 one-shot schedule parser and next-fire
//! calculator for Host-side Bot Routines.

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Timelike, Utc};
use pigcode_protocol::BotRoutineTriggerKind;

use super::BotError;

/// Minimum firing interval (15 minutes) enforced for Bot-created Routines.
pub const MIN_BOT_ROUTINE_INTERVAL_SECS: u64 = 900;

/// Minimum firing interval (1 minute) enforced for Owner-created Routines to prevent busy-loops.
pub const MIN_OWNER_ROUTINE_INTERVAL_SECS: u64 = 60;

/// Maximum interval (366 days) permitted for `Interval` Routines.
pub const MAX_ROUTINE_INTERVAL_SECS: u64 = 366 * 86_400;

/// Maximum number of concurrently enabled Routines allowed per Bot.
pub const MAX_ENABLED_ROUTINES_PER_BOT: u32 = 20;

/// Maximum year span searched by [`CronExpr::next_after_in_offset`] (covers 4-year leap cycles
/// and century non-leap skips such as 2096 -> 2104).
const MAX_CRON_SEARCH_YEARS: i32 = 8;

/// Deterministic UTC anchor (`2026-01-01T00:00:00Z`) used by [`CronExpr::is_satisfiable`] so
/// validation never depends on wall-clock time.
const VALIDATION_EPOCH_SECS: i64 = 1_767_225_600;

/// Parsed standard 5-field Vixie cron expression (`minute hour dom month dow`).
///
/// Field ranges:
/// - `minute`: `0..=59`
/// - `hour`: `0..=23`
/// - `dom` (day of month): `1..=31`
/// - `month`: `1..=12`
/// - `dow` (day of week): `0..=7` where both `0` and `7` denote Sunday
///
/// When both `dom` and `dow` are restricted (neither is literal `*`), Vixie cron OR semantics
/// apply: a day matches if either `dom` or `dow` matches. When only one is restricted, only that
/// field must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_restricted: bool,
    dow_restricted: bool,
}

impl CronExpr {
    /// Parses a 5-field ASCII cron specification (`*`, `*/step`, `a`, `a-b`, `a-b/step`, and
    /// comma-separated lists).
    pub fn parse(spec: &str) -> Result<Self, BotError> {
        if !spec.is_ascii() {
            return Err(BotError::InvalidInput(
                "cron expression must contain only ASCII characters".to_owned(),
            ));
        }
        if spec.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return Err(BotError::InvalidInput(
                "cron expression must not contain control characters or newlines".to_owned(),
            ));
        }

        let fields: Vec<&str> = spec.split_ascii_whitespace().collect();
        if fields.len() != 5 {
            return Err(BotError::InvalidInput(format!(
                "cron expression must have exactly 5 fields (minute hour dom month dow), got {}",
                fields.len()
            )));
        }

        let minutes = parse_field_mask(fields[0], 0, 59, false, "minute")?;
        let hours_raw = parse_field_mask(fields[1], 0, 23, false, "hour")?;
        let dom_raw = parse_field_mask(fields[2], 1, 31, false, "day-of-month")?;
        let months_raw = parse_field_mask(fields[3], 1, 12, false, "month")?;
        let dow_raw = parse_field_mask(fields[4], 0, 7, true, "day-of-week")?;

        let hours = u32::try_from(hours_raw).map_err(|_| {
            BotError::InvalidInput("internal hour bitmask overflow in cron parser".to_owned())
        })?;
        let dom = u32::try_from(dom_raw).map_err(|_| {
            BotError::InvalidInput(
                "internal day-of-month bitmask overflow in cron parser".to_owned(),
            )
        })?;
        let months = u16::try_from(months_raw).map_err(|_| {
            BotError::InvalidInput("internal month bitmask overflow in cron parser".to_owned())
        })?;
        let dow = u8::try_from(dow_raw).map_err(|_| {
            BotError::InvalidInput(
                "internal day-of-week bitmask overflow in cron parser".to_owned(),
            )
        })?;

        Ok(Self {
            minutes,
            hours,
            dom,
            months,
            dow,
            dom_restricted: fields[2] != "*",
            dow_restricted: fields[4] != "*",
        })
    }

    /// Computes the next UTC firing instant strictly after `after` (evaluated in UTC).
    #[must_use]
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let utc = FixedOffset::east_opt(0)?;
        self.next_after_in_offset(after, utc)
    }

    /// Computes the next UTC firing instant strictly after `after`, evaluating cron fields in
    /// `offset` and converting the resulting local wall-clock instant back to UTC.
    #[must_use]
    pub fn next_after_in_offset(
        &self,
        after: DateTime<Utc>,
        offset: FixedOffset,
    ) -> Option<DateTime<Utc>> {
        let offset_delta = Duration::seconds(i64::from(offset.local_minus_utc()));
        let local = after.naive_utc().checked_add_signed(offset_delta)?;
        let start = local
            .with_second(0)?
            .with_nanosecond(0)?
            .checked_add_signed(Duration::minutes(1))?;

        let max_year = start.year().checked_add(MAX_CRON_SEARCH_YEARS)?;
        let mut year = start.year();
        let mut month = start.month();
        let mut day = start.day();
        let mut hour = start.hour();
        let mut minute = start.minute();

        while year <= max_year {
            // 1. Month (1..=12)
            match next_bit_u64(u64::from(self.months), month, 12) {
                Some(m) if m == month => {}
                Some(m) => {
                    month = m;
                    day = 1;
                    hour = 0;
                    minute = 0;
                    continue;
                }
                None => {
                    year = year.checked_add(1)?;
                    month = next_bit_u64(u64::from(self.months), 1, 12)?;
                    day = 1;
                    hour = 0;
                    minute = 0;
                    continue;
                }
            }

            // 2. Day (1..=days_in_month), honoring Vixie dom/dow semantics
            let dim = days_in_month(year, month);
            if day > dim {
                month += 1;
                if month > 12 {
                    year = year.checked_add(1)?;
                    month = 1;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }
            let date = NaiveDate::from_ymd_opt(year, month, day)?;
            let weekday_sun0 = u8::try_from(date.weekday().num_days_from_sunday()).ok()?;
            if !self.matches_day(day, weekday_sun0) {
                day += 1;
                hour = 0;
                minute = 0;
                continue;
            }

            // 3. Hour (0..=23)
            match next_bit_u64(u64::from(self.hours), hour, 23) {
                Some(h) if h == hour => {}
                Some(h) => {
                    hour = h;
                    minute = 0;
                    continue;
                }
                None => {
                    day += 1;
                    hour = 0;
                    minute = 0;
                    continue;
                }
            }

            // 4. Minute (0..=59)
            match next_bit_u64(self.minutes, minute, 59) {
                Some(m) if m == minute => {}
                Some(m) => {
                    minute = m;
                }
                None => {
                    hour += 1;
                    minute = 0;
                    if hour > 23 {
                        day += 1;
                        hour = 0;
                    }
                    continue;
                }
            }

            let naive = date.and_hms_opt(hour, minute, 0)?;
            let utc_naive = naive.checked_sub_signed(offset_delta)?;
            return Some(Utc.from_utc_datetime(&utc_naive));
        }

        None
    }

    /// Returns `true` iff this cron expression matches at least one valid Gregorian calendar date.
    #[must_use]
    pub fn is_satisfiable(&self) -> bool {
        DateTime::from_timestamp(VALIDATION_EPOCH_SECS, 0)
            .and_then(|anchor| self.next_after(anchor))
            .is_some()
    }

    /// Computes the exact analytic minimum interval (in seconds) between any two consecutive
    /// firings across the full Gregorian calendar (all 14 year layouts and consecutive leap/non-leap
    /// transitions).
    ///
    /// Returns `None` if the cron expression never matches any valid calendar date (for example
    /// `0 0 31 2 *`).
    #[must_use]
    pub fn min_gap_secs(&self) -> Option<u64> {
        if !self.is_satisfiable() {
            return None;
        }

        let min_minute = u64::from(self.minutes.trailing_zeros());
        let max_minute = u64::from(63 - self.minutes.leading_zeros());
        let mut best_mins: Option<u64> = None;

        // 1. Intra-hour gaps between adjacent set minutes
        let mut prev_min: Option<u64> = None;
        for m in 0..60u32 {
            if (self.minutes & (1u64 << m)) != 0 {
                let m64 = u64::from(m);
                if let Some(prev) = prev_min {
                    let gap = m64 - prev;
                    best_mins = Some(best_mins.map_or(gap, |cur| cur.min(gap)));
                }
                prev_min = Some(m64);
            }
        }

        // 2. Intra-day gaps between adjacent set hours (including consecutive hours h -> h+1)
        let hours_mask = u64::from(self.hours);
        let min_hour = u64::from(hours_mask.trailing_zeros());
        let max_hour = u64::from(63 - hours_mask.leading_zeros());
        let mut prev_hour: Option<u64> = None;
        for h in 0..24u32 {
            if (self.hours & (1u32 << h)) != 0 {
                let h64 = u64::from(h);
                if let Some(prev) = prev_hour {
                    let gap = (h64 - prev) * 60 + min_minute - max_minute;
                    best_mins = Some(best_mins.map_or(gap, |cur| cur.min(gap)));
                }
                prev_hour = Some(h64);
            }
        }

        // 3. Cross-day gap across all real Gregorian consecutive-year transitions
        let min_day_gap = self.min_matching_day_gap_days();
        let cross_day_mins =
            min_day_gap * 24 * 60 + (min_hour * 60 + min_minute) - (max_hour * 60 + max_minute);
        best_mins = Some(best_mins.map_or(cross_day_mins, |cur| cur.min(cross_day_mins)));

        best_mins.map(|mins| mins * 60)
    }

    /// Computes the exact minimum gap in seconds between consecutive firings (backed by the exact
    /// analytic calculation in [`Self::min_gap_secs`]).
    #[must_use]
    pub fn min_gap_secs_sample(&self, _start: DateTime<Utc>) -> Option<u64> {
        self.min_gap_secs()
    }

    fn min_matching_day_gap_days(&self) -> u64 {
        // Real Gregorian consecutive-year leap pairs (two adjacent years are never both leap).
        const YEAR_PAIRS: [(bool, bool); 3] = [(false, false), (false, true), (true, false)];
        let mut best_days: Option<u64> = None;

        for (leap_a, leap_b) in YEAR_PAIRS {
            for jan1_wd in 0..7u8 {
                let mut wd = jan1_wd;
                let mut day_index: u64 = 0;
                let mut prev_match: Option<u64> = None;

                for is_leap in [leap_a, leap_b] {
                    for month in 1..=12u32 {
                        let dim = days_in_month_leap(is_leap, month);
                        if (self.months & (1u16 << month)) == 0 {
                            wd = u8::try_from((u32::from(wd) + dim) % 7).unwrap_or(0);
                            day_index += u64::from(dim);
                            continue;
                        }
                        for day in 1..=dim {
                            if self.matches_day(day, wd) {
                                if let Some(prev) = prev_match {
                                    let gap = day_index - prev;
                                    best_days = Some(best_days.map_or(gap, |cur| cur.min(gap)));
                                    if best_days == Some(1) {
                                        return 1;
                                    }
                                }
                                prev_match = Some(day_index);
                            }
                            wd = (wd + 1) % 7;
                            day_index += 1;
                        }
                    }
                }
            }
        }

        // Only reachable when a satisfiable cron fires strictly on Feb 29 (4-year leap cycle).
        best_days.unwrap_or(4 * 365 + 1)
    }

    const fn matches_day(&self, day: u32, weekday_sun0: u8) -> bool {
        let dom_match = (self.dom & (1u32 << day)) != 0;
        let dow_match = (self.dow & (1u8 << weekday_sun0)) != 0;
        match (self.dom_restricted, self.dow_restricted) {
            (true, true) => dom_match || dow_match,
            (true, false) => dom_match,
            (false, true) => dow_match,
            (false, false) => true,
        }
    }
}

/// Parses a timezone specifier into a [`FixedOffset`] without external timezone database crates.
///
/// Accepts:
/// - `"UTC"`, `"Z"`, `"GMT"`, `"Etc/UTC"`, `"Etc/GMT"`
/// - Explicit RFC3339-style offsets `±HH:MM` (e.g. `"+08:00"`, `"-05:00"`, `"+05:30"`)
/// - Common non-DST developer IANA names (`"Asia/Shanghai"`, `"Asia/Tokyo"`, `"Asia/Singapore"`,
///   `"Asia/Hong_Kong"`, `"Asia/Taipei"`, `"Asia/Seoul"`)
pub fn parse_timezone_offset(tz: &str) -> Result<FixedOffset, BotError> {
    let trimmed = tz.trim();
    if trimmed.is_empty() {
        return Err(BotError::InvalidInput(
            "timezone must not be empty".to_owned(),
        ));
    }

    let named_offset_secs = match trimmed {
        "UTC" | "Z" | "GMT" | "Etc/UTC" | "Etc/GMT" => Some(0),
        "Asia/Shanghai" | "Asia/Singapore" | "Asia/Hong_Kong" | "Asia/Taipei" => Some(8 * 3600),
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 3600),
        _ => None,
    };
    if let Some(secs) = named_offset_secs {
        return FixedOffset::east_opt(secs).ok_or_else(|| {
            BotError::InvalidInput(format!("invalid timezone offset for `{trimmed}`"))
        });
    }

    parse_rfc3339_offset(trimmed).ok_or_else(|| {
        BotError::InvalidInput(format!(
            "unsupported or invalid timezone `{trimmed}` (expected UTC, ±HH:MM, or a supported fixed-offset IANA zone)"
        ))
    })
}

/// Computes the next UTC firing time strictly after `after` for any [`BotRoutineTriggerKind`].
pub fn compute_next_run(
    trigger_kind: BotRoutineTriggerKind,
    schedule_spec: Option<&str>,
    timezone: &str,
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, BotError> {
    match trigger_kind {
        BotRoutineTriggerKind::Cron => {
            let spec = require_schedule_spec(schedule_spec, "cron")?;
            let expr = CronExpr::parse(spec)?;
            let offset = parse_timezone_offset(timezone)?;
            Ok(expr.next_after_in_offset(after, offset))
        }
        BotRoutineTriggerKind::Interval => {
            let secs = parse_interval_secs(schedule_spec)?;
            let secs_i64 = i64::try_from(secs).map_err(|_| {
                BotError::InvalidInput(format!("interval `{secs}` exceeds timestamp range"))
            })?;
            let next = after
                .checked_add_signed(Duration::seconds(secs_i64))
                .ok_or_else(|| {
                    BotError::InvalidInput(
                        "interval schedule overflows UTC timestamp bounds".to_owned(),
                    )
                })?;
            Ok(Some(next))
        }
        BotRoutineTriggerKind::Once => {
            let at = parse_once_timestamp(schedule_spec)?;
            Ok((at > after).then_some(at))
        }
        BotRoutineTriggerKind::Event => Ok(None),
    }
}

/// Validates timezone, schedule syntax, calendar satisfiability, and minimum interval floors
/// (enforcing [`MIN_BOT_ROUTINE_INTERVAL_SECS`] for Bot-created schedules and
/// [`MIN_OWNER_ROUTINE_INTERVAL_SECS`] for Owner-created interval schedules).
pub fn validate_routine_schedule(
    trigger_kind: BotRoutineTriggerKind,
    schedule_spec: Option<&str>,
    timezone: &str,
    created_by_bot: bool,
) -> Result<(), BotError> {
    let _ = parse_timezone_offset(timezone)?;

    match trigger_kind {
        BotRoutineTriggerKind::Cron => {
            let spec = require_schedule_spec(schedule_spec, "cron")?;
            let expr = CronExpr::parse(spec)?;
            if !created_by_bot {
                if !expr.is_satisfiable() {
                    return Err(BotError::InvalidInput(format!(
                        "cron expression `{spec}` does not match any valid calendar date"
                    )));
                }
                return Ok(());
            }
            let min_gap = expr.min_gap_secs().ok_or_else(|| {
                BotError::InvalidInput(format!(
                    "cron expression `{spec}` does not match any valid calendar date"
                ))
            })?;
            if min_gap < MIN_BOT_ROUTINE_INTERVAL_SECS {
                return Err(BotError::InvalidInput(format!(
                    "bot-created cron routine fires every {min_gap}s, below minimum {MIN_BOT_ROUTINE_INTERVAL_SECS}s (15 minutes)"
                )));
            }
            Ok(())
        }
        BotRoutineTriggerKind::Interval => {
            let secs = parse_interval_secs(schedule_spec)?;
            let min_secs = if created_by_bot {
                MIN_BOT_ROUTINE_INTERVAL_SECS
            } else {
                MIN_OWNER_ROUTINE_INTERVAL_SECS
            };
            if secs < min_secs {
                let actor = if created_by_bot { "bot" } else { "owner" };
                return Err(BotError::InvalidInput(format!(
                    "{actor}-created interval routine ({secs}s) is below minimum {min_secs}s"
                )));
            }
            Ok(())
        }
        BotRoutineTriggerKind::Once => {
            let _ = parse_once_timestamp(schedule_spec)?;
            Ok(())
        }
        BotRoutineTriggerKind::Event => Ok(()),
    }
}

fn require_schedule_spec<'a>(
    schedule_spec: Option<&'a str>,
    kind_label: &'static str,
) -> Result<&'a str, BotError> {
    let raw = schedule_spec.ok_or_else(|| {
        BotError::InvalidInput(format!("{kind_label} routine requires a schedule_spec"))
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotError::InvalidInput(format!(
            "{kind_label} routine schedule_spec must not be empty"
        )));
    }
    Ok(trimmed)
}

fn parse_interval_secs(schedule_spec: Option<&str>) -> Result<u64, BotError> {
    let raw = require_schedule_spec(schedule_spec, "interval")?;
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BotError::InvalidInput(format!(
            "interval schedule_spec `{raw}` must be an unsigned integer number of seconds"
        )));
    }
    let secs = raw.parse::<u64>().map_err(|_| {
        BotError::InvalidInput(format!(
            "interval schedule_spec `{raw}` is out of u64 range"
        ))
    })?;
    if !(1..=MAX_ROUTINE_INTERVAL_SECS).contains(&secs) {
        return Err(BotError::InvalidInput(format!(
            "interval schedule_spec `{secs}` must be between 1 and {MAX_ROUTINE_INTERVAL_SECS} seconds"
        )));
    }
    Ok(secs)
}

fn parse_once_timestamp(schedule_spec: Option<&str>) -> Result<DateTime<Utc>, BotError> {
    let raw = require_schedule_spec(schedule_spec, "once")?;
    let parsed = DateTime::parse_from_rfc3339(raw).map_err(|err| {
        BotError::InvalidInput(format!("invalid RFC3339 once schedule_spec `{raw}`: {err}"))
    })?;
    Ok(parsed.with_timezone(&Utc))
}

fn parse_rfc3339_offset(raw: &str) -> Option<FixedOffset> {
    let bytes = raw.as_bytes();
    if bytes.len() != 6 || bytes[3] != b':' {
        return None;
    }
    let sign = match bytes[0] {
        b'+' => 1_i32,
        b'-' => -1_i32,
        _ => return None,
    };
    if !bytes[1].is_ascii_digit()
        || !bytes[2].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
        || !bytes[5].is_ascii_digit()
    {
        return None;
    }
    let hours = i32::from((bytes[1] - b'0') * 10 + (bytes[2] - b'0'));
    let mins = i32::from((bytes[4] - b'0') * 10 + (bytes[5] - b'0'));
    if hours > 23 || mins > 59 {
        return None;
    }
    let total_secs = sign * (hours * 3600 + mins * 60);
    FixedOffset::east_opt(total_secs)
}

fn parse_field_mask(
    raw: &str,
    min: u32,
    max: u32,
    is_dow: bool,
    field_name: &'static str,
) -> Result<u64, BotError> {
    let mut mask = 0u64;

    for token in raw.split(',') {
        if token.is_empty() {
            return Err(BotError::InvalidInput(format!(
                "empty token in cron {field_name} field `{raw}`"
            )));
        }

        let mut slash_parts = token.split('/');
        let base = slash_parts.next().unwrap_or("");
        let step_str = slash_parts.next();
        if slash_parts.next().is_some() {
            return Err(BotError::InvalidInput(format!(
                "invalid step syntax `{token}` in cron {field_name} field"
            )));
        }

        let step = match step_str {
            None => None,
            Some(s) => Some(parse_cron_step(s, field_name)?),
        };

        if base == "*" {
            let effective_max = if is_dow { 6 } else { max };
            set_range_bits(&mut mask, min, effective_max, step.unwrap_or(1), is_dow);
        } else if base.contains('-') {
            let mut range_parts = base.split('-');
            let start_str = range_parts.next().unwrap_or("");
            let end_str = range_parts.next().unwrap_or("");
            if range_parts.next().is_some() {
                return Err(BotError::InvalidInput(format!(
                    "invalid range syntax `{token}` in cron {field_name} field"
                )));
            }
            let start = parse_cron_number(start_str, min, max, field_name)?;
            let end = parse_cron_number(end_str, min, max, field_name)?;
            if end < start {
                return Err(BotError::InvalidInput(format!(
                    "inverted range `{start}-{end}` in cron {field_name} field"
                )));
            }
            set_range_bits(&mut mask, start, end, step.unwrap_or(1), is_dow);
        } else {
            if step.is_some() {
                return Err(BotError::InvalidInput(format!(
                    "step modifier `{token}` requires '*' or 'start-end' range in cron {field_name} field"
                )));
            }
            let value = parse_cron_number(base, min, max, field_name)?;
            set_value_bit(&mut mask, value, is_dow);
        }
    }

    if mask == 0 {
        return Err(BotError::InvalidInput(format!(
            "cron {field_name} field `{raw}` matched no values"
        )));
    }

    Ok(mask)
}

fn parse_cron_step(raw: &str, field_name: &'static str) -> Result<u32, BotError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BotError::InvalidInput(format!(
            "invalid step `{raw}` in cron {field_name} field"
        )));
    }
    let step = raw.parse::<u32>().map_err(|_| {
        BotError::InvalidInput(format!(
            "step `{raw}` out of range in cron {field_name} field"
        ))
    })?;
    if step == 0 {
        return Err(BotError::InvalidInput(format!(
            "step must be >= 1 in cron {field_name} field"
        )));
    }
    Ok(step)
}

fn parse_cron_number(
    raw: &str,
    min: u32,
    max: u32,
    field_name: &'static str,
) -> Result<u32, BotError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BotError::InvalidInput(format!(
            "invalid number `{raw}` in cron {field_name} field"
        )));
    }
    let value = raw.parse::<u32>().map_err(|_| {
        BotError::InvalidInput(format!(
            "number `{raw}` out of range in cron {field_name} field"
        ))
    })?;
    if !(min..=max).contains(&value) {
        return Err(BotError::InvalidInput(format!(
            "value {value} out of allowed range {min}..={max} in cron {field_name} field"
        )));
    }
    Ok(value)
}

fn set_range_bits(mask: &mut u64, start: u32, end: u32, step: u32, is_dow: bool) {
    let mut value = start;
    while value <= end {
        set_value_bit(mask, value, is_dow);
        match value.checked_add(step) {
            Some(next) => value = next,
            None => break,
        }
    }
}

fn set_value_bit(mask: &mut u64, value: u32, is_dow: bool) {
    let normalized = if is_dow && value == 7 { 0 } else { value };
    *mask |= 1u64 << normalized;
}

const fn next_bit_u64(mask: u64, from: u32, max: u32) -> Option<u32> {
    if from > max || from >= 64 {
        return None;
    }
    let shifted = mask >> from;
    if shifted == 0 {
        return None;
    }
    let candidate = from + shifted.trailing_zeros();
    if candidate <= max {
        Some(candidate)
    } else {
        None
    }
}

const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i32, month: u32) -> u32 {
    days_in_month_leap(is_leap_year(year), month)
}

const fn days_in_month_leap(is_leap: bool, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid RFC3339 test timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn cron_basic_steps_ranges_lists_and_strictly_after() {
        let base = utc("2026-12-05T10:15:00Z");

        let next = compute_next_run(BotRoutineTriggerKind::Cron, Some("30 * * * *"), "UTC", base)
            .expect("cron 30 * * * *");
        assert_eq!(next, Some(utc("2026-12-05T10:30:00Z")));

        // Strictly after: exact match at 10:15:00 advances to 10:30:00 (not 10:15:00)
        let quarter = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("*/15 * * * *"),
            "UTC",
            base,
        )
        .expect("cron */15");
        assert_eq!(quarter, Some(utc("2026-12-05T10:30:00Z")));

        // Sub-minute offset rounds up to the next whole minute
        let sub_sec = utc("2026-12-05T10:14:59.500Z");
        let exact_next_min = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("15 * * * *"),
            "UTC",
            sub_sec,
        )
        .expect("sub-minute rounding");
        assert_eq!(exact_next_min, Some(utc("2026-12-05T10:15:00Z")));

        // Ranges 9-17 and ranges with steps 9-17/2
        let work_hours = CronExpr::parse("0 9-17 * * *").expect("parse range");
        assert_eq!(
            work_hours.next_after(utc("2026-12-05T17:00:00Z")),
            Some(utc("2026-12-06T09:00:00Z"))
        );
        let stepped_hours = CronExpr::parse("0 9-17/2 * * *").expect("parse range/step");
        assert_eq!(
            stepped_hours.next_after(utc("2026-12-05T09:00:00Z")),
            Some(utc("2026-12-05T11:00:00Z"))
        );

        // Lists 1,15
        let bi_monthly = CronExpr::parse("0 8 1,15 * *").expect("parse list");
        assert_eq!(
            bi_monthly.next_after(utc("2026-12-05T10:00:00Z")),
            Some(utc("2026-12-15T08:00:00Z"))
        );
        assert_eq!(
            bi_monthly.next_after(utc("2026-12-15T08:00:00Z")),
            Some(utc("2027-01-01T08:00:00Z"))
        );
    }

    #[test]
    fn cron_dow_sunday_zero_and_seven_and_vixie_dom_or_dow() {
        // 2026-12-05 is Saturday; 2026-12-06 is Sunday; 2026-12-07 is Monday; 2026-12-15 is Tuesday.
        let sat = utc("2026-12-05T10:00:00Z");

        let sun_zero = CronExpr::parse("0 9 * * 0").expect("dow 0");
        let sun_seven = CronExpr::parse("0 9 * * 7").expect("dow 7");
        assert_eq!(sun_zero, sun_seven);
        assert_eq!(sun_zero.next_after(sat), Some(utc("2026-12-06T09:00:00Z")));
        assert_eq!(sun_seven.next_after(sat), Some(utc("2026-12-06T09:00:00Z")));

        // Fri-Sun range using 5-7 normalizes 7 -> Sunday
        let fri_sun = CronExpr::parse("0 9 * * 5-7").expect("dow 5-7");
        assert_eq!(fri_sun.next_after(sat), Some(utc("2026-12-06T09:00:00Z")));

        // Vixie semantics: BOTH dom (15) and dow (1 = Monday) restricted -> matches EITHER
        let vixie = CronExpr::parse("0 9 15 * 1").expect("vixie OR");
        // From Saturday Dec 5 -> next Monday is Dec 7
        let first = vixie.next_after(sat).expect("first vixie match");
        assert_eq!(first, utc("2026-12-07T09:00:00Z"));
        // From Monday Dec 14 09:00 -> next match is Tuesday Dec 15 (dom match!)
        let second = vixie
            .next_after(utc("2026-12-14T09:00:00Z"))
            .expect("second vixie match");
        assert_eq!(second, utc("2026-12-15T09:00:00Z"));
        // Next after Dec 15 09:00 -> Monday Dec 21 (dow match!)
        let third = vixie.next_after(second).expect("third vixie match");
        assert_eq!(third, utc("2026-12-21T09:00:00Z"));
    }

    #[test]
    fn cron_leap_day_and_impossible_date() {
        let leap = CronExpr::parse("0 0 29 2 *").expect("leap day cron");
        assert_eq!(
            leap.next_after(utc("2026-12-05T10:15:00Z")),
            Some(utc("2028-02-29T00:00:00Z"))
        );
        assert_eq!(
            leap.next_after(utc("2028-02-29T00:00:00Z")),
            Some(utc("2032-02-29T00:00:00Z"))
        );
        // Century non-leap year skip (2096 -> 2104)
        assert_eq!(
            leap.next_after(utc("2096-02-29T00:00:00Z")),
            Some(utc("2104-02-29T00:00:00Z"))
        );

        // Feb 31 never occurs when dow is unrestricted
        let impossible = CronExpr::parse("0 0 31 2 *").expect("syntax valid");
        assert_eq!(impossible.next_after(utc("2026-01-01T00:00:00Z")), None);
        assert_eq!(
            impossible.min_gap_secs_sample(utc("2026-01-01T00:00:00Z")),
            None
        );
        assert!(
            validate_routine_schedule(
                BotRoutineTriggerKind::Cron,
                Some("0 0 31 2 *"),
                "UTC",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn cron_timezone_offsets_and_named_iana_zones() {
        assert_eq!(
            parse_timezone_offset("UTC").expect("UTC").local_minus_utc(),
            0
        );
        assert_eq!(parse_timezone_offset("Z").expect("Z").local_minus_utc(), 0);
        assert_eq!(
            parse_timezone_offset("GMT").expect("GMT").local_minus_utc(),
            0
        );
        assert_eq!(
            parse_timezone_offset("Etc/UTC")
                .expect("Etc/UTC")
                .local_minus_utc(),
            0
        );
        assert_eq!(
            parse_timezone_offset("+08:00")
                .expect("+08:00")
                .local_minus_utc(),
            8 * 3600
        );
        assert_eq!(
            parse_timezone_offset("-05:00")
                .expect("-05:00")
                .local_minus_utc(),
            -5 * 3600
        );
        assert_eq!(
            parse_timezone_offset("+05:30")
                .expect("+05:30")
                .local_minus_utc(),
            5 * 3600 + 30 * 60
        );
        for tz in [
            "Asia/Shanghai",
            "Asia/Singapore",
            "Asia/Hong_Kong",
            "Asia/Taipei",
        ] {
            assert_eq!(
                parse_timezone_offset(tz).expect(tz).local_minus_utc(),
                8 * 3600
            );
        }
        for tz in ["Asia/Tokyo", "Asia/Seoul"] {
            assert_eq!(
                parse_timezone_offset(tz).expect(tz).local_minus_utc(),
                9 * 3600
            );
        }

        // 09:00 Asia/Shanghai == 01:00 UTC
        let base = utc("2026-12-05T00:30:00Z"); // 08:30+08:00
        let next_shanghai = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("0 9 * * *"),
            "Asia/Shanghai",
            base,
        )
        .expect("Asia/Shanghai cron");
        assert_eq!(next_shanghai, Some(utc("2026-12-05T01:00:00Z")));

        let next_fixed = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("0 9 * * *"),
            "+08:00",
            base,
        )
        .expect("+08:00 cron");
        assert_eq!(next_fixed, next_shanghai);

        // Day rollover across UTC midnight in +08:00:
        // 2026-12-05T16:30:00Z == 2026-12-06T00:30:00+08:00 (Sunday in Shanghai!)
        let late_utc = utc("2026-12-05T16:30:00Z");
        let next_sun_shanghai = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("0 1 * * 0"),
            "Asia/Shanghai",
            late_utc,
        )
        .expect("Sunday 01:00 Shanghai");
        assert_eq!(next_sun_shanghai, Some(utc("2026-12-05T17:00:00Z")));

        // Negative fixed offset crossing UTC year boundary:
        // 2026-01-01T00:30:00Z == 2025-12-31T19:30:00-05:00
        let new_year_utc = utc("2026-01-01T00:30:00Z");
        let next_est = compute_next_run(
            BotRoutineTriggerKind::Cron,
            Some("0 20 31 12 *"),
            "-05:00",
            new_year_utc,
        )
        .expect("-05:00 New Year's Eve");
        assert_eq!(next_est, Some(utc("2026-01-01T01:00:00Z")));

        // Invalid timezones rejected cleanly
        for bad in [
            "",
            "   ",
            "Mars/Olympus",
            "America/New_York",
            "+24:00",
            "+08:60",
            "+8:00",
            "08:00",
            "+0800",
        ] {
            assert!(
                parse_timezone_offset(bad).is_err(),
                "expected invalid timezone `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn cron_rejects_invalid_syntax() {
        let invalid_specs = [
            "",
            "* * * *",
            "* * * * * *",
            "*/0 * * * *",
            "0-10/0 * * * *",
            "10-5 * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            ",1 * * * *",
            "1, * * * *",
            "1,,2 * * * *",
            "*/2/3 * * * *",
            "5/15 * * * *",
            "1-2-3 * * * *",
            "+5 * * * *",
            "-1 * * * *",
            "0 9 * * mon",
            "0 9 * * *\n",
            "０ 9 * * *",
        ];

        for spec in invalid_specs {
            assert!(
                CronExpr::parse(spec).is_err(),
                "expected invalid cron `{spec:?}` to fail parsing"
            );
        }
    }

    #[test]
    fn interval_once_event_and_bot_minimum_floor_validation() {
        let base = utc("2026-12-05T10:15:00Z");

        // Interval computation
        let next_iv = compute_next_run(BotRoutineTriggerKind::Interval, Some("900"), "UTC", base)
            .expect("interval 900s");
        assert_eq!(next_iv, Some(utc("2026-12-05T10:30:00Z")));

        // Interval bounds
        assert!(compute_next_run(BotRoutineTriggerKind::Interval, Some("0"), "UTC", base).is_err());
        assert!(
            compute_next_run(
                BotRoutineTriggerKind::Interval,
                Some(&(MAX_ROUTINE_INTERVAL_SECS + 1).to_string()),
                "UTC",
                base,
            )
            .is_err()
        );

        // Once computation: future vs past/equal
        let future = compute_next_run(
            BotRoutineTriggerKind::Once,
            Some("2026-12-05T18:30:00+08:00"),
            "UTC",
            base,
        )
        .expect("once future");
        assert_eq!(future, Some(utc("2026-12-05T10:30:00Z")));

        let equal = compute_next_run(
            BotRoutineTriggerKind::Once,
            Some("2026-12-05T10:15:00Z"),
            "UTC",
            base,
        )
        .expect("once equal");
        assert_eq!(equal, None);

        let past = compute_next_run(
            BotRoutineTriggerKind::Once,
            Some("2026-12-05T09:00:00Z"),
            "UTC",
            base,
        )
        .expect("once past");
        assert_eq!(past, None);

        // Event returns None
        assert_eq!(
            compute_next_run(BotRoutineTriggerKind::Event, None, "UTC", base).expect("event"),
            None
        );

        // Bot-created interval floor (900s) vs Owner floor (60s)
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("300"), "UTC", true)
                .is_err()
        );
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("899"), "UTC", true)
                .is_err()
        );
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("900"), "UTC", true)
                .is_ok()
        );
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("300"), "UTC", false)
                .is_ok()
        );
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("60"), "UTC", false)
                .is_ok()
        );
        assert!(
            validate_routine_schedule(BotRoutineTriggerKind::Interval, Some("59"), "UTC", false)
                .is_err()
        );

        // Bot-created cron cannot bypass 15-minute floor via */5, * * * * *, irregular bursts,
        // or delayed calendar-boundary midnight collisions (e.g. Jan 31 23:59 -> Feb 1 00:00 or
        // Monday 1st 23:59 -> Tuesday 2nd 00:00 under Vixie dom/dow OR).
        for fast_cron in [
            "* * * * *",
            "*/5 * * * *",
            "*/10 * * * *",
            "0,5 9 * * *",
            "*/25 * * * *",
            "0,15,30,59 0,23 1,3,5,7,9,11,13,15,17,19,21,23,25,27,29,31 * *",
            "0,15,30,59 0,23 2 * 1",
            "0,15,30,59 0,23 1,31 1,12 *",
        ] {
            let expr = CronExpr::parse(fast_cron).expect("parse fast cron");
            let gap = expr.min_gap_secs().expect("satisfiable fast cron");
            assert!(
                gap < MIN_BOT_ROUTINE_INTERVAL_SECS,
                "expected analytic min_gap_secs < 900 for `{fast_cron}`, got {gap}"
            );
            assert!(
                validate_routine_schedule(
                    BotRoutineTriggerKind::Cron,
                    Some(fast_cron),
                    "Asia/Shanghai",
                    true,
                )
                .is_err(),
                "expected bot-created cron `{fast_cron}` to be rejected"
            );
            assert!(
                validate_routine_schedule(
                    BotRoutineTriggerKind::Cron,
                    Some(fast_cron),
                    "Asia/Shanghai",
                    false,
                )
                .is_ok(),
                "expected owner-created cron `{fast_cron}` to be allowed"
            );
        }

        // Exact analytic gap for delayed-boundary counterexamples is 60s
        assert_eq!(
            CronExpr::parse("0,15,30,59 0,23 1,3,5,7,9,11,13,15,17,19,21,23,25,27,29,31 * *")
                .expect("odd days")
                .min_gap_secs(),
            Some(60)
        );
        assert_eq!(
            CronExpr::parse("0,15,30,59 0,23 2 * 1")
                .expect("vixie dom 2 or monday")
                .min_gap_secs(),
            Some(60)
        );
        // Non-adjacent single date with 0,15,30,59 at 0,23 genuinely never collides across midnight
        assert_eq!(
            CronExpr::parse("0,15,30,59 0,23 15 6 *")
                .expect("single day")
                .min_gap_secs(),
            Some(900)
        );
        assert!(
            validate_routine_schedule(
                BotRoutineTriggerKind::Cron,
                Some("0,15,30,59 0,23 15 6 *"),
                "UTC",
                true,
            )
            .is_ok()
        );

        // Extreme UTC bounds with non-zero offsets return None cleanly without panicking
        let expr = CronExpr::parse("0 9 * * *").expect("daily cron");
        let plus8 = parse_timezone_offset("+08:00").expect("+08:00");
        let minus5 = parse_timezone_offset("-05:00").expect("-05:00");
        assert_eq!(
            expr.next_after_in_offset(DateTime::<Utc>::MAX_UTC, plus8),
            None
        );
        assert_eq!(
            expr.next_after_in_offset(DateTime::<Utc>::MIN_UTC, minus5),
            None
        );
        assert_eq!(next_bit_u64(u64::MAX, 64, 100), None);

        // Bot-created */15 * * * * and hourly/daily crons are allowed
        for allowed_cron in ["*/15 * * * *", "*/20 * * * *", "0 9 * * 1-5", "0 0 29 2 *"] {
            assert!(
                validate_routine_schedule(
                    BotRoutineTriggerKind::Cron,
                    Some(allowed_cron),
                    "UTC",
                    true,
                )
                .is_ok(),
                "expected bot-created cron `{allowed_cron}` to be allowed"
            );
        }

        // Once validation
        assert!(
            validate_routine_schedule(
                BotRoutineTriggerKind::Once,
                Some("2026-12-06T00:00:00Z"),
                "UTC",
                true,
            )
            .is_ok()
        );
        assert!(
            validate_routine_schedule(
                BotRoutineTriggerKind::Once,
                Some("not-a-timestamp"),
                "UTC",
                false,
            )
            .is_err()
        );

        // Invalid timezone rejected for all trigger kinds
        for kind in [
            BotRoutineTriggerKind::Cron,
            BotRoutineTriggerKind::Interval,
            BotRoutineTriggerKind::Once,
            BotRoutineTriggerKind::Event,
        ] {
            let spec = match kind {
                BotRoutineTriggerKind::Cron => Some("0 9 * * *"),
                BotRoutineTriggerKind::Interval => Some("900"),
                BotRoutineTriggerKind::Once => Some("2026-12-06T00:00:00Z"),
                BotRoutineTriggerKind::Event => None,
            };
            assert!(validate_routine_schedule(kind, spec, "Bad/Zone", false).is_err());
        }
    }
}
