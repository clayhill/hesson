//! The calendar. Dates are days since 1 January 1970 and times are seconds since then, both in
//! the Gregorian calendar, also for the time before it was introduced.
use crate::{error, Str};
use std::time::{SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
/// Years that can be calculated with. Far enough from where 64 bits end
const YEARS: std::ops::RangeInclusive<i64> = -1_000_000..=1_000_000;

pub(crate) fn since_epoch(t: SystemTime) -> (i64, i64) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
        Err(e) => {
            let d = e.duration();
            let n = d.subsec_nanos() as i64;
            if n == 0 { (-(d.as_secs() as i64), 0) } else { (-(d.as_secs() as i64) - 1, 1_000_000_000 - n) }
        }
    }
}
pub fn now() -> (i64, i64) {
    if let Some(t) = crate::replay::known(|| "now".into()) {
        return t;
    }
    crate::replay::keep(since_epoch(SystemTime::now()))
}
/// Seconds with a fraction, as whole seconds and nanoseconds
#[track_caller]
pub fn split(s: f64) -> (i64, i64) {
    // NaN is not in the range either
    if !(-1e14..=1e14).contains(&s) {
        error("ArgumentError", format!("{s} seconds is not a time"));
    }
    let whole = s.floor();
    carry(whole as i64, ((s - whole) * 1e9).round() as i64)
}
pub fn carry(secs: i64, nanos: i64) -> (i64, i64) {
    (secs + nanos.div_euclid(1_000_000_000), nanos.rem_euclid(1_000_000_000))
}

pub fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}
pub fn month_days(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + is_leap(y) as i64,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
/// The algorithm of Howard Hinnant, with years that start in March
fn to_days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - (m <= 2) as i64;
    let era = y.div_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let of_era = (y - era * 400) * 365 + (y - era * 400) / 4 - (y - era * 400) / 100 + of_year;
    era * 146_097 + of_era - 719_468
}
/// Year, month and day
pub fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let e = z.rem_euclid(146_097);
    let y = (e - e / 1460 + e / 36_524 - e / 146_096) / 365;
    let of_year = e - (365 * y + y / 4 - y / 100);
    let p = (5 * of_year + 2) / 153;
    let m = if p < 10 { p + 3 } else { p - 9 };
    (y + era * 400 + (m <= 2) as i64, m, of_year - (153 * p + 2) / 5 + 1)
}
/// The day of a date; -1 is the last day or month. None if there is no such date.
pub fn days(y: i64, m: i64, d: i64) -> Option<i64> {
    let m = if m < 0 { m + 13 } else { m };
    if !(1..=12).contains(&m) || !YEARS.contains(&y) {
        return None;
    }
    let n = month_days(y, m);
    let d = if d < 0 { d + n + 1 } else { d };
    (1..=n).contains(&d).then(|| to_days(y, m, d))
}
/// The same day some months later, or the last day of that month
#[track_caller]
pub fn add_months(from: i64, n: i64) -> i64 {
    let (y, m, d) = civil(from);
    let all = n.checked_add(y * 12 + m - 1).filter(|a| YEARS.contains(&(a / 12)));
    let Some(all) = all else { error("ArgumentError", format!("{n} months is too far")) };
    let (y, m) = (all.div_euclid(12), all.rem_euclid(12) + 1);
    to_days(y, m, d.min(month_days(y, m)))
}
/// 0 is Sunday
pub fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}
pub fn year_day(days: i64) -> i64 {
    days - to_days(civil(days).0, 1, 1) + 1
}
/// The ISO year and week: weeks start on Monday, and week 1 has the first Thursday
pub fn week(days: i64) -> (i64, i64) {
    let thursday = days - (weekday(days) + 6) % 7 + 3;
    (civil(thursday).0, (year_day(thursday) - 1) / 7 + 1)
}
pub fn week_date(y: i64, w: i64, d: i64) -> Option<i64> {
    let jan4 = days(y, 1, 4)?;
    let day = jan4 - (weekday(jan4) + 6) % 7 + (w - 1) * 7 + d - 1;
    ((1..=7).contains(&d) && week(day) == (y, w)).then_some(day)
}

