//! Understands times the way people write them: `10m`, `18:30`, `besok 08:00`, `senin 9:00`,
//! `25-12 07:00`, `tiap hari 07:00`, `tiap 2h`.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::civil::{Date, Time, Weekday};
use jiff::{ToSpan, Zoned};
use serde::{Deserialize, Serialize};

use crate::ctx::split_first;
use crate::util::{fmt_duration, parse_duration};

const DAYS: [(&str, Weekday); 7] = [
    ("senin", Weekday::Monday),
    ("selasa", Weekday::Tuesday),
    ("rabu", Weekday::Wednesday),
    ("kamis", Weekday::Thursday),
    ("jumat", Weekday::Friday),
    ("sabtu", Weekday::Saturday),
    ("minggu", Weekday::Sunday),
];

const MAX_SPAN: Duration = Duration::from_secs(20 * 366 * 86400);

pub const HELP: &str = "waktunya tidak dikenali. Contoh waktu: 10m, 1h30m, 18:30, besok 08:00, senin 9:00, 25-12 07:00, tiap hari 07:00, tiap senin 9:00, atau tiap 2h";

/// How something repeats. Times of day are in minutes since midnight.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Every {
    Secs(u64),
    Day(u16),
    /// Day of the week, 0 for Monday.
    Week(u8, u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct When {
    /// Seconds since 1970.
    pub at: i64,
    pub every: Option<Every>,
}

pub fn day_name(d: Weekday) -> &'static str {
    DAYS.iter().find(|x| x.1 == d).map_or("", |x| x.0)
}

fn day(s: &str) -> Option<Weekday> {
    let s = s.to_lowercase().replace('\'', "");
    DAYS.iter().find(|x| x.0 == s).map(|x| x.1)
}

/// `1h30m`; every part needs its unit, so that "5 menit" is not taken for 5 seconds.
fn span(s: &str) -> Option<Duration> {
    let mut total = Duration::ZERO;
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).filter(|n| *n > 0)?;
        let unit = rest[digits..].chars().next()?;
        let end = digits + unit.len_utf8();
        total = total.checked_add(parse_duration(&rest[..end])?)?;
        rest = &rest[end..];
    }
    // Far beyond any use, and safely within what times can hold.
    (!total.is_zero() && total <= MAX_SPAN).then_some(total)
}

/// `7:05`, `07.05`
fn clock(s: &str) -> Option<Time> {
    let (h, m) = s.split_once([':', '.'])?;
    if m.len() != 2 {
        return None;
    }
    Time::new(h.parse().ok()?, m.parse().ok()?, 0, 0).ok()
}

/// `2027-01-05`, `5-1-2027`, `5/1`; without a year the next time that date comes.
fn date(s: &str, today: Date) -> Option<Date> {
    let p: Vec<i16> = s.split(['-', '/']).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let small = |n: i16| i8::try_from(n).ok();
    match p[..] {
        [y, m, d] if y > 31 => Date::new(y, small(m)?, small(d)?).ok(),
        [d, m, y] => Date::new(y, small(m)?, small(d)?).ok(),
        [d, m] => {
            let this = Date::new(today.year(), small(m)?, small(d)?).ok()?;
            if this >= today {
                Some(this)
            } else {
                Date::new(today.year() + 1, small(m)?, small(d)?).ok()
            }
        }
        _ => None,
    }
}

fn minutes(t: Time) -> u16 {
    t.hour() as u16 * 60 + t.minute() as u16
}

fn time_of(m: u16) -> Time {
    Time::constant((m / 60 % 24) as i8, (m % 60) as i8, 0, 0)
}

fn at(d: Date, t: Time, now: &Zoned) -> Result<Zoned> {
    Ok(d.to_datetime(t).to_zoned(now.time_zone().clone())?)
}

impl Every {
    /// The first occurrence after `now`. For `Secs`, counted from `last`.
    pub fn next(self, last: i64, now: &Zoned) -> Result<i64> {
        let secs = now.timestamp().as_second();
        let on = |mut d: Date, step: i64, t: u16| -> Result<i64> {
            loop {
                let z = at(d, time_of(t), now)?;
                if z.timestamp().as_second() > secs {
                    return Ok(z.timestamp().as_second());
                }
                d = d.checked_add(step.days())?;
            }
        };
        match self {
            Self::Secs(n) => {
                let n = (n as i64).max(1);
                let missed = (secs - last).max(0) / n;
                Ok(last + (missed + 1) * n)
            }
            Self::Day(t) => on(now.date(), 1, t),
            Self::Week(d, t) => {
                let ahead = (d as i64 - now.weekday().to_monday_zero_offset() as i64).rem_euclid(7);
                on(now.date().checked_add(ahead.days())?, 7, t)
            }
        }
    }

    pub fn label(self) -> String {
        let hm = |t: u16| format!("{:02}:{:02}", t / 60, t % 60);
        match self {
            Self::Secs(n) => format!("tiap {}", fmt_duration(Duration::from_secs(n))),
            Self::Day(t) => format!("tiap hari {}", hm(t)),
            Self::Week(d, t) => format!("tiap {} {}", DAYS[d as usize % 7].0, hm(t)),
        }
    }
}

