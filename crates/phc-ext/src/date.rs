//! Date/time: `date`, `strtotime`, `mktime`, and the `DateTime` family with bundled IANA timezone rules.
//!
//! Month arithmetic follows PHP: days overflow instead of clamping (`Jan 31 +1 month` is
//! `Mar 3`), and `first day of` / `last day of` apply after relative month offsets.

use crate::{NativeResult, arg_int, arg_str, str_val};
use phc_value::{ObjectId, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, RequestIsolate, VmSignal};
use regex::Regex;
use std::{collections::HashMap, sync::OnceLock};
use time::{Date, Month, OffsetDateTime, PlainDateTime, SignedDuration};
use tz::{DateTime, LocalTimeType, TimeZoneRef, datetime::FoundDateTimeKind};

#[derive(Default)]
pub struct DateState {
    pub default_tz: Option<String>,
    last_parse: ParseDiagnostics,
}

#[derive(Default)]
struct ParseDiagnostics {
    warnings: Vec<(usize, &'static str)>,
    errors: Vec<(usize, &'static str)>,
}

impl ParseDiagnostics {
    fn validate(&mut self, pos: usize, date: [i64; 3], time: [i64; 3]) {
        let [y, m, d] = date;
        let [h, i, s] = time;
        if h > 23 || i > 59 || s > 59 {
            self.warnings.push((pos, "The parsed time was invalid"));
        }
        if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y as i32, m as u32) as i64 {
            self.warnings.push((pos, "The parsed date was invalid"));
        }
    }

    fn value(&self) -> PhpValue {
        if self.errors.is_empty() && self.warnings.is_empty() {
            return PhpValue::Bool(false);
        }
        let mut out = phc_value::PhpArray::new();
        for (count, key, entries) in [
            ("warning_count", "warnings", &self.warnings),
            ("error_count", "errors", &self.errors),
        ] {
            let mut messages = phc_value::PhpArray::new();
            for &(position, message) in entries {
                messages.insert(position as i64, PhpValue::from_string(message));
            }
            out.insert(count, PhpValue::Int(entries.len() as i64));
            out.insert(key, crate::arr_val(messages));
        }
        crate::arr_val(out)
    }
}

fn date_get_last_errors(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(iso.ext_state.get_mut::<DateState>().last_parse.value())
}

fn dt_last_errors(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    date_get_last_errors(iso, ctx)
}

fn create_datetime(
    iso: &mut RequestIsolate,
    text: &str,
    base: i64,
    zone: Zone,
) -> Option<(i64, u32, Option<Zone>)> {
    let report = &mut iso.ext_state.get_mut::<DateState>().last_parse;
    *report = ParseDiagnostics::default();
    let result = parse_datetime_with_report(text, base, zone, report);
    if result.is_none() {
        report
            .errors
            .push((0, "The timezone could not be found in the database"));
    }
    result
}

// ----- zones -----

#[derive(Clone, Copy, Debug)]
pub enum Zone {
    Named(&'static str, TimeZoneRef<'static>),
    Fixed(i32),
}

impl Zone {
    pub const UTC: Self = Self::Named("UTC", tzdb_data::time_zone::UTC);
    pub const GMT: Self = Self::Named("GMT", tzdb_data::time_zone::GMT);

    pub fn parse(s: &str) -> Option<Zone> {
        let name = s.trim();
        if ["utc", "z", "gmt"]
            .iter()
            .any(|alias| name.eq_ignore_ascii_case(alias))
        {
            return Some(Self::UTC);
        }
        if let Some(offset) = parse_offset(name) {
            return Some(Self::Fixed(offset));
        }
        static NAMES: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
        let names = NAMES.get_or_init(|| {
            tzdb_data::TZ_NAMES
                .iter()
                .map(|&name| (name.to_ascii_lowercase(), name))
                .collect()
        });
        let name = *names.get(&name.to_ascii_lowercase())?;
        tzdb_data::find_tz(name.as_bytes()).map(|rules| Self::Named(name, *rules))
    }

    pub fn name(&self) -> String {
        match self {
            Self::Named(name, _) => (*name).to_owned(),
            Self::Fixed(offset) => format_offset(*offset, true),
        }
    }

    fn local_type(&self, ts: i64) -> Option<&'static LocalTimeType> {
        match self {
            Self::Named(_, rules) => rules.find_local_time_type(ts).ok(),
            Self::Fixed(_) => None,
        }
    }

    pub fn offset_at(&self, ts: i64) -> i32 {
        match self {
            Self::Named(..) => self.local_type(ts).map_or(0, LocalTimeType::ut_offset),
            Self::Fixed(offset) => *offset,
        }
    }

    pub fn local(&self, ts: i64) -> PlainDateTime {
        // Use the same epoch fallback for out-of-range timestamps as the old backend.
        let utc = OffsetDateTime::from_unix_timestamp(ts).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        PlainDateTime::new(utc.date(), utc.time())
            .saturating_add(SignedDuration::seconds(i64::from(self.offset_at(ts))))
    }

    pub fn to_ts(&self, civil: PlainDateTime) -> i64 {
        let wall = civil.assume_utc().unix_timestamp();
        match self {
            Self::Named(_, rules) => DateTime::find(
                civil.year(),
                civil.month() as u8,
                civil.day(),
                civil.hour(),
                civil.minute(),
                civil.second(),
                civil.nanosecond(),
                *rules,
            )
            .ok()
            .and_then(|found| found.into_inner().into_iter().next())
            .map_or(wall, |kind| match kind {
                FoundDateTimeKind::Normal(date) => date.unix_time(),
                FoundDateTimeKind::Skipped {
                    before_transition, ..
                } => {
                    // Interpret a nonexistent wall time with the pre-transition offset.
                    wall - i64::from(before_transition.local_time_type().ut_offset())
                }
            }),
            Self::Fixed(offset) => wall - i64::from(*offset),
        }
    }

    pub fn abbrev(&self, ts: i64) -> String {
        self.local_type(ts)
            .map(LocalTimeType::time_zone_designation)
            .filter(|name| !name.is_empty())
            .map_or_else(|| format_offset(self.offset_at(ts), true), str::to_owned)
    }

    pub fn is_dst(&self, ts: i64) -> bool {
        self.local_type(ts).is_some_and(LocalTimeType::is_dst)
    }
}

fn parse_offset(t: &str) -> Option<i32> {
    let (sign, rest) = match t.as_bytes().first()? {
        b'+' => (1, &t[1..]),
        b'-' => (-1, &t[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() != rest.len() - rest.matches(':').count() {
        return None;
    }
    let (h, m) = match digits.len() {
        1 | 2 => (digits.parse::<i32>().ok()?, 0),
        3 => (
            digits[..1].parse::<i32>().ok()?,
            digits[1..].parse::<i32>().ok()?,
        ),
        4 => (
            digits[..2].parse::<i32>().ok()?,
            digits[2..].parse::<i32>().ok()?,
        ),
        _ => return None,
    };
    Some(sign * (h * 3600 + m * 60))
}

fn format_offset(off: i32, colon: bool) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.abs();
    if colon {
        format!("{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60)
    } else {
        format!("{sign}{:02}{:02}", a / 3600, (a % 3600) / 60)
    }
}

pub fn default_zone(iso: &mut RequestIsolate) -> Zone {
    let name = iso
        .ext_state
        .get_mut::<DateState>()
        .default_tz
        .clone()
        .or_else(|| iso.ini_get("date.timezone").map(str::to_string))
        .unwrap_or_else(|| "UTC".to_string());
    Zone::parse(&name).unwrap_or(Zone::UTC)
}

pub fn now_ts() -> (i64, u32) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64, d.subsec_micros())
}

// ----- formatting -----

const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub fn days_in_month(y: i32, m: u32) -> u32 {
    u8::try_from(m)
        .ok()
        .and_then(|month| Month::try_from(month).ok())
        .map_or(30, |month| u32::from(month.length(y)))
}

pub fn format_date(fmt: &str, ts: i64, micros: u32, zone: Zone) -> String {
    let l = zone.local(ts);
    let off = zone.offset_at(ts);
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        match c {
            'd' => out.push_str(&format!("{:02}", l.day())),
            'D' => out.push_str(&DAYS[l.weekday().number_days_from_monday() as usize][..3]),
            'j' => out.push_str(&l.day().to_string()),
            'l' => out.push_str(DAYS[l.weekday().number_days_from_monday() as usize]),
            'N' => out.push_str(&l.weekday().number_from_monday().to_string()),
            'S' => out.push_str(match l.day() {
                1 | 21 | 31 => "st",
                2 | 22 => "nd",
                3 | 23 => "rd",
                _ => "th",
            }),
            'w' => out.push_str(&l.weekday().number_days_from_sunday().to_string()),
            'z' => out.push_str(&(l.ordinal() - 1).to_string()),
            'W' => out.push_str(&format!("{:02}", l.iso_week())),
            'F' => out.push_str(MONTHS[l.month() as usize - 1]),
            'm' => out.push_str(&format!("{:02}", l.month() as u8)),
            'M' => out.push_str(&MONTHS[l.month() as usize - 1][..3]),
            'n' => out.push_str(&(l.month() as u8).to_string()),
            't' => out.push_str(&days_in_month(l.year(), l.month() as u32).to_string()),
            'L' => out.push(if Month::February.length(l.year()) == 29 {
                '1'
            } else {
                '0'
            }),
            'o' => out.push_str(&l.to_iso_week_date().0.to_string()),
            'X' => out.push_str(&format!("{:+05}", l.year())),
            'x' if !(0..=9999).contains(&l.year()) => out.push_str(&format!("{:+05}", l.year())),
            'x' | 'Y' => out.push_str(&format!("{:04}", l.year())),
            'y' => out.push_str(&format!("{:02}", l.year().rem_euclid(100))),
            'a' => out.push_str(if l.hour() < 12 { "am" } else { "pm" }),
            'A' => out.push_str(if l.hour() < 12 { "AM" } else { "PM" }),
            'B' => {
                let beat = ((ts.rem_euclid(86400) + 3600).rem_euclid(86400) as f64 / 86.4) as i64;
                out.push_str(&format!("{beat:03}"));
            }
            'g' => out.push_str(
                &(if l.hour().is_multiple_of(12) {
                    12
                } else {
                    l.hour() % 12
                })
                .to_string(),
            ),
            'G' => out.push_str(&l.hour().to_string()),
            'h' => out.push_str(&format!(
                "{:02}",
                if l.hour().is_multiple_of(12) {
                    12
                } else {
                    l.hour() % 12
                }
            )),
            'H' => out.push_str(&format!("{:02}", l.hour())),
            'i' => out.push_str(&format!("{:02}", l.minute())),
            's' => out.push_str(&format!("{:02}", l.second())),
            'u' => out.push_str(&format!("{micros:06}")),
            'v' => out.push_str(&format!("{:03}", micros / 1000)),
            'e' => out.push_str(&zone.name()),
            'I' => out.push(if zone.is_dst(ts) { '1' } else { '0' }),
            'O' => out.push_str(&format_offset(off, false)),
            'P' => out.push_str(&format_offset(off, true)),
            'p' => {
                if off == 0 {
                    out.push('Z')
                } else {
                    out.push_str(&format_offset(off, true))
                }
            }
            'T' => out.push_str(&zone.abbrev(ts)),
            'Z' => out.push_str(&off.to_string()),
            'c' => out.push_str(&format_date("Y-m-d\\TH:i:sP", ts, micros, zone)),
            'r' => out.push_str(&format_date("D, d M Y H:i:s O", ts, micros, zone)),
            'U' => out.push_str(&ts.to_string()),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            other => out.push(other),
        }
    }
    out
}