#[cfg(unix)]
mod zone {
    use std::ffi::{c_char, c_int, c_long, CStr};

    /// `struct tm`, the same on Linux and macOS. The padding is for systems with a larger one
    #[repr(C)]
    struct Tm {
        parts: [c_int; 9],
        offset: c_long,
        name: *const c_char,
        _more: [u64; 4],
    }
    extern "C" {
        #[cfg_attr(target_os = "netbsd", link_name = "__localtime_r50")]
        fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
        #[cfg_attr(target_os = "netbsd", link_name = "__tzset50")]
        fn tzset();
    }
    /// Seconds east of Greenwich at a moment, and the name of the time zone
    pub fn at(t: i64) -> (i64, String) {
        let mut tm = Tm { parts: [0; 9], offset: 0, name: std::ptr::null(), _more: [0; 4] };
        // SAFETY: both pointers are valid during the call. The name belongs to the C library,
        // which keeps it until the time zone changes, and it is copied right away.
        unsafe {
            tzset();
            if localtime_r(&t, &mut tm).is_null() {
                return (0, "UTC".into());
            }
            let name = if tm.name.is_null() { String::new() } else { CStr::from_ptr(tm.name).to_string_lossy().into_owned() };
            #[allow(clippy::unnecessary_cast)]
            (tm.offset as i64, name)
        }
    }
}
#[cfg(windows)]
mod zone {
    use std::ffi::c_int;

    extern "C" {
        fn _localtime64_s(out: *mut [c_int; 9], t: *const i64) -> c_int;
    }
    pub fn at(t: i64) -> (i64, String) {
        let mut tm = [0; 9];
        // SAFETY: both pointers are valid during the call; nine numbers is all of `struct tm`
        if unsafe { _localtime64_s(&mut tm, &t) } != 0 {
            return (0, "UTC".into());
        }
        let [s, mi, h, d, m, y, ..] = tm.map(|n| n as i64);
        let offset = super::to_days(y + 1900, m + 1, d) * super::DAY + h * 3600 + mi * 60 + s - t;
        (offset, super::offset_text(offset, true))
    }
}

pub fn offset_at(t: i64) -> i64 {
    zone::at(t).0
}
pub fn zone_at(t: i64) -> Str {
    Str::from(zone::at(t).1)
}
/// The moment a local clock shows `local`. When the clock goes back that happens twice, and
/// this is the first; an hour that is skipped counts on from before.
pub fn from_local(local: i64) -> i64 {
    let (before, after) = (offset_at(local - DAY), offset_at(local + DAY));
    if offset_at(local - before) == before || offset_at(local - after) != after {
        local - before
    } else {
        local - after
    }
}

fn offset_text(o: i64, colon: bool) -> String {
    let (sign, a) = (if o < 0 { '-' } else { '+' }, o.abs());
    let s = if a % 60 == 0 { String::new() } else { format!("{}{:02}", if colon { ":" } else { "" }, a % 60) };
    format!("{sign}{:02}{}{:02}{s}", a / 3600, if colon { ":" } else { "" }, a / 60 % 60)
}
/// `+02:00`, `-0530`, `UTC` or `Z` in seconds
pub fn offset(text: &str) -> Option<i64> {
    if ["Z", "UTC", "GMT", "z"].contains(&text) {
        return Some(0);
    }
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let d: String = text[1..].chars().filter(|c| *c != ':').collect();
    if !matches!(d.len(), 2 | 4 | 6) || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |i: usize| d.get(i..i + 2).map_or(0, |s| s.parse::<i64>().unwrap());
    (n(0) < 24 && n(2) < 60 && n(4) < 60).then(|| sign * (n(0) * 3600 + n(2) * 60 + n(4)))
}