/// Reads a time from the start of `s` and returns what follows it.
pub fn parse<'a>(s: &'a str, now: &Zoned) -> Result<(When, &'a str)> {
    let (first, rest) = split_first(s);
    let word = first.to_lowercase();
    let secs = now.timestamp().as_second();

    if word == "tiap" || word == "setiap" {
        let (what, rest) = split_first(rest);
        if let Some(d) = span(what) {
            let n = d.as_secs();
            return Ok((When { at: secs + n as i64, every: Some(Every::Secs(n)) }, rest));
        }
        let (time, rest) = split_first(rest);
        let t = minutes(clock(time).context(HELP)?);
        let every = match day(what) {
            Some(d) => Every::Week(d.to_monday_zero_offset() as u8, t),
            None if what.eq_ignore_ascii_case("hari") => Every::Day(t),
            None => bail!(HELP),
        };
        return Ok((When { at: every.next(secs, now)?, every: Some(every) }, rest));
    }

    let once = |z: Zoned| When { at: z.timestamp().as_second(), every: None };
    if let Some(d) = span(&word) {
        let at = secs.checked_add(d.as_secs() as i64).context("waktu itu terlalu jauh")?;
        return Ok((When { at, every: None }, rest));
    }
    if let Some(t) = clock(&word) {
        let mut z = at(now.date(), t, now)?;
        if z <= *now {
            z = at(now.date().tomorrow()?, t, now)?;
        }
        return Ok((once(z), rest));
    }

    let today = now.date();
    let named = match word.as_str() {
        "besok" => Some(today.tomorrow()?),
        "lusa" => Some(today.checked_add(2.days())?),
        w => match day(w) {
            // "senin" on a Monday means next week.
            Some(d) => Some(today.nth_weekday(1, d)?),
            None => date(w, today),
        },
    };
    let d = named.context(HELP)?;
    let (next, after) = split_first(rest);
    let (t, rest) = match clock(next) {
        Some(t) => (t, after),
        None => (Time::constant(8, 0, 0, 0), rest),
    };
    let z = at(d, t, now)?;
    if z <= *now {
        bail!("waktu itu sudah lewat");
    }
    Ok((once(z), rest))
}

/// `hari ini 18:30`, `besok 08:00`, `Sen 05-01 09:00`
pub fn show(secs: i64, now: &Zoned) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(secs) else { return "?".into() };
    let z = ts.to_zoned(now.time_zone().clone());
    let time = z.strftime("%H:%M");
    if z.date() == now.date() {
        format!("hari ini {time}")
    } else if now.date().tomorrow().is_ok_and(|d| d == z.date()) {
        format!("besok {time}")
    } else {
        format!("{} {} {time}", day_name(z.weekday()), z.strftime("%d-%m-%Y"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Thursday.
    fn now() -> Zoned {
        "2026-12-31T22:46:30+07:00[Asia/Jakarta]".parse().unwrap()
    }

    fn p(s: &str) -> (String, Option<Every>, String) {
        let n = now();
        let (w, rest) = parse(s, &n).unwrap();
        let z = jiff::Timestamp::from_second(w.at).unwrap().to_zoned(n.time_zone().clone());
        (z.strftime("%Y-%m-%d %H:%M:%S").to_string(), w.every, rest.to_string())
    }

    #[test]
    fn once() {
        let t = |s| (p(s).0, p(s).2);
        assert_eq!(t("10m minum obat"), ("2026-12-31 22:56:30".into(), "minum obat".into()));
        assert_eq!(t("1h30m x").0, "2027-01-01 00:16:30");
        assert_eq!(t("23:00 a").0, "2026-12-31 23:00:00");
        assert_eq!(t("18.30 a").0, "2027-01-01 18:30:00");
        assert_eq!(t("besok rapat pagi"), ("2027-01-01 08:00:00".into(), "rapat pagi".into()));
        assert_eq!(t("lusa 9:15 a").0, "2027-01-02 09:15:00");
        assert_eq!(t("Jum'at 7:00 a").0, "2027-01-01 07:00:00");
        assert_eq!(t("kamis 7:00 a").0, "2027-01-07 07:00:00");
        assert_eq!(t("5-1 07:00 a").0, "2027-01-05 07:00:00");
        assert_eq!(t("2027-03-01 a").0, "2027-03-01 08:00:00");
        assert_eq!(t("1/2/2027 10:00").0, "2027-02-01 10:00:00");
        for bad in [
            "",
            "nanti makan",
            "5 menit",
            "25:00 a",
            "2020-01-01 a",
            "31-2 a",
            "10",
            "m",
            "99999999999999w a",
            "tiap 9999999999999999999s a",
        ] {
            assert!(parse(bad, &now()).is_err(), "{bad}");
        }
    }

    #[test]
    fn repeating() {
        let (at, every, rest) = p("tiap hari 07:00 olahraga");
        assert_eq!((at.as_str(), rest.as_str()), ("2027-01-01 07:00:00", "olahraga"));
        assert_eq!(every, Some(Every::Day(420)));
        assert_eq!(p("setiap kamis 23:00 a").0, "2026-12-31 23:00:00");
        assert_eq!(p("tiap kamis 9:00 a").0, "2027-01-07 09:00:00");
        assert_eq!(p("tiap 2h a").1, Some(Every::Secs(7200)));
        assert!(parse("tiap kapan 07:00", &now()).is_err());
        assert!(parse("tiap hari olahraga", &now()).is_err());

        // After a long pause: the next one, not all that were missed.
        let n = now().timestamp().as_second();
        assert_eq!(Every::Secs(600).next(n - 1500, &now()).unwrap(), n + 300);
        assert_eq!(Every::Secs(600).next(n, &now()).unwrap(), n + 600);
        assert_eq!(Every::Week(3, 540).label(), "tiap kamis 09:00");
    }

    #[test]
    fn showing() {
        let n = now();
        let s = |x: &str| show(parse(x, &n).unwrap().0.at, &n);
        assert_eq!(s("10m a"), "hari ini 22:56");
        assert_eq!(s("besok a"), "besok 08:00");
        assert_eq!(s("5-1 9:00 a"), "selasa 05-01-2027 09:00");
    }
}