// ----- parsing (strtotime and friends) -----

/// Calendar fields with PHP overflow semantics.
pub fn make_datetime(y: i64, m: i64, d: i64, h: i64, i: i64, s: i64) -> Option<PlainDateTime> {
    let total = y.checked_mul(12)?.checked_add(m.checked_sub(1)?)?;
    let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    if !(-9999..=9999).contains(&ny) {
        return None;
    }
    let month = Month::try_from(nm as u8).ok()?;
    let base = Date::from_calendar_date(ny as i32, month, 1)
        .ok()?
        .midnight();
    let seconds = d
        .checked_sub(1)?
        .checked_mul(86400)?
        .checked_add(h.checked_mul(3600)?)?
        .checked_add(i.checked_mul(60)?)?
        .checked_add(s)?;
    base.checked_add(SignedDuration::seconds(seconds))
}

#[derive(Default, Debug, Clone)]
pub struct Relative {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    pub h: i64,
    pub i: i64,
    pub s: i64,
    pub us: i64,
    pub weekday: Option<(u32, i64)>,
    pub first_last: Option<bool>,
    /// `first monday of` (n = 1..5) / `last friday of` (n = -1).
    pub weekday_of: Option<(u32, i64)>,
}

struct Parsed {
    y: i64,
    m: i64,
    d: i64,
    h: i64,
    i: i64,
    s: i64,
    us: i64,
    zone: Option<Zone>,
    rel: Relative,
    ts: Option<i64>,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("static date regex"))
}

fn month_from_name(s: &str) -> Option<i64> {
    let s = s.to_ascii_lowercase();
    let names = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if s == "sept" {
        return Some(9);
    }
    names
        .iter()
        .position(|n| {
            s.starts_with(n)
                && MONTHS
                    .iter()
                    .any(|m| m.to_ascii_lowercase().starts_with(&s))
        })
        .map(|p| p as i64 + 1)
}

fn weekday_from_name(s: &str) -> Option<u32> {
    let s = s.to_ascii_lowercase();
    let names = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    names
        .iter()
        .position(|n| {
            s.starts_with(n) && DAYS.iter().any(|d| d.to_ascii_lowercase().starts_with(&s))
        })
        .map(|p| p as u32)
}

fn unit_apply(rel: &mut Relative, unit: &str, n: i64) -> bool {
    let u = unit.to_ascii_lowercase();
    let u = u.trim_end_matches('s');
    match u {
        "sec" | "second" => rel.s += n,
        "min" | "minute" => rel.i += n,
        "hour" => rel.h += n,
        "day" | "weekday" => rel.d += n,
        "week" => rel.d += 7 * n,
        "fortnight" | "forthnight" => rel.d += 14 * n,
        "month" => rel.m += n,
        "year" => rel.y += n,
        "usec" | "microsecond" => rel.us += n,
        "msec" | "millisecond" => rel.us += n * 1000,
        _ => return false,
    }
    true
}