/// `strftime`. `secs` is what the clock shows, so with `offset` added already. An empty name
/// for the zone means that the offset is all there is.
#[track_caller]
pub fn format(secs: i64, nanos: i64, offset: i64, zone: &str, pattern: &str) -> Str {
    let mut out = String::new();
    write(&mut out, (secs, nanos, offset, zone), pattern);
    Str::from(out)
}

#[track_caller]
fn write(out: &mut String, t: (i64, i64, i64, &str), pattern: &str) {
    let (secs, nanos, offset, zone) = t;
    let (day, s) = (secs.div_euclid(DAY), secs.rem_euclid(DAY));
    let ((y, m, d), wday, yday) = (civil(day), weekday(day), year_day(day));
    let (h, mi, sec) = (s / 3600, s / 60 % 60, s % 60);
    let h12 = (h + 11) % 12 + 1;
    let mut it = pattern.chars().peekable();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut raw = String::from("%");
        let (mut pad, mut upper, mut swap, mut width, mut colon) = (None, false, false, None::<usize>, false);
        let c = loop {
            let Some(c) = it.next() else { error("ArgumentError", format!("`{raw}` at the end of a time format has no letter")) };
            raw.push(c);
            match c {
                '-' | '_' => pad = Some(c),
                '0' if width.is_none() => pad = Some('0'),
                '^' => upper = true,
                '#' => swap = true,
                ':' => colon = true,
                '0'..='9' => width = Some((width.unwrap_or(0) * 10 + c as usize - '0' as usize).min(1000)),
                c => break c,
            }
        };
        // A number with its usual width and filling
        let num = |n: i64, w: usize, fill: char| {
            let fill = match pad {
                Some('-') => return n.to_string(),
                Some('_') => ' ',
                Some(_) => '0',
                None => fill,
            };
            let w = width.unwrap_or(w);
            if fill == ' ' {
                format!("{n:>w$}")
            } else if n < 0 {
                format!("-{:0>1$}", -n, w.saturating_sub(1).max(4))
            } else {
                format!("{n:0>w$}")
            }
        };
        let sub = |p: &str| {
            let mut s = String::new();
            write(&mut s, t, p);
            s
        };
        let is_text = "aAbBhpPZcDFTRrvxXzn%t".contains(c);
        let mut s = match c {
            'Y' => num(y, 4, '0'),
            'C' => num(y.div_euclid(100), 2, '0'),
            'y' => num(y.rem_euclid(100), 2, '0'),
            'm' => num(m, 2, '0'),
            'B' => MONTHS[m as usize - 1].into(),
            'b' | 'h' => MONTHS[m as usize - 1][..3].into(),
            'd' => num(d, 2, '0'),
            'e' => num(d, 2, ' '),
            'j' => num(yday, 3, '0'),
            'H' => num(h, 2, '0'),
            'k' => num(h, 2, ' '),
            'I' => num(h12, 2, '0'),
            'l' => num(h12, 2, ' '),
            'M' => num(mi, 2, '0'),
            'S' => num(sec, 2, '0'),
            'L' | 'N' => {
                let w = width.take().unwrap_or(if c == 'L' { 3 } else { 9 });
                let all = format!("{nanos:09}");
                if w <= 9 { all[..w].into() } else { format!("{all:0<w$}") }
            }
            'z' => offset_text(offset, colon),
            'Z' => if zone.is_empty() { String::new() } else { zone.into() },
            'A' => DAYS[wday as usize].into(),
            'a' => DAYS[wday as usize][..3].into(),
            'u' => num((wday + 6) % 7 + 1, 1, '0'),
            'w' => num(wday, 1, '0'),
            'p' => match (h < 12, swap) {
                (true, false) => "AM".into(),
                (false, false) => "PM".into(),
                (true, true) => "am".into(),
                (false, true) => "pm".into(),
            },
            'P' => if h < 12 { "am".into() } else { "pm".into() },
            's' => num(secs - offset, 1, '0'),
            'G' => num(week(day).0, 4, '0'),
            'g' => num(week(day).0.rem_euclid(100), 2, '0'),
            'V' => num(week(day).1, 2, '0'),
            'U' => num((yday + 6 - wday) / 7, 2, '0'),
            'W' => num((yday + 6 - (wday + 6) % 7) / 7, 2, '0'),
            'F' => sub("%Y-%m-%d"),
            'T' | 'X' => sub("%H:%M:%S"),
            'D' | 'x' => sub("%m/%d/%y"),
            'R' => sub("%H:%M"),
            'r' => sub("%I:%M:%S %p"),
            'c' => sub("%a %b %e %H:%M:%S %Y"),
            'v' => sub("%e-%^b-%Y"),
            'n' => "\n".into(),
            't' => "\t".into(),
            '%' => "%".into(),
            // Ruby leaves these as they are, which hides the mistake
            _ => error("ArgumentError", format!("`{raw}` has no meaning in a time format")),
        };
        if upper || (swap && c != 'p') {
            s = s.to_uppercase();
        }
        if let (true, Some(w)) = (is_text, width) {
            let n = s.chars().count();
            let fill = if pad == Some('0') { "0" } else { " " };
            s.insert_str(0, &fill.repeat(w.saturating_sub(n)));
        }
        out.push_str(&s);
    }
}

/// What a text says about a moment
#[derive(Default)]
struct Found {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    year_day: Option<i64>,
    /// Hour, minute, second and nanoseconds
    clock: Option<(i64, i64, i64, i64)>,
    offset: Option<i64>,
}
/// Day, seconds on the clock, nanoseconds and offset
pub type Moment = (i64, i64, i64, Option<i64>);

impl Found {
    /// What is missing comes from `today`. A day without its month, for example, is an error
    fn moment(self, today: i64) -> Option<Moment> {
        let (y, m, _) = civil(today);
        let day = match (self.year, self.month, self.day, self.year_day) {
            (None, None, None, None) => {
                self.clock?;
                today
            }
            (y1, None, None, Some(n)) => {
                let first = days(y1.unwrap_or(y), 1, 1)?;
                (1..=365 + is_leap(y1.unwrap_or(y)) as i64).contains(&n).then_some(first + n - 1)?
            }
            (Some(y), m, d, _) => days(y, m.unwrap_or(1), d.unwrap_or(1))?,
            (None, Some(m), d, _) => days(y, m, d.unwrap_or(1))?,
            (None, None, Some(d), _) => days(y, m, d)?,
        };
        let (h, mi, s, n) = self.clock.unwrap_or((0, 0, 0, 0));
        // 24:00 is the end of the day, and a leap second counts as the next one
        if h > 24 || mi > 59 || s > 60 || (h == 24 && (mi, s, n) != (0, 0, 0)) {
            return None;
        }
        Some((day, h * 3600 + mi * 60 + s, n, self.offset))
    }
}

fn number(s: &str, max: usize) -> Option<(i64, usize)> {
    let n = s.bytes().take(max).take_while(|b| b.is_ascii_digit()).count();
    Some((s.get(..n)?.parse().ok()?, n))
}
fn nanos(digits: &str) -> i64 {
    format!("{:0<9}", &digits[..digits.len().min(9)]).parse().unwrap_or(0)
}
/// The number of a name, counted from 0, and its length. The first three letters are enough
fn name(s: &str, names: &[&str]) -> Option<(usize, usize)> {
    names.iter().enumerate().find_map(|(i, n)| {
        let fits = |len: usize| s.get(..len).is_some_and(|p| p.eq_ignore_ascii_case(&n[..len])) && !s[len..].starts_with(|c: char| c.is_alphabetic());
        [n.len(), 3].into_iter().find(|len| fits(*len)).map(|len| (i, len))
    })
}