fn parse_text(text: &str, base: PlainDateTime) -> Option<Parsed> {
    static ISO: OnceLock<Regex> = OnceLock::new();
    static SLASH_YMD: OnceLock<Regex> = OnceLock::new();
    static US: OnceLock<Regex> = OnceLock::new();
    static DMY: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    static TZ: OnceLock<Regex> = OnceLock::new();
    static REL: OnceLock<Regex> = OnceLock::new();
    static WORD: OnceLock<Regex> = OnceLock::new();
    static MONTH_DAY: OnceLock<Regex> = OnceLock::new();
    static DAY_MONTH: OnceLock<Regex> = OnceLock::new();
    static YM: OnceLock<Regex> = OnceLock::new();
    static COMPACT: OnceLock<Regex> = OnceLock::new();

    let mut p = Parsed {
        y: base.year() as i64,
        m: base.month() as i64,
        d: base.day() as i64,
        h: base.hour() as i64,
        i: base.minute() as i64,
        s: base.second() as i64,
        us: 0,
        zone: None,
        rel: Relative::default(),
        ts: None,
    };
    let lower = text.trim().to_ascii_lowercase();
    let mut rest: &str = &lower;
    let mut time_set = false;
    let reset_time = |p: &mut Parsed| {
        p.h = 0;
        p.i = 0;
        p.s = 0;
        p.us = 0;
    };

    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if rest.is_empty() {
            break;
        }
        if let Some(r) = rest.strip_prefix('@') {
            let end = r
                .find(|c: char| !(c.is_ascii_digit() || c == '-'))
                .unwrap_or(r.len());
            p.ts = Some(r[..end].parse().ok()?);
            p.zone = Some(Zone::Fixed(0));
            rest = &r[end..];
            continue;
        }
        if let Some(c) = re(&ISO, r"^(\d{4})-(\d{1,2})-(\d{1,2})(?:t|\s+|$)?").captures(rest) {
            p.y = c[1].parse().ok()?;
            p.m = c[2].parse().ok()?;
            p.d = c[3].parse().ok()?;
            if !time_set {
                reset_time(&mut p);
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(
            &COMPACT,
            r"^(\d{4})(\d{2})(\d{2})(?:t?(\d{2}):?(\d{2}):?(\d{2}))?\b",
        )
        .captures(rest)
        {
            p.y = c[1].parse().ok()?;
            p.m = c[2].parse().ok()?;
            p.d = c[3].parse().ok()?;
            reset_time(&mut p);
            if let (Some(h), Some(i), Some(s)) = (c.get(4), c.get(5), c.get(6)) {
                p.h = h.as_str().parse().ok()?;
                p.i = i.as_str().parse().ok()?;
                p.s = s.as_str().parse().ok()?;
                time_set = true;
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(&SLASH_YMD, r"^(\d{4})/(\d{1,2})/(\d{1,2})").captures(rest) {
            p.y = c[1].parse().ok()?;
            p.m = c[2].parse().ok()?;
            p.d = c[3].parse().ok()?;
            if !time_set {
                reset_time(&mut p);
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(&US, r"^(\d{1,2})/(\d{1,2})/(\d{2,4})").captures(rest) {
            p.m = c[1].parse().ok()?;
            p.d = c[2].parse().ok()?;
            p.y = expand_year(&c[3])?;
            if !time_set {
                reset_time(&mut p);
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(&DMY, r"^(\d{1,2})[-.](\d{1,2})[-.](\d{4})").captures(rest) {
            p.d = c[1].parse().ok()?;
            p.m = c[2].parse().ok()?;
            p.y = c[3].parse().ok()?;
            if !time_set {
                reset_time(&mut p);
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(
            &TIME,
            r"^t?(\d{1,2}):(\d{2})(?::(\d{2})(?:[.,](\d+))?)?\s*(am|pm|a\.m\.|p\.m\.)?",
        )
        .captures(rest)
        {
            let mut h: i64 = c[1].parse().ok()?;
            if let Some(ap) = c.get(5) {
                if h > 12 {
                    return None;
                }
                let pm = ap.as_str().starts_with('p');
                h = match (h, pm) {
                    (12, false) => 0,
                    (12, true) => 12,
                    (h, true) => h + 12,
                    (h, false) => h,
                };
            }
            p.h = h;
            p.i = c[2].parse().ok()?;
            p.s = c
                .get(3)
                .map(|m| m.as_str().parse().unwrap_or(0))
                .unwrap_or(0);
            p.us = c
                .get(4)
                .map(|m| {
                    let frac = format!("{:0<6}", &m.as_str()[..m.as_str().len().min(6)]);
                    frac.parse().unwrap_or(0)
                })
                .unwrap_or(0);
            if p.h > 24 || p.i > 59 || p.s > 60 {
                return None;
            }
            time_set = true;
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(&TZ, r"^(z|utc|gmt|[+-]\d{1,2}(?::?\d{2})?)\b").captures(rest) {
            if c[1].starts_with(['+', '-']) && !time_set && p.zone.is_none() {
                // Could be a relative number ("+1 day"); handled below.
            } else {
                p.zone = Some(Zone::parse(&c[1])?);
                rest = &rest[c[0].len()..];
                continue;
            }
        }
        if let Some(c) = re(&REL, r"^([+-]?)\s*(\d+)\s*([a-z]+)").captures(rest) {
            let n: i64 = c[2].parse().ok()?;
            let n = if &c[1] == "-" { -n } else { n };
            let unit = &c[3];
            if let Some(wd) = weekday_from_name(unit) {
                p.rel.weekday = Some((wd, n));
                reset_time(&mut p);
            } else if !unit_apply(&mut p.rel, unit, n) {
                // "5 january 2024"
                if let Some(m) = month_from_name(unit) {
                    p.d = n.abs();
                    p.m = m;
                    reset_time(&mut p);
                    rest = &rest[c[0].len()..];
                    rest = rest.trim_start();
                    if let Some(yc) = re(&YM, r"^(\d{4})\b").captures(rest) {
                        p.y = yc[1].parse().ok()?;
                        rest = &rest[yc[0].len()..];
                    }
                    continue;
                }
                return None;
            }
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(
            &MONTH_DAY,
            r"^([a-z]{3,9})\.?\s+(\d{1,2})(?:st|nd|rd|th)?(?:,?\s+(\d{4}))?\b",
        )
        .captures(rest)
            && let Some(m) = month_from_name(&c[1])
        {
            p.m = m;
            p.d = c[2].parse().ok()?;
            if let Some(y) = c.get(3) {
                p.y = y.as_str().parse().ok()?;
            }
            reset_time(&mut p);
            rest = &rest[c[0].len()..];
            continue;
        }
        if let Some(c) = re(&DAY_MONTH, r"^([a-z]{3,9})\s+(\d{4})\b").captures(rest)
            && let Some(m) = month_from_name(&c[1])
        {
            p.m = m;
            p.y = c[2].parse().ok()?;
            p.d = 1;
            reset_time(&mut p);
            rest = &rest[c[0].len()..];
            continue;
        }
        let c = re(&WORD, r"^[a-z]+").find(rest)?;
        let word = c.as_str();
        let after = &rest[c.end()..];
        match word {
            "now" => {}
            "today" | "midnight" => reset_time(&mut p),
            "noon" => {
                reset_time(&mut p);
                p.h = 12;
            }
            "tomorrow" => {
                p.rel.d += 1;
                reset_time(&mut p);
            }
            "yesterday" => {
                p.rel.d -= 1;
                reset_time(&mut p);
            }
            "ago" => {
                let r = &mut p.rel;
                r.y = -r.y;
                r.m = -r.m;
                r.d = -r.d;
                r.h = -r.h;
                r.i = -r.i;
                r.s = -r.s;
                r.us = -r.us;
            }
            "first" | "second" | "third" | "fourth" | "fifth" | "last"
                if {
                    let a = after.trim_start();
                    let w = a.split_whitespace().next().unwrap_or("");
                    weekday_from_name(w).is_some() && a[w.len()..].trim_start().starts_with("of")
                } =>
            {
                let a = after.trim_start();
                let w = a.split_whitespace().next().unwrap_or("");
                let n = match word {
                    "first" => 1,
                    "second" => 2,
                    "third" => 3,
                    "fourth" => 4,
                    "fifth" => 5,
                    _ => -1,
                };
                p.rel.weekday_of = Some((weekday_from_name(w)?, n));
                let tail = a[w.len()..].trim_start();
                rest = &tail[2..];
                reset_time(&mut p);
                continue;
            }
            "first" | "last" if after.trim_start().starts_with("day of") => {
                p.rel.first_last = Some(word == "first");
                let skip = after.find("of").map(|x| x + 2).unwrap_or(0);
                rest = &after[skip..];
                if !time_set {
                    reset_time(&mut p);
                }
                continue;
            }
            "next" | "last" | "previous" | "this" => {
                let n = match word {
                    "next" => 1,
                    "this" => 0,
                    _ => -1,
                };
                let a = after.trim_start();
                let uc = re(&WORD, r"^[a-z]+").find(a)?;
                let unit = uc.as_str();
                if let Some(wd) = weekday_from_name(unit) {
                    p.rel.weekday = Some((wd, if n == 0 { 0 } else { n }));
                    reset_time(&mut p);
                } else if !unit_apply(&mut p.rel, unit, n) {
                    return None;
                }
                rest = &a[uc.end()..];
                continue;
            }
            w => {
                if let Some(wd) = weekday_from_name(w) {
                    p.rel.weekday = Some((wd, 0));
                    reset_time(&mut p);
                } else if let Some(m) = month_from_name(w) {
                    p.m = m;
                    if p.rel.first_last.is_none() {
                        p.d = 1;
                    }
                    reset_time(&mut p);
                } else if w == "t" {
                } else {
                    return None;
                }
            }
        }
        rest = after;
    }
    Some(p)
}

fn expand_year(s: &str) -> Option<i64> {
    let y: i64 = s.parse().ok()?;
    Some(if s.len() <= 2 {
        if y < 70 { 2000 + y } else { 1900 + y }
    } else {
        y
    })
}

/// Applies relative offsets to a local datetime, PHP style.
pub fn apply_relative(local: PlainDateTime, rel: &Relative) -> Option<PlainDateTime> {
    let mut y = local.year() as i64 + rel.y;
    let mut m = local.month() as i64 + rel.m;
    let mut d = local.day() as i64;
    if let Some(first) = rel.first_last {
        let total = y * 12 + (m - 1);
        y = total.div_euclid(12);
        m = total.rem_euclid(12) + 1;
        d = if first {
            1
        } else {
            days_in_month(y as i32, m as u32) as i64
        };
    }
    if let Some((wd, n)) = rel.weekday_of {
        let total = y * 12 + (m - 1);
        y = total.div_euclid(12);
        m = total.rem_euclid(12) + 1;
        let dow = |day: i64| {
            make_datetime(y, m, day, 0, 0, 0).map(|t| t.weekday().number_days_from_monday() as i64)
        };
        if n > 0 {
            d = 1 + (wd as i64 - dow(1)?).rem_euclid(7) + 7 * (n - 1);
        } else {
            let last = days_in_month(y as i32, m as u32) as i64;
            d = last - (dow(last)? - wd as i64).rem_euclid(7);
        }
    }
    let mut dt = make_datetime(
        y,
        m,
        d + rel.d,
        local.hour() as i64 + rel.h,
        local.minute() as i64 + rel.i,
        local.second() as i64 + rel.s,
    )?;
    if let Some((wd, n)) = rel.weekday {
        let cur = dt.weekday().number_days_from_monday() as i64;
        let target = wd as i64;
        let mut delta = (target - cur).rem_euclid(7);
        if n > 0 {
            if delta == 0 {
                delta = 7;
            }
            delta += 7 * (n - 1);
        } else if n < 0 {
            delta = -((cur - target).rem_euclid(7));
            if delta == 0 {
                delta = -7;
            }
            delta -= 7 * (-n - 1);
        }
        dt = dt.checked_add(SignedDuration::days(delta))?;
    }
    Some(dt)
}

/// Parses a date/time string relative to `base_ts`. Returns (timestamp, micros, explicit zone).
pub fn parse_datetime(text: &str, base_ts: i64, zone: Zone) -> Option<(i64, u32, Option<Zone>)> {
    parse_datetime_with_report(text, base_ts, zone, &mut ParseDiagnostics::default())
}

fn parse_datetime_with_report(
    text: &str,
    base_ts: i64,
    zone: Zone,
    report: &mut ParseDiagnostics,
) -> Option<(i64, u32, Option<Zone>)> {
    let base_local = zone.local(base_ts);
    let p = parse_text(text, base_local)?;
    if let Some(ts) = p.ts {
        let local = Zone::UTC.local(ts);
        let dt = apply_relative(local, &p.rel)?;
        return Some((dt.assume_utc().unix_timestamp(), 0, p.zone));
    }
    report.validate(text.len() + 1, [p.y, p.m, p.d], [p.h, p.i, p.s]);
    let eff_zone = p.zone.unwrap_or(zone);
    let local = make_datetime(p.y, p.m, p.d, p.h, p.i, p.s)?;
    let dt = apply_relative(local, &p.rel)?;
    let us = (p.us + p.rel.us).rem_euclid(1_000_000) as u32;
    Some((eff_zone.to_ts(dt), us, p.zone))
}

// ----- procedural API -----

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("time", time),
        ("microtime", microtime),
        ("hrtime", hrtime),
        ("date", date),
        ("gmdate", gmdate),
        ("idate", idate),
        ("mktime", mktime),
        ("gmmktime", gmmktime),
        ("strtotime", strtotime),
        ("date_parse", date_parse),
        ("date_get_last_errors", date_get_last_errors),
        ("checkdate", checkdate),
        ("date_default_timezone_set", date_default_timezone_set),
        ("date_default_timezone_get", date_default_timezone_get),
        ("cal_days_in_month", cal_days_in_month),
        ("date_create", date_create),
        ("date_create_immutable", date_create_immutable),
        ("date_create_from_format", date_create_from_format),
        (
            "date_create_immutable_from_format",
            date_create_immutable_from_format,
        ),
        ("date_diff", date_diff),
        ("getdate", getdate),
        ("timezone_identifiers_list", timezone_identifiers_list),
        ("timezone_open", timezone_open),
    ];
    for (name, f) in fns {
        reg.register_function(name, *f);
    }
    register_classes(reg);
}

fn time(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(now_ts().0))
}

fn microtime(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (s, us) = now_ts();
    if ctx.arg(0).is_some_and(PhpValue::to_bool) {
        Ok(PhpValue::Float(s as f64 + us as f64 / 1e6))
    } else {
        Ok(str_val(format!("0.{us:06}00 {s}")))
    }
}

fn hrtime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ns = iso.started_at.elapsed().as_nanos() as i64 + 1_000_000_000;
    if ctx.arg(0).is_some_and(PhpValue::to_bool) {
        Ok(PhpValue::Int(ns))
    } else {
        Ok(crate::arr_val(phc_value::PhpArray::from_vec(vec![
            PhpValue::Int(ns / 1_000_000_000),
            PhpValue::Int(ns % 1_000_000_000),
        ])))
    }
}

fn ts_arg(ctx: &CallContext, i: usize) -> i64 {
    match ctx.arg(i) {
        None | Some(PhpValue::Null) => now_ts().0,
        Some(v) => v.to_int(),
    }
}

fn date(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let zone = default_zone(iso);
    Ok(str_val(format_date(&fmt, ts_arg(ctx, 1), 0, zone)))
}

fn gmdate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    Ok(str_val(format_date(&fmt, ts_arg(ctx, 1), 0, Zone::GMT)))
}

fn idate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let zone = default_zone(iso);
    let s = format_date(&fmt, ts_arg(ctx, 1), 0, zone);
    Ok(PhpValue::Int(s.parse().unwrap_or(0)))
}

fn mktime_impl(iso: &mut RequestIsolate, ctx: &CallContext, zone: Zone) -> NativeResult {
    let now = zone.local(now_ts().0);
    let field = |i: usize, d: i64| match ctx.arg(i) {
        None | Some(PhpValue::Null) => d,
        Some(v) => v.to_int(),
    };
    let h = field(0, now.hour() as i64);
    let i = field(1, now.minute() as i64);
    let s = field(2, now.second() as i64);
    let m = field(3, now.month() as i64);
    let d = field(4, now.day() as i64);
    let mut y = field(5, now.year() as i64);
    if (0..70).contains(&y) {
        y += 2000;
    } else if (70..=100).contains(&y) {
        y += 1900;
    }
    let _ = iso;
    Ok(match make_datetime(y, m, d, h, i, s) {
        Some(dt) => PhpValue::Int(zone.to_ts(dt)),
        None => PhpValue::Bool(false),
    })
}

fn mktime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let z = default_zone(iso);
    mktime_impl(iso, ctx, z)
}

fn gmmktime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    mktime_impl(iso, ctx, Zone::UTC)
}

fn strtotime(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let text = arg_str(iso, ctx, 0)?;
    let base = ts_arg(ctx, 1);
    let zone = default_zone(iso);
    if text.trim().is_empty() {
        return Ok(PhpValue::Bool(false));
    }
    Ok(match parse_datetime(&text, base, zone) {
        Some((ts, _, _)) => PhpValue::Int(ts),
        None => PhpValue::Bool(false),
    })
}

fn date_parse(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let text = arg_str(iso, ctx, 0)?;
    let zone = default_zone(iso);
    let (base, _) = now_ts();
    let mut out = phc_value::PhpArray::new();
    let mut errors = phc_value::PhpArray::new();
    match parse_datetime(&text, base, zone) {
        Some((ts, us, _)) => {
            let local = zone.local(ts);
            out.insert("year", PhpValue::Int(local.year() as i64));
            out.insert("month", PhpValue::Int(local.month() as i64));
            out.insert("day", PhpValue::Int(local.day() as i64));
            out.insert("hour", PhpValue::Int(local.hour() as i64));
            out.insert("minute", PhpValue::Int(local.minute() as i64));
            out.insert("second", PhpValue::Int(local.second() as i64));
            out.insert("fraction", PhpValue::Float(us as f64 / 1_000_000.0));
        }
        None => {
            for key in [
                "year", "month", "day", "hour", "minute", "second", "fraction",
            ] {
                out.insert(key, PhpValue::Bool(false));
            }
            errors.insert(0i64, PhpValue::from_string("Unexpected character"));
        }
    }
    out.insert("warning_count", PhpValue::Int(0));
    out.insert("warnings", crate::arr_val(phc_value::PhpArray::new()));
    out.insert("error_count", PhpValue::Int(errors.len() as i64));
    out.insert("errors", crate::arr_val(errors));
    out.insert("is_localtime", PhpValue::Bool(false));
    Ok(crate::arr_val(out))
}

fn checkdate(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (m, d, y) = (arg_int(ctx, 0, 0), arg_int(ctx, 1, 0), arg_int(ctx, 2, 0));
    let ok = (1..=12).contains(&m)
        && (1..=32767).contains(&y)
        && d >= 1
        && d <= days_in_month(y as i32, m as u32) as i64;
    Ok(PhpValue::Bool(ok))
}

fn date_default_timezone_set(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let name = arg_str(iso, ctx, 0)?;
    if Zone::parse(&name).is_none() {
        iso.raise(
            phc_vm::E_NOTICE,
            &format!("date_default_timezone_set(): Timezone ID '{name}' is invalid"),
        )?;
        return Ok(PhpValue::Bool(false));
    }
    iso.ext_state.get_mut::<DateState>().default_tz = Some(name);
    Ok(PhpValue::Bool(true))
}

fn date_default_timezone_get(iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(str_val(default_zone(iso).name()))
}

fn cal_days_in_month(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if arg_int(ctx, 0, -1) != 0 || !(1..=12).contains(&arg_int(ctx, 1, 0)) {
        return Ok(PhpValue::Bool(false));
    }
    let m = arg_int(ctx, 1, 1) as u32;
    let y = arg_int(ctx, 2, 1970) as i32;
    Ok(PhpValue::Int(days_in_month(y, m) as i64))
}

fn getdate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let ts = ts_arg(ctx, 0);
    let zone = default_zone(iso);
    let l = zone.local(ts);
    let mut a = phc_value::PhpArray::new();
    a.insert("seconds", PhpValue::Int(l.second() as i64));
    a.insert("minutes", PhpValue::Int(l.minute() as i64));
    a.insert("hours", PhpValue::Int(l.hour() as i64));
    a.insert("mday", PhpValue::Int(l.day() as i64));
    a.insert(
        "wday",
        PhpValue::Int(l.weekday().number_days_from_sunday() as i64),
    );
    a.insert("mon", PhpValue::Int(l.month() as i64));
    a.insert("year", PhpValue::Int(l.year() as i64));
    a.insert("yday", PhpValue::Int(i64::from(l.ordinal() - 1)));
    a.insert(
        "weekday",
        str_val(DAYS[l.weekday().number_days_from_monday() as usize]),
    );
    a.insert("month", str_val(MONTHS[l.month() as usize - 1]));
    a.insert(0i64, PhpValue::Int(ts));
    Ok(crate::arr_val(a))
}

// Pinned public-domain IANA country identifiers, matching the bundled 2026f
// rules. Do not consult ambient host files from a sandboxed PHP request.
const COUNTRY_ZONES: &str = include_str!("../data/date-zones.tab");
fn timezone_region(name: &str) -> i64 {
    match name.split('/').next().unwrap_or(name) {
        "Africa" => 1,
        "America" => 2,
        "Antarctica" => 4,
        "Arctic" => 8,
        "Asia" => 16,
        "Atlantic" => 32,
        "Australia" => 64,
        "Europe" => 128,
        "Indian" => 256,
        "Pacific" => 512,
        "UTC" => 1024,
        _ => 0,
    }
}
fn timezone_open(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let name = arg_str(iso, ctx, 0)?;
    match Zone::parse(&name) {
        Some(z) => {
            let id = iso.create_object("datetimezone")?;
            iso.set_prop(id, P_TZ, str_val(z.name()));
            Ok(PhpValue::Object(id))
        }
        None => {
            iso.warn(&format!(
                "timezone_open(): Unknown or bad timezone ({name})"
            ))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

fn timezone_identifiers_list(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let group = arg_int(ctx, 0, 2047);
    let mut names = Vec::new();
    if group == 4095 {
        names.extend_from_slice(tzdb_data::TZ_NAMES);
    } else {
        let country = if group == 4096 {
            let country = arg_str(iso, ctx, 1)?;
            if country.len() != 2 {
                return Err(iso.throw_error(
                    "ValueError",
                    "Country code must consist of exactly two characters",
                ));
            }
            Some(country)
        } else {
            None
        };
        for line in COUNTRY_ZONES.lines().filter(|line| !line.starts_with('#')) {
            let Some((code, name)) = line.split_once('\t') else {
                continue;
            };
            if country.as_ref().map_or_else(
                || timezone_region(name) & group != 0,
                |country| code == country,
            ) {
                names.push(name);
            }
        }
        if country.is_none() && group & 1024 != 0 {
            names.push("UTC");
        }
    }
    names.sort_unstable();
    names.dedup();
    iso.reserve_native(names.iter().map(|name| name.len() + 64).sum())?;
    Ok(crate::arr_val(phc_value::PhpArray::from_vec(
        names.into_iter().map(str_val).collect(),
    )))
}

// ----- classes -----

const P_TS: &str = "\0ts";
const P_US: &str = "\0us";
const P_TZ: &str = "\0tz";

const DATE_FORMATS: &[(&str, &str)] = &[
    ("ATOM", "Y-m-d\\TH:i:sP"),
    ("COOKIE", "l, d-M-Y H:i:s T"),
    ("ISO8601", "Y-m-d\\TH:i:sO"),
    ("ISO8601_EXPANDED", "X-m-d\\TH:i:sP"),
    ("RFC822", "D, d M y H:i:s O"),
    ("RFC850", "l, d-M-y H:i:s T"),
    ("RFC1036", "D, d M y H:i:s O"),
    ("RFC1123", "D, d M Y H:i:s O"),
    ("RFC7231", "D, d M Y H:i:s \\G\\M\\T"),
    ("RFC2822", "D, d M Y H:i:s O"),
    ("RFC3339", "Y-m-d\\TH:i:sP"),
    ("RFC3339_EXTENDED", "Y-m-d\\TH:i:s.vP"),
    ("RSS", "D, d M Y H:i:s O"),
    ("W3C", "Y-m-d\\TH:i:sP"),
];

fn register_classes(reg: &mut ExtensionRegistry) {
    let mut iface = ClassDef::interface("DateTimeInterface");
    for &(k, v) in DATE_FORMATS {
        iface.add_constant(k, str_val(v));
        reg.register_constant(&format!("DATE_{k}"), str_val(v));
    }
    reg.register_class(iface);

    for name in ["DateTime", "DateTimeImmutable"] {
        let mut c = ClassDef::new(name).with_interface("DateTimeInterface");
        for &(k, v) in DATE_FORMATS {
            c.add_constant(k, str_val(v));
        }
        c.add_native_method("__construct", dt_construct);
        c.add_native_method("format", dt_format);
        c.add_native_method("getTimestamp", dt_get_timestamp);
        c.add_native_method("setTimestamp", dt_set_timestamp);
        c.add_native_method("modify", dt_modify);
        c.add_native_method("add", dt_add);
        c.add_native_method("sub", dt_sub);
        c.add_native_method("setDate", dt_set_date);
        c.add_native_method("setTime", dt_set_time);
        c.add_native_method("diff", dt_diff);
        c.add_native_method("getTimezone", dt_get_timezone);
        c.add_native_method("setTimezone", dt_set_timezone);
        c.add_native_method("getOffset", dt_get_offset);
        c.add_native_method("getMicrosecond", dt_get_micro);
        c.add_static_native_method("getLastErrors", dt_last_errors);
        c.add_static_native_method("createFromFormat", dt_create_from_format);
        c.add_static_native_method("createFromInterface", dt_create_from_interface);
        c.add_static_native_method("createFromMutable", dt_create_from_interface);
        c.add_static_native_method("createFromImmutable", dt_create_from_interface);
        reg.register_class(c);
    }

    let mut tz = ClassDef::new("DateTimeZone");
    for (name, value) in [
        ("AFRICA", 1),
        ("AMERICA", 2),
        ("ANTARCTICA", 4),
        ("ARCTIC", 8),
        ("ASIA", 16),
        ("ATLANTIC", 32),
        ("AUSTRALIA", 64),
        ("EUROPE", 128),
        ("INDIAN", 256),
        ("PACIFIC", 512),
        ("UTC", 1024),
        ("ALL", 2047),
        ("ALL_WITH_BC", 4095),
        ("PER_COUNTRY", 4096),
    ] {
        tz.add_constant(name, PhpValue::Int(value));
    }
    tz.add_static_native_method("listIdentifiers", |iso, _, ctx| {
        timezone_identifiers_list(iso, ctx)
    });
    tz.add_native_method("__construct", tz_construct);
    tz.add_native_method("getName", tz_get_name);
    tz.add_native_method("getOffset", tz_get_offset);
    reg.register_class(tz);

    let mut di = ClassDef::new("DateInterval");
    di.add_native_method("__construct", di_construct);
    di.add_native_method("format", di_format);
    di.add_static_native_method("createFromDateString", di_create_from_date_string);
    reg.register_class(di);

    let mut dp = ClassDef::new("DatePeriod").with_interface("IteratorAggregate");
    dp.add_native_method("__construct", dp_construct);
    dp.add_native_method("getIterator", dp_get_iterator);
    reg.register_class(dp);

    for (name, parent) in [
        ("DateException", "Exception"),
        ("DateMalformedStringException", "DateException"),
        ("DateMalformedIntervalStringException", "DateException"),
        ("DateInvalidTimeZoneException", "DateException"),
    ] {
        reg.register_class(ClassDef::new(name).with_parent(parent));
    }
}

struct DtState {
    ts: i64,
    us: u32,
    zone: Zone,
}

fn read_dt(iso: &RequestIsolate, id: ObjectId) -> DtState {
    let ts = iso.get_prop(id, P_TS).to_int();
    let us = iso.get_prop(id, P_US).to_int() as u32;
    let zone = Zone::parse(&iso.get_prop(id, P_TZ).to_php_string()).unwrap_or(Zone::UTC);
    DtState { ts, us, zone }
}

fn write_dt(iso: &mut RequestIsolate, id: ObjectId, st: &DtState) {
    iso.set_prop(id, P_TS, PhpValue::Int(st.ts));
    iso.set_prop(id, P_US, PhpValue::Int(st.us as i64));
    iso.set_prop(id, P_TZ, str_val(st.zone.name()));
}

fn this(iso: &mut RequestIsolate, this: Option<ObjectId>) -> Result<ObjectId, VmSignal> {
    this.ok_or_else(|| iso.throw_error("Error", "Non-static method called statically"))
}

fn zone_from_arg(iso: &mut RequestIsolate, v: Option<&PhpValue>) -> Option<Zone> {
    match v {
        Some(PhpValue::Object(id)) => Zone::parse(&iso.get_prop(*id, P_TZ).to_php_string()),
        Some(PhpValue::String(s)) => Zone::parse(&s.to_utf8_lossy()),
        _ => None,
    }
}

fn is_immutable(iso: &RequestIsolate, id: ObjectId) -> bool {
    let c = iso.object_class_lower(id);
    iso.instance_of(&c, "datetimeimmutable")
}

/// Target object for a modifier: `$this` for DateTime, a fresh copy for DateTimeImmutable.
fn target(iso: &mut RequestIsolate, id: ObjectId) -> Result<ObjectId, VmSignal> {
    if !is_immutable(iso, id) {
        return Ok(id);
    }
    let class = iso.object_class_lower(id);
    let copy = iso.create_object(&class)?;
    let st = read_dt(iso, id);
    write_dt(iso, copy, &st);
    Ok(copy)
}

fn new_dt(iso: &mut RequestIsolate, class: &str, st: &DtState) -> Result<ObjectId, VmSignal> {
    let id = iso.create_object(&class.to_ascii_lowercase())?;
    write_dt(iso, id, st);
    Ok(id)
}

fn dt_construct(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let text = match ctx.arg(0) {
        None | Some(PhpValue::Null) => "now".to_string(),
        Some(v) => v.to_php_string(),
    };
    let zone = match zone_from_arg(iso, ctx.arg(1)) {
        Some(z) => z,
        None => default_zone(iso),
    };
    let (now, now_us) = now_ts();
    match create_datetime(iso, &text, now, zone) {
        Some((ts, us, explicit)) => {
            let us = if text.trim().eq_ignore_ascii_case("now") || text.trim().is_empty() {
                now_us
            } else {
                us
            };
            write_dt(
                iso,
                id,
                &DtState {
                    ts,
                    us,
                    zone: explicit.unwrap_or(zone),
                },
            );
            Ok(PhpValue::Null)
        }
        None => {
            let class = iso.class_display_name(&iso.object_class_lower(id));
            let msg = format!(
                "Failed to parse time string ({text}) at position 0 ({}): The timezone could not be found in the database",
                text.chars().next().unwrap_or(' ')
            );
            let ex = iso.create_exception(
                "DateMalformedStringException",
                &format!("{class}::__construct(): {msg}"),
                0,
            );
            Err(VmSignal::Throw(ex))
        }
    }
}

fn dt_format(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let fmt = arg_str(iso, ctx, 0)?;
    let st = read_dt(iso, id);
    Ok(str_val(format_date(&fmt, st.ts, st.us, st.zone)))
}

fn dt_get_timestamp(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    Ok(PhpValue::Int(read_dt(iso, id).ts))
}

fn dt_get_micro(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    Ok(PhpValue::Int(read_dt(iso, id).us as i64))
}

fn dt_get_offset(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let st = read_dt(iso, id);
    Ok(PhpValue::Int(st.zone.offset_at(st.ts) as i64))
}

fn dt_set_timestamp(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let me = this(iso, this_id)?;
    let id = target(iso, me)?;
    let mut st = read_dt(iso, id);
    st.ts = arg_int(ctx, 0, 0);
    st.us = 0;
    write_dt(iso, id, &st);
    Ok(PhpValue::Object(id))
}

fn dt_modify(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let orig = this(iso, this_id)?;
    let text = arg_str(iso, ctx, 0)?;
    let st = read_dt(iso, orig);
    match create_datetime(iso, &text, st.ts, st.zone) {
        Some((ts, _, z)) => {
            let id = target(iso, orig)?;
            write_dt(
                iso,
                id,
                &DtState {
                    ts,
                    us: st.us,
                    zone: z.unwrap_or(st.zone),
                },
            );
            Ok(PhpValue::Object(id))
        }
        None => {
            iso.warn(&format!(
                "DateTime::modify(): Failed to parse time string ({text}) at position 0 ({})",
                text.chars().next().unwrap_or(' ')
            ))?;
            Ok(PhpValue::Bool(false))
        }
    }
}

struct Interval {
    y: i64,
    m: i64,
    d: i64,
    h: i64,
    i: i64,
    s: i64,
    f: f64,
    invert: bool,
}

fn read_interval(iso: &RequestIsolate, id: ObjectId) -> Interval {
    Interval {
        y: iso.get_prop(id, "y").to_int(),
        m: iso.get_prop(id, "m").to_int(),
        d: iso.get_prop(id, "d").to_int(),
        h: iso.get_prop(id, "h").to_int(),
        i: iso.get_prop(id, "i").to_int(),
        s: iso.get_prop(id, "s").to_int(),
        f: iso.get_prop(id, "f").to_float(),
        invert: iso.get_prop(id, "invert").to_bool(),
    }
}

fn write_interval(iso: &mut RequestIsolate, id: ObjectId, iv: &Interval, days: Option<i64>) {
    for (k, v) in [
        ("y", iv.y),
        ("m", iv.m),
        ("d", iv.d),
        ("h", iv.h),
        ("i", iv.i),
        ("s", iv.s),
    ] {
        iso.set_prop(id, k, PhpValue::Int(v));
    }
    iso.set_prop(id, "f", PhpValue::Float(iv.f));
    iso.set_prop(id, "invert", PhpValue::Int(iv.invert as i64));
    iso.set_prop(
        id,
        "days",
        days.map(PhpValue::Int).unwrap_or(PhpValue::Bool(false)),
    );
}

fn shift(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &CallContext,
    sign: i64,
) -> NativeResult {
    let orig = this(iso, this_id)?;
    let Some(PhpValue::Object(iv_id)) = ctx.arg(0).cloned() else {
        return Err(iso.throw_error(
            "TypeError",
            "DateTime::add(): Argument #1 ($interval) must be of type DateInterval",
        ));
    };
    let iv = read_interval(iso, iv_id);
    let st = read_dt(iso, orig);
    let k = if iv.invert { -sign } else { sign };
    let rel = Relative {
        y: k * iv.y,
        m: k * iv.m,
        d: k * iv.d,
        h: k * iv.h,
        i: k * iv.i,
        s: k * iv.s,
        ..Default::default()
    };
    let Some(dt) = apply_relative(st.zone.local(st.ts), &rel) else {
        return Ok(PhpValue::Bool(false));
    };
    let id = target(iso, orig)?;
    write_dt(
        iso,
        id,
        &DtState {
            ts: st.zone.to_ts(dt),
            us: st.us,
            zone: st.zone,
        },
    );
    Ok(PhpValue::Object(id))
}

fn dt_add(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    shift(iso, this_id, ctx, 1)
}

fn dt_sub(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    shift(iso, this_id, ctx, -1)
}

fn dt_set_date(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let orig = this(iso, this_id)?;
    let st = read_dt(iso, orig);
    let l = st.zone.local(st.ts);
    let Some(dt) = make_datetime(
        arg_int(ctx, 0, 1970),
        arg_int(ctx, 1, 1),
        arg_int(ctx, 2, 1),
        l.hour() as i64,
        l.minute() as i64,
        l.second() as i64,
    ) else {
        return Ok(PhpValue::Bool(false));
    };
    let id = target(iso, orig)?;
    write_dt(
        iso,
        id,
        &DtState {
            ts: st.zone.to_ts(dt),
            us: st.us,
            zone: st.zone,
        },
    );
    Ok(PhpValue::Object(id))
}

fn dt_set_time(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let orig = this(iso, this_id)?;
    let st = read_dt(iso, orig);
    let l = st.zone.local(st.ts);
    let Some(dt) = make_datetime(
        l.year() as i64,
        l.month() as i64,
        l.day() as i64,
        arg_int(ctx, 0, 0),
        arg_int(ctx, 1, 0),
        arg_int(ctx, 2, 0),
    ) else {
        return Ok(PhpValue::Bool(false));
    };
    let id = target(iso, orig)?;
    write_dt(
        iso,
        id,
        &DtState {
            ts: st.zone.to_ts(dt),
            us: arg_int(ctx, 3, 0) as u32,
            zone: st.zone,
        },
    );
    Ok(PhpValue::Object(id))
}

fn diff_states(a: &DtState, b: &DtState) -> (Interval, i64) {
    let invert = b.ts < a.ts;
    let (lo, hi) = if invert { (b, a) } else { (a, b) };
    let same_zone = lo.zone.name() == hi.zone.name();
    let zone = if same_zone { lo.zone } else { Zone::UTC };
    let (x, y) = (zone.local(lo.ts), zone.local(hi.ts));
    let mut s = y.second() as i64 - x.second() as i64;
    let mut i = y.minute() as i64 - x.minute() as i64;
    let mut h = y.hour() as i64 - x.hour() as i64;
    let mut d = y.day() as i64 - x.day() as i64;
    let mut m = y.month() as i64 - x.month() as i64;
    let mut yy = y.year() as i64 - x.year() as i64;
    if s < 0 {
        s += 60;
        i -= 1;
    }
    if i < 0 {
        i += 60;
        h -= 1;
    }
    if h < 0 {
        h += 24;
        d -= 1;
    }
    if d < 0 {
        let (py, pm) = if y.month() == Month::January {
            (y.year() - 1, 12)
        } else {
            (y.year(), y.month() as u32 - 1)
        };
        d += days_in_month(py, pm) as i64;
        m -= 1;
    }
    if m < 0 {
        m += 12;
        yy -= 1;
    }
    let days = ((y - x).whole_seconds() / 86400).max(0);
    (
        Interval {
            y: yy,
            m,
            d,
            h,
            i,
            s,
            f: 0.0,
            invert,
        },
        days,
    )
}

fn dt_diff(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let Some(PhpValue::Object(other)) = ctx.arg(0).cloned() else {
        return Err(iso.throw_error(
            "TypeError",
            "DateTime::diff(): Argument #1 ($targetObject) must be of type DateTimeInterface",
        ));
    };
    let a = read_dt(iso, id);
    let b = read_dt(iso, other);
    let (mut iv, days) = diff_states(&a, &b);
    if crate::arg_bool(ctx, 1, false) {
        iv.invert = false;
    }
    let out = iso.create_object("dateinterval")?;
    write_interval(iso, out, &iv, Some(days));
    Ok(PhpValue::Object(out))
}

fn dt_get_timezone(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let st = read_dt(iso, id);
    let tz = iso.create_object("datetimezone")?;
    iso.set_prop(tz, P_TZ, str_val(st.zone.name()));
    Ok(PhpValue::Object(tz))
}

fn dt_set_timezone(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let orig = this(iso, this_id)?;
    let Some(zone) = zone_from_arg(iso, ctx.arg(0)) else {
        return Err(iso.throw_error(
            "TypeError",
            "DateTime::setTimezone(): Argument #1 ($timezone) must be of type DateTimeZone",
        ));
    };
    let st = read_dt(iso, orig);
    let id = target(iso, orig)?;
    write_dt(
        iso,
        id,
        &DtState {
            ts: st.ts,
            us: st.us,
            zone,
        },
    );
    Ok(PhpValue::Object(id))
}

/// `DateTime::createFromFormat` parser (PHP format characters).
fn parse_with_format(
    iso: &mut RequestIsolate,
    format: &str,
    text: &str,
    zone: Zone,
) -> Option<(i64, u32, Zone)> {
    let report = &mut iso.ext_state.get_mut::<DateState>().last_parse;
    *report = ParseDiagnostics::default();
    let mut offset = 0;
    let result = parse_formatted(format, text, zone, report, &mut offset);
    if result.is_none() && report.errors.is_empty() {
        let message = if offset == text.len() {
            "Not enough data available to satisfy format"
        } else {
            "Unexpected character"
        };
        report.errors.push((offset, message));
    }
    result
}

fn parse_formatted(
    format: &str,
    text: &str,
    zone: Zone,
    report: &mut ParseDiagnostics,
    offset: &mut usize,
) -> Option<(i64, u32, Zone)> {
    let now = zone.local(now_ts().0);
    let (mut y, mut m, mut d) = (None::<i64>, None::<i64>, None::<i64>);
    let (mut h, mut i, mut s, mut us) = (None::<i64>, None::<i64>, None::<i64>, None::<i64>);
    let mut pm: Option<bool> = None;
    let mut unix: Option<i64> = None;
    let mut zone_out = zone;
    let mut reset_all = false;
    let t = text.as_bytes();
    let mut pos = 0usize;
    let take_num = |pos: &mut usize, max: usize| -> Option<i64> {
        let start = *pos;
        let mut end = start;
        if end < t.len() && (t[end] == b'-' || t[end] == b'+') && max > 4 {
            end += 1;
        }
        while end < t.len() && end - start < max && t[end].is_ascii_digit() {
            end += 1;
        }
        if end == start {
            return None;
        }
        *pos = end;
        std::str::from_utf8(&t[start..end]).ok()?.parse().ok()
    };
    let mut fchars = format.chars();
    while let Some(fc) = fchars.next() {
        *offset = pos;
        match fc {
            'Y' => y = Some(take_num(&mut pos, 4)?),
            'y' => y = Some(expand_year(&take_num(&mut pos, 2)?.to_string())?),
            'm' | 'n' => m = Some(take_num(&mut pos, 2)?),
            'd' | 'j' => d = Some(take_num(&mut pos, 2)?),
            'H' | 'G' | 'h' | 'g' => h = Some(take_num(&mut pos, 2)?),
            'i' => i = Some(take_num(&mut pos, 2)?),
            's' => s = Some(take_num(&mut pos, 2)?),
            'u' => {
                let start = pos;
                let v = take_num(&mut pos, 9)?;
                let digits = pos - start;
                us = Some(
                    v * 10i64.pow(6u32.saturating_sub(digits as u32))
                        / 10i64.pow((digits as u32).saturating_sub(6)),
                );
            }
            'v' => us = Some(take_num(&mut pos, 3)? * 1000),
            'A' | 'a' => {
                let w = text.get(pos..pos + 2)?.to_ascii_lowercase();
                pm = Some(w == "pm");
                if w != "am" && w != "pm" {
                    return None;
                }
                pos += 2;
            }
            'D' | 'l' => {
                while pos < t.len() && t[pos].is_ascii_alphabetic() {
                    pos += 1;
                }
            }
            'M' | 'F' => {
                let start = pos;
                while pos < t.len() && t[pos].is_ascii_alphabetic() {
                    pos += 1;
                }
                m = Some(month_from_name(&text[start..pos])?);
            }
            'U' => unix = Some(take_num(&mut pos, 20)?),
            'e' | 'T' | 'P' | 'O' | 'p' => {
                let start = pos;
                while pos < t.len() && !t[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                zone_out = Zone::parse(&text[start..pos])?;
            }
            '!' => {
                reset_all = true;
                y = None;
                m = None;
                d = None;
                h = None;
                i = None;
                s = None;
                us = None;
            }
            '|' => reset_all = true,
            '*' => {
                while pos < t.len()
                    && !(t[pos].is_ascii_whitespace() || b",;:/.-()".contains(&t[pos]))
                {
                    pos += 1;
                }
            }
            '+' => pos = t.len(),
            '\\' => {
                let lit = fchars.next()?;
                if t.get(pos) != Some(&(lit as u8)) {
                    return None;
                }
                pos += 1;
            }
            lit => {
                let mut buf = [0u8; 4];
                let lb = lit.encode_utf8(&mut buf).as_bytes();
                if !t[pos..].starts_with(lb) {
                    return None;
                }
                pos += lb.len();
            }
        }
    }
    if pos != t.len() {
        report.errors.push((pos, "Trailing data"));
        return None;
    }
    if let Some(u) = unix {
        return Some((u, 0, Zone::UTC));
    }
    let time_given = h.is_some() || i.is_some() || s.is_some();
    let dflt =
        |v: Option<i64>, now_v: i64, zero: i64| v.unwrap_or(if reset_all { zero } else { now_v });
    let mut hour = if time_given || reset_all {
        h.unwrap_or(0)
    } else {
        now.hour() as i64
    };
    if let Some(p) = pm {
        if hour == 12 {
            hour = if p { 12 } else { 0 };
        } else if p {
            hour += 12;
        }
    }
    let date = [
        dflt(y, now.year() as i64, 1970),
        dflt(m, now.month() as i64, 1),
        dflt(d, now.day() as i64, 1),
    ];
    let time = [
        hour,
        if time_given || reset_all {
            i.unwrap_or(0)
        } else {
            now.minute() as i64
        },
        if time_given || reset_all {
            s.unwrap_or(0)
        } else {
            now.second() as i64
        },
    ];
    report.validate(pos, date, time);
    let dt = make_datetime(date[0], date[1], date[2], time[0], time[1], time[2])?;
    Some((
        zone_out.to_ts(dt),
        us.unwrap_or(0).clamp(0, 999_999) as u32,
        zone_out,
    ))
}

fn dt_create_from_format(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let text = arg_str(iso, ctx, 1)?;
    let zone = match zone_from_arg(iso, ctx.arg(2)) {
        Some(z) => z,
        None => default_zone(iso),
    };
    let class = iso
        .native_called_class
        .clone()
        .unwrap_or_else(|| "DateTime".to_string());
    let class = if class.eq_ignore_ascii_case("datetimeinterface") {
        "DateTime".into()
    } else {
        class
    };
    match parse_with_format(iso, &fmt, &text, zone) {
        Some((ts, us, z)) => Ok(PhpValue::Object(new_dt(
            iso,
            &class,
            &DtState { ts, us, zone: z },
        )?)),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn dt_create_from_interface(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let Some(PhpValue::Object(src)) = ctx.arg(0).cloned() else {
        return Err(iso.throw_error(
            "TypeError",
            "Argument #1 ($object) must be of type DateTimeInterface",
        ));
    };
    let class = iso
        .native_called_class
        .clone()
        .unwrap_or_else(|| "DateTime".to_string());
    let st = read_dt(iso, src);
    Ok(PhpValue::Object(new_dt(iso, &class, &st)?))
}

fn tz_construct(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let name = arg_str(iso, ctx, 0)?;
    match Zone::parse(&name) {
        Some(z) => {
            iso.set_prop(id, P_TZ, str_val(z.name()));
            Ok(PhpValue::Null)
        }
        None => {
            let ex = iso.create_exception(
                "DateInvalidTimeZoneException",
                &format!("DateTimeZone::__construct(): Unknown or bad timezone ({name})"),
                0,
            );
            Err(VmSignal::Throw(ex))
        }
    }
}

fn tz_get_name(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    Ok(iso.get_prop(id, P_TZ))
}

fn tz_get_offset(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let zone = Zone::parse(&iso.get_prop(id, P_TZ).to_php_string()).unwrap_or(Zone::UTC);
    let ts = match ctx.arg(0) {
        Some(PhpValue::Object(dt)) => read_dt(iso, *dt).ts,
        _ => now_ts().0,
    };
    Ok(PhpValue::Int(zone.offset_at(ts) as i64))
}

/// Parses an ISO 8601 duration (`P1Y2M3DT4H5M6S`, `P2W`).
fn parse_iso_duration(spec: &str) -> Option<Interval> {
    let body = spec.strip_prefix('P')?;
    let mut iv = Interval {
        y: 0,
        m: 0,
        d: 0,
        h: 0,
        i: 0,
        s: 0,
        f: 0.0,
        invert: false,
    };
    let mut in_time = false;
    let mut num = String::new();
    let mut any = false;
    for c in body.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            unit => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                any = true;
                match (unit, in_time) {
                    ('Y', false) => iv.y = n,
                    ('M', false) => iv.m = n,
                    ('W', false) => iv.d += n * 7,
                    ('D', false) => iv.d += n,
                    ('H', true) => iv.h = n,
                    ('M', true) => iv.i = n,
                    ('S', true) => iv.s = n,
                    _ => return None,
                }
            }
        }
    }
    (any && num.is_empty()).then_some(iv)
}

fn di_construct(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let spec = arg_str(iso, ctx, 0)?;
    match parse_iso_duration(&spec) {
        Some(iv) => {
            write_interval(iso, id, &iv, None);
            Ok(PhpValue::Null)
        }
        None => {
            let ex = iso.create_exception(
                "DateMalformedIntervalStringException",
                &format!("Unknown or bad format ({spec})"),
                0,
            );
            Err(VmSignal::Throw(ex))
        }
    }
}

fn di_create_from_date_string(
    iso: &mut RequestIsolate,
    _this: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let text = arg_str(iso, ctx, 0)?;
    let base = make_datetime(2000, 1, 1, 0, 0, 0).expect("valid base date");
    let Some(p) = parse_text(&text, base) else {
        return Ok(PhpValue::Bool(false));
    };
    let r = p.rel;
    let iv = Interval {
        y: r.y,
        m: r.m,
        d: r.d,
        h: r.h,
        i: r.i,
        s: r.s,
        f: 0.0,
        invert: false,
    };
    let id = iso.create_object("dateinterval")?;
    write_interval(iso, id, &iv, None);
    Ok(PhpValue::Object(id))
}

fn di_format(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let fmt = arg_str(iso, ctx, 0)?;
    let iv = read_interval(iso, id);
    let days = iso.get_prop(id, "days");
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('y') => out.push_str(&iv.y.to_string()),
            Some('Y') => out.push_str(&format!("{:04}", iv.y)),
            Some('m') => out.push_str(&iv.m.to_string()),
            Some('M') => out.push_str(&format!("{:02}", iv.m)),
            Some('d') => out.push_str(&iv.d.to_string()),
            Some('D') => out.push_str(&format!("{:02}", iv.d)),
            Some('h') => out.push_str(&iv.h.to_string()),
            Some('H') => out.push_str(&format!("{:02}", iv.h)),
            Some('i') => out.push_str(&iv.i.to_string()),
            Some('I') => out.push_str(&format!("{:02}", iv.i)),
            Some('s') => out.push_str(&iv.s.to_string()),
            Some('S') => out.push_str(&format!("{:02}", iv.s)),
            Some('f') => out.push_str(&((iv.f * 1e6) as i64).to_string()),
            Some('F') => out.push_str(&format!("{:06}", (iv.f * 1e6) as i64)),
            Some('a') => match days {
                PhpValue::Int(n) => out.push_str(&n.to_string()),
                _ => out.push_str("(unknown)"),
            },
            Some('R') => out.push(if iv.invert { '-' } else { '+' }),
            Some('r') => {
                if iv.invert {
                    out.push('-')
                }
            }
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    Ok(str_val(out))
}

fn dp_construct(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    iso.set_prop(id, "start", ctx.arg_or_null(0));
    iso.set_prop(id, "interval", ctx.arg_or_null(1));
    iso.set_prop(id, "end", ctx.arg_or_null(2));
    iso.set_prop(
        id,
        "\0exclude_start",
        PhpValue::Bool(arg_int(ctx, 3, 0) & 1 != 0),
    );
    Ok(PhpValue::Null)
}

fn dp_get_iterator(
    iso: &mut RequestIsolate,
    this_id: Option<ObjectId>,
    _ctx: &mut CallContext,
) -> NativeResult {
    let id = this(iso, this_id)?;
    let (PhpValue::Object(start), PhpValue::Object(iv_id)) =
        (iso.get_prop(id, "start"), iso.get_prop(id, "interval"))
    else {
        return Ok(PhpValue::empty_array());
    };
    let end_v = iso.get_prop(id, "end");
    let skip_first = iso.get_prop(id, "\0exclude_start").to_bool();
    let st = read_dt(iso, start);
    let iv = read_interval(iso, iv_id);
    let class = iso.object_class_lower(start);
    let (limit_ts, recurrences) = match end_v {
        PhpValue::Object(e) => (Some(read_dt(iso, e).ts), None),
        PhpValue::Int(n) => (None, Some(n.max(0) as usize + 1)),
        _ => (None, Some(1)),
    };
    let mut items = phc_value::PhpArray::new();
    let mut cur = st.zone.local(st.ts);
    let mut n = 0usize;
    let rel = Relative {
        y: iv.y,
        m: iv.m,
        d: iv.d,
        h: iv.h,
        i: iv.i,
        s: iv.s,
        ..Default::default()
    };
    while n < 10_000 {
        let ts = st.zone.to_ts(cur);
        if limit_ts.is_some_and(|l| ts >= l) || recurrences.is_some_and(|r| n >= r) {
            break;
        }
        if !(skip_first && n == 0) {
            let obj = new_dt(
                iso,
                &class,
                &DtState {
                    ts,
                    us: 0,
                    zone: st.zone,
                },
            )?;
            items.push(PhpValue::Object(obj));
        }
        n += 1;
        match apply_relative(cur, &rel) {
            Some(next) if next > cur => cur = next,
            _ => break,
        }
    }
    let it = iso.instantiate(
        "arrayiterator",
        vec![crate::arr_val(items)],
        Default::default(),
    )?;
    Ok(PhpValue::Object(it))
}

fn date_create_impl(iso: &mut RequestIsolate, ctx: &CallContext, class: &str) -> NativeResult {
    let text = match ctx.arg(0) {
        None | Some(PhpValue::Null) => "now".to_string(),
        Some(v) => v.to_php_string(),
    };
    let zone = match zone_from_arg(iso, ctx.arg(1)) {
        Some(z) => z,
        None => default_zone(iso),
    };
    let (now, now_us) = now_ts();
    match create_datetime(iso, &text, now, zone) {
        Some((ts, us, z)) => {
            let us = if text.trim().eq_ignore_ascii_case("now") {
                now_us
            } else {
                us
            };
            Ok(PhpValue::Object(new_dt(
                iso,
                class,
                &DtState {
                    ts,
                    us,
                    zone: z.unwrap_or(zone),
                },
            )?))
        }
        None => Ok(PhpValue::Bool(false)),
    }
}

fn date_create(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    date_create_impl(iso, ctx, "DateTime")
}

fn date_create_immutable(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    date_create_impl(iso, ctx, "DateTimeImmutable")
}

fn date_create_from_format_impl(
    iso: &mut RequestIsolate,
    ctx: &CallContext,
    class: &str,
) -> NativeResult {
    let fmt = arg_str(iso, ctx, 0)?;
    let text = arg_str(iso, ctx, 1)?;
    let zone = match zone_from_arg(iso, ctx.arg(2)) {
        Some(z) => z,
        None => default_zone(iso),
    };
    match parse_with_format(iso, &fmt, &text, zone) {
        Some((ts, us, z)) => Ok(PhpValue::Object(new_dt(
            iso,
            class,
            &DtState { ts, us, zone: z },
        )?)),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn date_create_from_format(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    date_create_from_format_impl(iso, ctx, "DateTime")
}

fn date_create_immutable_from_format(
    iso: &mut RequestIsolate,
    ctx: &mut CallContext,
) -> NativeResult {
    date_create_from_format_impl(iso, ctx, "DateTimeImmutable")
}

fn date_diff(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (Some(PhpValue::Object(a)), Some(PhpValue::Object(b))) =
        (ctx.arg(0).cloned(), ctx.arg(1).cloned())
    else {
        return Err(iso.throw_error(
            "TypeError",
            "date_diff(): Argument #1 ($baseObject) must be of type DateTimeInterface",
        ));
    };
    let (iv, days) = diff_states(&read_dt(iso, a), &read_dt(iso, b));
    let out = iso.create_object("dateinterval")?;
    write_interval(iso, out, &iv, Some(days));
    Ok(PhpValue::Object(out))
}

#[cfg(test)]
mod identifier_tests {
    #[test]
    fn country_identifiers_match_the_embedded_rules_version() {
        assert_eq!(
            tzdb_data::VERSION,
            "2026f",
            "Refresh country identifiers when updating timezone rules"
        );
        let mut names = std::collections::HashSet::new();
        for line in super::COUNTRY_ZONES
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let (country, name) = line.split_once('\t').unwrap();
            assert_eq!(country.len(), 2);
            assert!(
                tzdb_data::find_tz(name.as_bytes()).is_some(),
                "Unknown timezone {name}"
            );
            assert!(names.insert(name));
        }
    }
}