/// Reads a time in one of the usual ways to write it. None if that fails. Something like
/// 03/04/2026 fails too, because it is not clear which one is the month.
pub fn parse(text: &str, today: i64) -> Option<Moment> {
    let mut f = Found::default();
    let mut s = text.trim();
    // 20261231 or 20261231T101500
    if let Some((n, 8)) = number(s, 9) {
        (f.year, f.month, f.day) = (Some(n / 10_000), Some(n / 100 % 100), Some(n % 100));
        s = &s[8..];
        if let Some((n, 6)) = s.strip_prefix('T').and_then(|s| number(s, 7)) {
            f.clock = Some((n / 10_000, n / 100 % 100, n % 100, 0));
            s = &s[7..];
        }
    }
    while let Some(c) = s.chars().next() {
        if c.is_whitespace() || c == ',' {
            s = &s[c.len_utf8()..];
            continue;
        }
        if let Some((a, n)) = number(s, 18) {
            let rest = &s[n..];
            if let Some((mi, k)) = rest.strip_prefix(':').and_then(|r| number(r, 2)).filter(|_| n <= 2) {
                let mut clock = (a, mi, 0, 0);
                s = &rest[1 + k..];
                if let Some((sec, k)) = s.strip_prefix(':').and_then(|r| number(r, 2)) {
                    clock.2 = sec;
                    s = &s[1 + k..];
                    if let Some(r) = s.strip_prefix(['.', ',']) {
                        let k = r.bytes().take_while(|b| b.is_ascii_digit()).count();
                        if k > 0 {
                            clock.3 = nanos(&r[..k]);
                            s = &r[k..];
                        }
                    }
                }
                let half = s.trim_start();
                if let Some(h) = half.get(..2).filter(|h| ["am", "pm"].contains(&h.to_lowercase().as_str())) {
                    if !(1..=12).contains(&clock.0) {
                        return None;
                    }
                    clock.0 = clock.0 % 12 + if h.eq_ignore_ascii_case("pm") { 12 } else { 0 };
                    s = &half[2..];
                }
                if f.clock.replace(clock).is_some() {
                    return None;
                }
                continue;
            }
            // 2026-12-31 and 2026/12/31, or 2026-12
            let sep = rest.chars().next().filter(|c| matches!(c, '-' | '/' | '.'));
            if let (4, Some(sep), None) = (n, sep, f.year) {
                let (m, k) = number(&rest[1..], 2)?;
                (f.year, f.month) = (Some(a), Some(m));
                s = &rest[1 + k..];
                if let Some((d, k)) = s.strip_prefix(sep).and_then(|r| number(r, 2)) {
                    f.day = Some(d);
                    s = &s[1 + k..];
                    // What separates the date from the time
                    if let Some(r) = s.strip_prefix(['T', 't']).filter(|r| r.starts_with(|c: char| c.is_ascii_digit())) {
                        s = r;
                    }
                }
                continue;
            }
            // 31.12.2026 has the day first everywhere, unlike 31/12/2026
            if let (Some('.'), 1 | 2, None) = (sep, n, f.day) {
                if let Some((m, k)) = number(&rest[1..], 2) {
                    let r = rest[1 + k..].strip_prefix('.')?;
                    let (y, l) = number(r, 5).filter(|y| y.1 == 4)?;
                    (f.year, f.month, f.day) = (Some(y), Some(m), Some(a));
                    s = &r[l..];
                    continue;
                }
            }
            s = rest;
            if n <= 2 && f.day.is_none() {
                f.day = Some(a);
                // 31st, or 31-Dec-2026
                s = ["st", "nd", "rd", "th", "-"].iter().find_map(|e| s.strip_prefix(e)).unwrap_or(s);
            } else if n == 4 && f.year.is_none() {
                f.year = Some(a);
            } else {
                return None;
            }
            continue;
        }
        if let Some((i, n)) = name(s, &MONTHS) {
            if f.month.replace(i as i64 + 1).is_some() {
                return None;
            }
            s = s[n..].trim_start_matches(['.', '-']);
            continue;
        }
        if let Some((_, n)) = name(s, &DAYS) {
            s = s[n..].trim_start_matches('.');
            continue;
        }
        // The offset comes after the time
        f.clock?;
        let n = s.find(char::is_whitespace).unwrap_or(s.len());
        if f.offset.replace(offset(&s[..n])?).is_some() {
            return None;
        }
        s = &s[n..];
    }
    // `31` or `2026` alone says too little
    if f.clock.is_none() && (f.month.is_none() || (f.day.is_none() && f.year.is_none())) {
        return None;
    }
    if f.month.is_none() && (f.day.is_some() || f.year.is_some()) {
        return None;
    }
    f.moment(today)
}

/// `strptime`: reads a time that is written as `pattern` says.
#[track_caller]
pub fn parse_as(text: &str, pattern: &str, today: i64) -> Option<Moment> {
    let mut f = Found::default();
    let (mut clock, mut half, mut seconds) = ([None; 4], None, None);
    let mut s = text;
    let full = pattern.replace("%F", "%Y-%m-%d").replace("%T", "%H:%M:%S").replace("%X", "%H:%M:%S").replace("%R", "%H:%M");
    let full = full.replace("%D", "%m/%d/%y").replace("%x", "%m/%d/%y").replace("%r", "%I:%M:%S %p").replace("%c", "%a %b %e %H:%M:%S %Y");
    let mut it = full.chars();
    while let Some(c) = it.next() {
        if c.is_whitespace() {
            s = s.trim_start();
            continue;
        }
        if c != '%' {
            s = s.strip_prefix(c)?;
            continue;
        }
        let mut c = it.next();
        while matches!(c, Some('-' | '_' | '^' | ':' | '0'..='9')) {
            c = it.next();
        }
        let Some(c) = c else { error("ArgumentError", "`%` at the end of a time format has no letter") };
        let mut num = |max: usize| {
            let (sign, r) = match s.strip_prefix('-') {
                Some(r) if c == 'Y' || c == 's' => (-1, r),
                _ => (1, s),
            };
            let r = if "ekl".contains(c) { r.trim_start() } else { r };
            let (n, k) = number(r, max)?;
            s = &r[k..];
            Some(sign * n)
        };
        match c {
            'Y' => f.year = Some(num(4)?),
            // As in Ruby, 69 is 1969 and 68 is 2068
            'y' => f.year = Some(num(2).map(|n| if n < 69 { 2000 + n } else { 1900 + n })?),
            'm' => f.month = Some(num(2)?),
            'd' | 'e' => f.day = Some(num(2)?),
            'j' => f.year_day = Some(num(3)?),
            'H' | 'k' => clock[0] = Some(num(2)?),
            'I' | 'l' => {
                clock[0] = Some(num(2).filter(|h| (1..=12).contains(h))? % 12);
                half = half.or(Some(0));
            }
            'M' => clock[1] = Some(num(2)?),
            'S' => clock[2] = Some(num(2)?),
            's' => seconds = Some(num(12)?),
            'L' | 'N' => {
                let k = s.bytes().take_while(|b| b.is_ascii_digit()).count();
                clock[3] = Some(nanos(s.get(..k).filter(|d| !d.is_empty())?));
                s = &s[k..];
            }
            'b' | 'B' | 'h' => {
                let (i, n) = name(s, &MONTHS)?;
                f.month = Some(i as i64 + 1);
                s = &s[n..];
            }
            'a' | 'A' => s = &s[name(s, &DAYS)?.1..],
            'p' | 'P' => {
                let h = s.get(..2)?.to_lowercase();
                half = Some(match h.as_str() {
                    "am" => 0,
                    "pm" => 12,
                    _ => return None,
                });
                s = &s[2..];
            }
            'z' | 'Z' => {
                let n = s.bytes().take_while(|b| b.is_ascii_alphanumeric() || b"+-:".contains(b)).count();
                f.offset = Some(offset(&s[..n])?);
                s = &s[n..];
            }
            '%' => s = s.strip_prefix('%')?,
            'n' | 't' => s = s.trim_start(),
            c => error("ArgumentError", format!("`%{c}` cannot be used to read a time")),
        }
    }
    if !s.is_empty() {
        return None;
    }
    if let Some(n) = seconds {
        return Some((n.div_euclid(DAY), n.rem_euclid(DAY), clock[3].unwrap_or(0), Some(0)));
    }
    if clock.iter().any(Option::is_some) {
        let [h, m, s, n] = clock.map(|c| c.unwrap_or(0));
        f.clock = Some((h + half.unwrap_or(0), m, s, n));
    }
    f.moment(today)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar() {
        let mut before = days(-801, 12, 31).unwrap();
        for y in -800..2800 {
            for m in 1..=12 {
                for d in 1..=month_days(y, m) {
                    let n = days(y, m, d).unwrap();
                    assert_eq!((n, civil(n)), (before + 1, (y, m, d)));
                    before = n;
                }
            }
        }
        assert_eq!(days(1970, 1, 1), Some(0));
        assert_eq!(days(2026, 2, -1), days(2026, 2, 28));
        assert_eq!(days(2026, 2, 29), None);
        assert_eq!(weekday(0), 4);
        assert_eq!((week(days(2027, 1, 1).unwrap()), week(days(2024, 12, 30).unwrap())), ((2026, 53), (2025, 1)));
        assert_eq!(civil(add_months(days(2024, 1, 31).unwrap(), 1)), (2024, 2, 29));
        assert_eq!(civil(add_months(days(2024, 1, 31).unwrap(), -2)), (2023, 11, 30));
    }

    #[test]
    fn reads_times() {
        let p = |s: &str| parse(s, days(2026, 5, 6).unwrap()).map(|(d, s, n, o)| (civil(d), s, n, o));
        let day = (2026, 12, 31);
        assert_eq!(p("2026-12-31"), Some((day, 0, 0, None)));
        assert_eq!(p("2026-12-31T10:15:30.25+02:00"), Some((day, 36_930, 250_000_000, Some(7200))));
        assert_eq!(p("2026-12-31 10:15:30 +0200"), Some((day, 36_930, 0, Some(7200))));
        assert_eq!(p("Thu, 31 Dec 2026 10:15:30 GMT"), Some((day, 36_930, 0, Some(0))));
        for s in ["31 December 2026", "Dec 31, 2026", "Dec 31st 2026", "31-Dec-2026", "31.12.2026", "20261231", "2026/12/31"] {
            assert_eq!(p(s), Some((day, 0, 0, None)), "{s}");
        }
        assert_eq!(p("20261231T101530Z"), Some((day, 36_930, 0, Some(0))));
        assert_eq!(p("3:05 pm"), Some(((2026, 5, 6), 54_300, 0, None)));
        for s in ["", "hello", "31/12/2026", "2026-13-01", "2026-02-30", "2026", "31", "25:00", "2026-12-31 10:15 10:20", "2026-12-31 noon", "é", "+02:00"] {
            assert_eq!(p(s), None, "{s}");
        }
        let q = |s: &str, f: &str| parse_as(s, f, 0).map(|(d, s, n, o)| (civil(d), s, n, o));
        assert_eq!(q("31/12/26 3:05 PM", "%d/%m/%y %I:%M %p"), Some((day, 54_300, 0, None)));
        assert_eq!(q("2026-365", "%Y-%j"), Some((day, 0, 0, None)));
        assert_eq!(q("2026-12-31x", "%F"), None);
    }

    #[test]
    fn offsets() {
        assert_eq!((offset("+02:00"), offset("-0530"), offset("Z"), offset("+2"), offset("CET")), (Some(7200), Some(-19_800), Some(0), None, None));
        for (s, n) in [(-1.5, (-2, 500_000_000)), (0.9999999999, (1, 0)), (1.25, (1, 250_000_000))] {
            assert_eq!(split(s), n);
        }
    }
}
