//! Reading a published calendar (iCalendar, RFC 5545: the "secret address in iCal format" of Google Calendar, Outlook's and Apple's
//! published links) for the Dock's calendar: what happens on which day (a Discord request, 2026-12-05: "Rustyfiles calendar sync with
//! Google calendar", read-only, no sign-in). Pure: the text in, the events and their days out; fetching is the caller's.
//!
//! What is read: VEVENTs with SUMMARY, LOCATION, DTSTART / DTEND (or DURATION), all-day or timed; RRULE with FREQ
//! DAILY / WEEKLY / MONTHLY / YEARLY, INTERVAL, COUNT, UNTIL, WKST, BYDAY ("the second Monday" and "the last Friday" too), BYMONTHDAY,
//! BYMONTH and BYSETPOS; RDATE and EXDATE; a RECURRENCE-ID that moves or changes one occurrence; STATUS:CANCELLED; time zones
//! the calendar describes (VTIMEZONE). Not read (yet): time zones by name only, but UTC (a TZID time without a description is taken as the
//! PC's own local time, which is right for most people's own calendars), BYYEARDAY, BYWEEKNO.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Weekday};
use std::sync::Arc;

/// When an event starts (or ends).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum When {
    /// A whole day (`VALUE=DATE`).
    Day(NaiveDate),
    /// A time of the PC's own clock (a floating time, or one with another TZID: see the module's notes).
    Local(NaiveDateTime),
    /// A UTC time (`...Z`, or a TZID that names UTC).
    Utc(NaiveDateTime),
    /// A time of a zone the calendar describes, and that zone's place in [`Event::zones`].
    Zoned(NaiveDateTime, usize),
}

impl When {
    /// The date as it is written: a UTC time's can be one before or after the PC's.
    fn date(self) -> NaiveDate {
        self.written().0
    }

    /// The date and time as they are written; `None` for the time of a whole day.
    fn written(self) -> (NaiveDate, Option<NaiveTime>) {
        match self {
            When::Day(d) => (d, None),
            When::Local(t) | When::Utc(t) | When::Zoned(t, _) => (t.date(), Some(t.time())),
        }
    }

    /// A zone's time as the time in UTC it is; any other as it was.
    fn unzoned(self, zones: &[Zone]) -> When {
        match self {
            When::Zoned(t, zone) => zones.get(zone).and_then(|z| z.utc(t)).map_or(When::Local(t), When::Utc),
            other => other,
        }
    }

    fn later(self, by: Duration) -> When {
        match self {
            When::Day(d) => When::Day(d + by),
            When::Local(t) => When::Local(t + by),
            When::Utc(t) => When::Utc(t + by),
            When::Zoned(t, zone) => When::Zoned(t + by, zone),
        }
    }

    /// The local date and time, with `offset_minutes` the PC's offset from UTC at a time in UTC; `None` for the time of a whole day.
    fn local(self, zones: &[Zone], offset_minutes: impl Fn(NaiveDateTime) -> i32) -> (NaiveDate, Option<NaiveTime>) {
        match self.unzoned(zones) {
            When::Utc(t) => {
                let l = t + Duration::minutes(i64::from(offset_minutes(t)));
                (l.date(), Some(l.time()))
            }
            other => other.written(),
        }
    }
}

/// A time zone as the calendar describes it (VTIMEZONE).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    name: String,
    /// When its clocks change, in order.
    changes: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    /// On the zone's own clock, as it was until then.
    at: NaiveDateTime,
    /// The offsets from UTC before and after it, in seconds.
    from: i32,
    to: i32,
}

impl Zone {
    /// The time in UTC when this zone's clock shows `t`. An hour that comes twice is the first one, and a time the clocks skip is read
    /// with the offset before the change (RFC 5545, 3.3.5).
    fn utc(&self, t: NaiveDateTime) -> Option<NaiveDateTime> {
        let begun = self.changes.partition_point(|c| c.at <= t);
        let offset = match begun.checked_sub(1) {
            None => self.changes.first()?.from,
            Some(i) => {
                let c = self.changes[i];
                let skipped = Duration::seconds(i64::from(c.to) - i64::from(c.from));
                if t - c.at < skipped { c.from } else { c.to }
            }
        };
        t.checked_sub_signed(Duration::seconds(i64::from(offset)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    /// When the series ends (UNTIL): the last time it may start at, or the last day, on the PC's own date ([`Rule::is_over`]).
    pub until: Option<When>,
    /// BYDAY: the days of the week, each with its place in the month (or in the year, for a yearly rule with no month): 2 is the
    /// second, -1 the last, 0 every one. Empty: the start's own.
    pub by_day: Vec<(i32, Weekday)>,
    /// BYMONTHDAY: the days of the month, a negative one counted from its end (-1: the last day). Empty: the start's own.
    pub by_month_day: Vec<i32>,
    /// BYMONTH, 1 to 12. Empty: the start's own month in a yearly rule, every month in the others.
    pub by_month: Vec<u32>,
    /// BYSETPOS: which of a period's days are kept, the way BYMONTHDAY counts. Empty: all of them.
    pub by_set_pos: Vec<i32>,
    /// WKST: the day a week begins on, which decides the weeks an "every other week" leaves out.
    pub week_start: Weekday,
}

impl Rule {
    /// Whether the series has ended before an occurrence that starts at `start`; `None` when UNTIL can only be read as a day, as not both
    /// of them are a time in UTC.
    fn is_over(&self, start: When, zones: &[Zone]) -> Option<bool> {
        match (self.until?, start.unzoned(zones)) {
            (When::Utc(until), When::Utc(start)) => Some(start > until),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub uid: String,
    pub summary: String,
    pub location: String,
    pub start: When,
    /// For a whole-day event: the day after its last (as DTEND says it); `None`: one day, or a timed event's own day.
    pub end_day: Option<NaiveDate>,
    /// When an event with a time ends, where the calendar says so: one over several days is on each of them.
    pub end: Option<When>,
    pub rule: Option<Rule>,
    /// Occurrences left out (EXDATE, and the ones a RECURRENCE-ID moved away).
    pub except: Vec<When>,
    /// The time zones its calendar describes, for the times written in one.
    pub zones: Arc<[Zone]>,
}

/// One day of an event in a range ([`occurrences`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub day: NaiveDate,
    /// The local start time; `None` for a whole-day event.
    pub time: Option<NaiveTime>,
    pub summary: String,
    pub location: String,
}

/// The longest stretch a whole-day event is shown over (a broken DTEND must not fill years).
const MAX_SPAN_DAYS: i64 = 366;
/// The most dates read from one RDATE line.
const MAX_ADDED: usize = 1_000;
/// The most steps a rule is followed for (a daily rule from 1990 still reaches today; a broken rule cannot run for ever).
const MAX_STEPS: u32 = 50_000;
/// The most time zones read from one calendar, and the most parts (STANDARD and DAYLIGHT) in all of them.
const MAX_ZONES: usize = 200;
const MAX_ZONE_PARTS: usize = 2_000;
/// The year the clock changes of a time zone are worked out to.
const ZONES_UNTIL: i32 = 2100;

/// The events of an iCalendar text. Lines that can't be read are skipped; an event without a start is left out.
pub fn parse(text: &str) -> Vec<Event> {
    let mut events = Vec::new();
    let mut moved: Vec<(String, When)> = Vec::new();
    // added dates by the index of their event: cloning the whole event per RDATE was the cost
    let mut extra: Vec<(usize, When)> = Vec::new();
    let mut cur: Option<Draft> = None;
    // the part of an event being passed over, by name: a reminder (VALARM) has a SUMMARY, a UID and a DURATION of its own, which
    // took the event's place (a reminder by mail named its event "Alarm notification")
    let mut inner: Option<String> = None;
    let lines: Vec<std::borrow::Cow<'_, str>> = unfold(text).collect();
    // (a zone can be described after the events that use it)
    let zones: Arc<[Zone]> = zones(&lines).into();
    for line in lines {
        let Some((name, params, value)) = split_property(&line) else { continue };
        // property names are read case-insensitively, as the old uppercasing read them
        let is = |n: &str| name.eq_ignore_ascii_case(n);
        match &mut cur {
            None if is("BEGIN") && value.eq_ignore_ascii_case("VEVENT") => cur = Some(Draft::default()),
            Some(_) if is("END") && value.eq_ignore_ascii_case("VEVENT") => {
                let d = cur.take().unwrap_or_default();
                inner = None;
                if d.cancelled {
                    // a cancelled occurrence of a series: that day goes
                    if let Some(day) = d.recurrence_id {
                        moved.push((d.uid.clone(), day));
                    }
                    continue;
                }
                if let Some(day) = d.recurrence_id {
                    moved.push((d.uid.clone(), day));
                }
                if let Some(start) = d.start {
                    events.push(Event {
                        uid: d.uid,
                        summary: d.summary,
                        location: d.location,
                        start,
                        end_day: d.end_day,
                        end: d.end,
                        // (an override is one occurrence, never a series of its own)
                        rule: if d.recurrence_id.is_some() { None } else { d.rule },
                        except: d.except,
                        zones: zones.clone(),
                    });
                    if d.recurrence_id.is_none() {
                        let at = events.len() - 1;
                        extra.extend(d.added.iter().map(|day| (at, *day)));
                    }
                }
            }
            Some(_) if is("END") && inner.as_ref().is_some_and(|part| value.eq_ignore_ascii_case(part)) => inner = None,
            Some(_) if inner.is_some() => {}
            Some(_) if is("BEGIN") && !value.eq_ignore_ascii_case("VEVENT") => inner = Some(value.to_string()),
            Some(d) => d.take(name, params, value, &zones),
            None => {}
        }
    }
    // Overrides and added dates are looked up by uid, not scanned for every event: a large
    // feed with many series and overrides was quadratic in several places here.
    let mut moved_by_uid: HashMap<&str, Vec<When>> = HashMap::new();
    let mut moved_set: HashMap<&str, HashSet<When>> = HashMap::new();
    for (uid, day) in &moved {
        moved_by_uid.entry(uid.as_str()).or_default().push(*day);
        moved_set.entry(uid.as_str()).or_default().insert(*day);
    }
    // the ones at another time than the series (a second meeting that day)
    let mut own_time: HashMap<String, HashSet<When>> = HashMap::new();
    for (at, day) in &extra {
        let e = &events[*at];
        if e.start.written().1 != day.written().1 {
            own_time.entry(e.uid.clone()).or_default().insert(*day);
        }
    }
    // each series' own exceptions as a set, for the added dates asked about below
    let mut except_set: HashMap<usize, HashSet<When>> = HashMap::new();
    for (at, _) in &extra {
        except_set.entry(*at).or_insert_with(|| events[*at].except.iter().copied().collect());
    }
    // the dates added to a series one by one (RDATE): each an event of its own, unless it was left out or moved, or the series has it
    let alone: Vec<Event> = extra
        .into_iter()
        .filter(|(at, day)| {
            let e = &events[*at];
            *day != e.start && !except_set[at].contains(day) && !moved_set.get(e.uid.as_str()).is_some_and(|m| m.contains(day))
        })
        .filter(|(at, added)| {
            let e = &events[*at];
            // A second meeting on a rule day is a duplicate only at the same time. Compare both as the calendar wrote them.
            let (first, time) = e.start.written();
            let (day, added_time) = added.written();
            time != added_time
                || !e.rule.as_ref().is_some_and(|r| {
                    let last = match r.is_over(*added, &e.zones) {
                        Some(true) => return false,
                        Some(false) => day,
                        None => r.until.map_or(day, |u| u.date().min(day)),
                    };
                    starts(first, r, last).contains(&day)
                })
        })
        .map(|(at, day)| events[at].moved_to(day))
        .collect();
    // the occurrences a RECURRENCE-ID replaced (or cancelled) leave their series
    for e in events.iter_mut().filter(|e| e.rule.is_some()) {
        if let Some(days) = moved_by_uid.get(e.uid.as_str()) {
            let mut have: HashSet<When> = e.except.iter().copied().collect();
            for day in days {
                if have.insert(*day) {
                    e.except.push(*day);
                }
            }
        }
    }
    // an exception for a time that was added by itself is about that one: the regular start of the same day stays. Any other exception
    // is about its day, whatever its time says: it can be written in UTC or as midnight while the series is not.
    for e in events.iter_mut().filter(|e| e.rule.is_some()) {
        if let Some(days) = own_time.get(e.uid.as_str()) {
            e.except.retain(|day| !days.contains(day));
        }
    }
    events.extend(alone);
    events
}

impl Event {
    /// The same event, once, beginning at `start`.
    fn moved_to(&self, start: When) -> Event {
        let naive = |w: When| {
            let (day, time) = w.written();
            day.and_time(time.unwrap_or(NaiveTime::MIN))
        };
        // (a date added in UTC to a series of another zone: both in UTC)
        let (from, end) = match (self.start, start) {
            (When::Zoned(..), When::Utc(_)) => (self.start.unzoned(&self.zones), self.end.map(|end| end.unzoned(&self.zones))),
            _ => (self.start, self.end),
        };
        let by = naive(start) - naive(from);
        let end = end.and_then(|end| match end {
            When::Day(d) => d.checked_add_signed(by).map(When::Day),
            When::Local(t) => t.checked_add_signed(by).map(When::Local),
            When::Utc(t) => t.checked_add_signed(by).map(When::Utc),
            When::Zoned(t, zone) => t.checked_add_signed(by).map(|t| When::Zoned(t, zone)),
        });
        Event { start, end, end_day: self.end_day.and_then(|d| d.checked_add_signed(by)), rule: None, except: Vec::new(), ..self.clone() }
    }
}

#[derive(Default)]
struct Draft {
    uid: String,
    summary: String,
    location: String,
    start: Option<When>,
    end_day: Option<NaiveDate>,
    end: Option<When>,
    duration_days: Option<i64>,
    /// The DURATION as a length of time, for an event with a time.
    duration: Option<Duration>,
    rule: Option<Rule>,
    except: Vec<When>,
    added: Vec<When>,
    recurrence_id: Option<When>,
    cancelled: bool,
}

impl Draft {
    fn take(&mut self, name: &str, params: &str, value: &str, zones: &[Zone]) {
        // the name as written, read case-insensitively without uppercasing it into a string
        let name = ["UID", "SUMMARY", "LOCATION", "STATUS", "DTSTART", "DTEND", "DURATION", "RRULE", "EXDATE", "RDATE", "RECURRENCE-ID"]
            .into_iter()
            .find(|n| name.eq_ignore_ascii_case(n))
            .unwrap_or("");
        match name {
            "UID" => self.uid = value.to_string(),
            "SUMMARY" => self.summary = unescape(value),
            "LOCATION" => self.location = unescape(value),
            "STATUS" => self.cancelled = value.eq_ignore_ascii_case("CANCELLED"),
            "DTSTART" => {
                self.start = when(params, value, zones);
                self.apply_duration();
            }
            "DTEND" => match when(params, value, zones) {
                Some(When::Day(d)) => self.end_day = Some(d),
                end => self.end = end,
            },
            "DURATION" => {
                self.duration_days = whole_days(value);
                self.duration = length(value);
                self.apply_duration();
            }
            "RRULE" => self.rule = rule(value),
            "EXDATE" => {
                for part in value.split(',') {
                    if let Some(w) = when(params, part, zones) {
                        self.except.push(w);
                    }
                }
            }
            // (a period, "start/end", begins at its start)
            "RDATE" => self.added.extend(value.split(',').take(MAX_ADDED).filter_map(|part| when(params, part.split('/').next()?, zones))),
            "RECURRENCE-ID" => self.recurrence_id = when(params, value, zones),
            _ => {}
        }
    }

    fn apply_duration(&mut self) {
        if let (Some(When::Day(d)), Some(n)) = (self.start, self.duration_days) {
            // a duration too big to name a day with is a broken feed's: the event keeps its own day
            self.end_day = Duration::try_days(n).and_then(|n| d.checked_add_signed(n));
        }
        // (an event has either an end or a duration)
        if let (Some(start), Some(n), None) = (self.start, self.duration, self.end) {
            self.end = match start {
                When::Day(_) => None,
                When::Local(t) => t.checked_add_signed(n).map(When::Local),
                When::Utc(t) => t.checked_add_signed(n).map(When::Utc),
                When::Zoned(t, zone) => t.checked_add_signed(n).map(|t| When::Zoned(t, zone)),
            };
        }
    }
}

/// The days in `from..=to` that the events fall on, in order of day and then time (whole-day events first). `offset_minutes`: the
/// PC's offset from UTC at a time in UTC, for the times written in UTC. (Asked for each of them: where the clocks change, July's is
/// not December's.)
pub fn occurrences(events: &[Event], from: NaiveDate, to: NaiveDate, offset_minutes: impl Fn(NaiveDateTime) -> i32) -> Vec<Occurrence> {
    let mut out = Vec::new();
    for e in events {
        // An event over before the range, or not begun by its end, is passed over by its dates as written: the offset takes time to ask
        // for, and a calendar has years of them. (Two days to spare: UTC's day is not always the PC's, nor is every day 24 hours.)
        let long = e.end_day.max(e.end.map(When::date)).map_or(0, |end| (end - e.start.date()).num_days().clamp(0, MAX_SPAN_DAYS));
        let last_start = e.rule.as_ref().map_or(Some(e.start), |r| r.until).map(When::date);
        // (UTC's day can be one before or after the PC's, and between two zones it can be two)
        let apart = Duration::days(if matches!(e.start, When::Zoned(..)) { 2 } else { 1 });
        if e.start.date() > to + apart || last_start.is_some_and(|day| day + Duration::days(long + 2) < from) {
            continue;
        }
        // how many days one occurrence covers (a whole-day event over several days)
        let span = |(first_day, time): (NaiveDate, Option<NaiveTime>), since: Duration| match (e.start, e.end_day) {
            (When::Day(s), Some(end)) => (end - s).num_days().clamp(1, MAX_SPAN_DAYS),
            _ => match e.end.map(|end| end.later(since).local(&e.zones, &offset_minutes)) {
                // (one shorter than a day is on the day it begins only: a party until 02:00 is not "all day" tomorrow; and one that ends at
                // midnight is not on the day that begins then)
                Some((end, at)) if end.and_time(at.unwrap_or(NaiveTime::MIN)) - first_day.and_time(time.unwrap_or(NaiveTime::MIN)) >= Duration::days(1) => {
                    ((end - first_day).num_days() + i64::from(at != Some(NaiveTime::MIN))).clamp(1, MAX_SPAN_DAYS)
                }
                _ => 1,
            },
        };
        let mut push = |since: Duration| {
            let (first_day, time) = e.start.later(since).local(&e.zones, &offset_minutes);
            for k in 0..span((first_day, time), since) {
                let day = first_day + Duration::days(k);
                if day >= from && day <= to {
                    // (the time it starts belongs to its first day)
                    out.push(Occurrence { day, time: time.filter(|_| k == 0), summary: e.summary.clone(), location: e.location.clone() });
                }
            }
        };
        match &e.rule {
            None if !e.except.contains(&e.start) => push(Duration::zero()),
            None => {},
            Some(r) => {
                // (a limit written in UTC is on the PC's own day, as the occurrences are: its UTC date can be the next one)
                let local_day = |w: When| w.local(&e.zones, &offset_minutes).0;
                // In a zone of the calendar's, one that names only a day, or a time of the same zone, is about the day there.
                let of_its_zone = |w: &When| match (e.start, *w) {
                    (When::Zoned(..), When::Day(_) | When::Local(_)) => true,
                    (When::Zoned(_, its), When::Zoned(_, zone)) => zone == its,
                    _ => false,
                };
                let (except_there, except): (Vec<When>, Vec<When>) = e.except.iter().copied().partition(of_its_zone);
                let except: Vec<NaiveDate> = except.into_iter().map(local_day).collect();
                // a series with years of exceptions is asked about every generated day
                let except_set: HashSet<NaiveDate> = if except.len() > 32 { except.iter().copied().collect() } else { HashSet::new() };
                let except_there_set: HashSet<NaiveDate> = if except_there.len() > 32 { except_there.iter().map(|w| w.date()).collect() } else { HashSet::new() };
                let until_there = r.until.filter(of_its_zone).map(When::date);
                let until = r.until.filter(|u| !of_its_zone(u)).map(local_day);
                let begins = e.start.local(&e.zones, &offset_minutes);
                // The rule of a series in UTC is about UTC's days (RFC 5545), but some calendars write the PC's own there. The start tells
                // which: it is the series' first day. (Where it fits both, as in Monday to Friday, the PC's.)
                let begins_on = |day: NaiveDate| !starts(day, r, day).is_empty();
                let first = match e.start {
                    When::Utc(t) if begins_on(t.date()) && !begins_on(begins.0) => t.date(),
                    When::Zoned(t, _) => t.date(),
                    _ => begins.0,
                };
                let last = until.map_or(to, |u| u.min(to)) + apart;
                // (nor is each one as many days long, where the clocks changed in between)
                let longest = Duration::days(span(begins, Duration::zero())) + apart;
                for day in starts_from(first, r, last, from - longest).into_iter().filter(|&day| day + longest >= from) {
                    let since = day - first;
                    if (if except_there_set.is_empty() { except_there.iter().any(|w| w.date() == day) } else { except_there_set.contains(&day) }) || until_there.is_some_and(|u| day > u) {
                        continue;
                    }
                    let start = e.start.later(since);
                    let on = local_day(start);
                    // (a series that was cut in two can end just before the second one begins, on the same day)
                    let over = r.is_over(start, &e.zones).unwrap_or_else(|| until.is_some_and(|u| on > u));
                    if !(if except_set.is_empty() { except.contains(&on) } else { except_set.contains(&on) }) && !over {
                        push(since);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| (a.day, a.time.is_some(), a.time).cmp(&(b.day, b.time.is_some(), b.time)));
    out
}

/// The starts of a rule's occurrences from `first`, up to `last` (or its COUNT).
fn starts(first: NaiveDate, r: &Rule, last: NaiveDate) -> Vec<NaiveDate> {
    starts_from(first, r, last, first)
}

/// The starts at or after `not_before`, up to `last`. A series that began years before the
/// range being shown used to generate every start from its first day and throw nearly all
/// of them away; the periods before the range are now skipped in one step of arithmetic.
/// A rule with a COUNT is generated from the start as before, since which occurrences the
/// count has already used is the whole question there. The step cap is kept: a series whose
/// range lies past it answers as it did.
fn starts_from(first: NaiveDate, r: &Rule, last: NaiveDate, not_before: NaiveDate) -> Vec<NaiveDate> {
    let mut out = Vec::new();
    let mut days = Vec::new();
    let interval = i64::from(r.interval.max(1));
    // with a COUNT every start from the first day counts, so none of them is left out here
    let not_before = if r.count.is_some() { first } else { not_before };
    let skip = if not_before > first {
        // whole periods between the first day and the range, less one period of slack so
        // the period the range begins in is always generated whole
        let periods = match r.freq {
            Freq::Daily => (not_before - first).num_days(),
            Freq::Weekly => {
                let back = Duration::days(i64::from(first.weekday().days_since(r.week_start)));
                ((not_before - (first - back)).num_days()) / 7
            }
            Freq::Monthly => i64::from(not_before.year() - first.year()) * 12 + i64::from(not_before.month()) - i64::from(first.month()),
            Freq::Yearly => i64::from(not_before.year() - first.year()),
        };
        (periods / interval - 1).max(0)
    } else {
        0
    };
    if skip >= i64::from(MAX_STEPS) {
        return out;
    }
    for step in skip..i64::from(MAX_STEPS) {
        days.clear();
        // (a step too big to name a day with is past any range, so the series is over)
        let Some(begin) = period(first, r, step * interval, &mut days) else { break };
        if begin > last {
            break;
        }
        for (i, &day) in days.iter().enumerate() {
            if day < first || day < not_before || !(r.by_set_pos.is_empty() || r.by_set_pos.iter().any(|&n| is_nth(n, i, days.len()))) {
                continue;
            }
            if day > last || r.count.is_some_and(|c| out.len() >= c as usize) {
                return out;
            }
            out.push(day);
        }
    }
    out
}

/// The `n`th day, week, month or year of a rule after the one `first` is in: the days its BY parts name there go into `days`, in
/// order (none in a month without a 31st), and its first day is given back; `None` when there is no such date.
fn period(first: NaiveDate, r: &Rule, n: i64, days: &mut Vec<NaiveDate>) -> Option<NaiveDate> {
    match r.freq {
        Freq::Daily => {
            let day = first.checked_add_signed(Duration::try_days(n)?)?;
            let kept = (r.by_day.is_empty() || r.by_day.iter().any(|&(_, w)| w == day.weekday())) && in_months(r, day) && on_month_days(r, day);
            days.extend(kept.then_some(day));
            Some(day)
        }
        Freq::Weekly => {
            let back = Duration::days(i64::from(first.weekday().days_since(r.week_start)));
            let week = first.checked_sub_signed(back)?.checked_add_signed(Duration::try_weeks(n)?)?;
            // (a place in the month means nothing in a week: "2MO" is Monday there)
            let named = |d: Weekday| if r.by_day.is_empty() { d == first.weekday() } else { r.by_day.iter().any(|&(_, w)| w == d) };
            days.extend(week.iter_days().take(7).filter(|d| named(d.weekday()) && in_months(r, *d)));
            Some(week)
        }
        Freq::Monthly => {
            let month = add_months(first.with_day(1)?, n)?;
            if in_months(r, month) {
                name_days(month, usize::from(month.num_days_in_month()), first, r, days);
            }
            Some(month)
        }
        Freq::Yearly => {
            let year = add_months(first.with_day(1)?.with_month(1)?, n.checked_mul(12)?)?;
            if r.by_month.is_empty() && !(r.by_day.is_empty() && r.by_month_day.is_empty()) {
                name_days(year, 365 + usize::from(year.leap_year()), first, r, days);
            } else {
                for m in (1..=12).filter(|m| if r.by_month.is_empty() { *m == first.month() } else { r.by_month.contains(m) }) {
                    let month = add_months(year, i64::from(m) - 1)?;
                    name_days(month, usize::from(month.num_days_in_month()), first, r, days);
                }
            }
            Some(year)
        }
    }
}

/// The days BYDAY and BYMONTHDAY name in the `len` days from `begin` (a month, or a year); the start's own day of that month when there
/// is neither.
fn name_days(begin: NaiveDate, len: usize, first: NaiveDate, r: &Rule, days: &mut Vec<NaiveDate>) {
    if r.by_day.is_empty() && r.by_month_day.is_empty() {
        // (nothing in a month without a 31st)
        days.extend(begin.with_day(first.day()));
        return;
    }
    for (i, d) in begin.iter_days().take(len).enumerate() {
        // how many of its day of the week come before it in these days, and after it
        let (before, after) = (i / 7, (len - 1 - i) / 7);
        let on_day = |&(n, w): &(i32, Weekday)| w == d.weekday() && (n == 0 || is_nth(n, before, before + 1 + after));
        if (r.by_day.is_empty() || r.by_day.iter().any(on_day)) && on_month_days(r, d) {
            days.push(d);
        }
    }
}

/// Is `i` (from 0) the `n`th of `len`, a negative `n` counted from the end?
fn is_nth(n: i32, i: usize, len: usize) -> bool {
    n.unsigned_abs() as usize == if n > 0 { i + 1 } else { len - i }
}

fn in_months(r: &Rule, d: NaiveDate) -> bool {
    r.by_month.is_empty() || r.by_month.contains(&d.month())
}

fn on_month_days(r: &Rule, d: NaiveDate) -> bool {
    r.by_month_day.is_empty() || r.by_month_day.iter().any(|&n| is_nth(n, d.day0() as usize, usize::from(d.num_days_in_month())))
}

/// The same day of the month `n` months later; `None` when that month has no such day.
fn add_months(d: NaiveDate, n: i64) -> Option<NaiveDate> {
    let total = n.checked_add(i64::from(d.year()) * 12 + i64::from(d.month0()))?;
    NaiveDate::from_ymd_opt(i32::try_from(total.div_euclid(12)).ok()?, total.rem_euclid(12) as u32 + 1, d.day())
}

/// Lines joined where the text folded them (a line that begins with a space or a tab goes on the one before).
/// A line that is not folded is borrowed from the text: a published calendar runs to megabytes
/// and is read again on a timer, so copying every line into its own string was most of the work.
fn unfold(text: &str) -> impl Iterator<Item = std::borrow::Cow<'_, str>> {
    let mut raw = text.split('\n').peekable();
    std::iter::from_fn(move || {
        let first = raw.next()?;
        let first = first.strip_suffix('\r').unwrap_or(first);
        let mut line: Option<String> = None;
        while let Some(next) = raw.peek() {
            let next = next.strip_suffix('\r').unwrap_or(next);
            let Some(rest) = next.strip_prefix([' ', '\t']) else { break };
            line.get_or_insert_with(|| first.to_string()).push_str(rest);
            raw.next();
        }
        Some(match line {
            Some(joined) => std::borrow::Cow::Owned(joined),
            None => std::borrow::Cow::Borrowed(first),
        })
    })
}

/// `NAME;PARAM=...;PARAM="a:b":VALUE` -> (the name, the params, the value), all borrowed.
/// The value starts at the first colon that is not inside quotes.
fn split_property<'a>(line: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let mut quoted = false;
    let colon = line.char_indices().find(|&(_, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ':' && !quoted
    })?;
    let (head, value) = (&line[..colon.0], &line[colon.0 + 1..]);
    let (name, params) = head.split_once(';').unwrap_or((head, ""));
    Some((name.trim(), params, value.trim()))
}

fn unescape(v: &str) -> String {
    if !v.contains('\\') {
        return v.to_string();
    }
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The zones a calendar describes: each a VTIMEZONE with the days its clocks change (STANDARD and DAYLIGHT).
fn zones(lines: &[std::borrow::Cow<'_, str>]) -> Vec<Zone> {
    #[derive(Default)]
    struct Part {
        start: Option<When>,
        added: Vec<When>,
        rule: Option<Rule>,
        from: Option<i32>,
        to: Option<i32>,
    }
    let mut out = Vec::new();
    let mut zone: Option<Zone> = None;
    let mut part: Option<Part> = None;
    let mut parts = 0;
    for line in lines {
        // (a calendar is mostly events, and they are not read here)
        if zone.is_none() && !line.get(..6).is_some_and(|name| name.eq_ignore_ascii_case("BEGIN:")) {
            continue;
        }
        let Some((name, params, value)) = split_property(line) else { continue };
        let name = ["BEGIN", "END", "TZID", "DTSTART", "RDATE", "RRULE", "TZOFFSETFROM", "TZOFFSETTO"]
            .into_iter()
            .find(|n| name.eq_ignore_ascii_case(n))
            .unwrap_or("");
        let is = |what: &str| value.eq_ignore_ascii_case(what);
        match (name, &mut zone, &mut part) {
            ("BEGIN", None, _) if is("VTIMEZONE") => zone = Some(Zone { name: String::new(), changes: Vec::new() }),
            ("END", Some(_), _) if is("VTIMEZONE") => {
                part = None;
                if let Some(mut z) = zone.take().filter(|z| !z.changes.is_empty()) {
                    z.changes.sort_by_key(|c| c.at);
                    out.push(z);
                }
                if out.len() >= MAX_ZONES || parts >= MAX_ZONE_PARTS {
                    break;
                }
            }
            ("TZID", Some(z), None) => z.name = value.to_string(),
            ("BEGIN", Some(_), _) if (is("STANDARD") || is("DAYLIGHT")) && parts < MAX_ZONE_PARTS => {
                part = Some(Part::default());
                parts += 1;
            }
            ("END", Some(z), Some(_)) if is("STANDARD") || is("DAYLIGHT") => {
                let p = part.take().unwrap_or_default();
                let (Some(When::Local(start)), Some(from), Some(to)) = (p.start, p.from, p.to) else { continue };
                let mut change = |at: NaiveDateTime| z.changes.push(Change { at, from, to });
                change(start);
                for w in p.added {
                    if let When::Local(t) = w {
                        change(t);
                    }
                }
                // (clocks change on one day a year, in a month the rule names: any other rule is a broken feed's)
                let one_day = |r: &Rule| r.freq == Freq::Yearly && (r.by_month.len() == 1 || r.by_day.is_empty() && r.by_month_day.is_empty());
                let Some(r) = p.rule.filter(one_day) else { continue };
                let last = NaiveDate::from_ymd_opt(ZONES_UNTIL, 12, 31).unwrap_or(start.date());
                // (and a broken one that names more of them must not fill the memory)
                let years = (ZONES_UNTIL - start.year()).max(0) as usize + 1;
                for day in starts(start.date(), &r, last).into_iter().take(years) {
                    let at = day.and_time(start.time());
                    // (its end is in UTC)
                    let over = match r.until {
                        Some(When::Utc(u)) => at - Duration::seconds(i64::from(from)) > u,
                        Some(u) => day > u.date(),
                        None => false,
                    };
                    if over {
                        break;
                    }
                    change(at);
                }
            }
            ("DTSTART", Some(_), Some(p)) => p.start = when(&params, &value, &[]),
            ("RDATE", Some(_), Some(p)) => p.added.extend(value.split(',').take(MAX_ADDED).filter_map(|t| when(&params, t, &[]))),
            ("RRULE", Some(_), Some(p)) => p.rule = rule(&value),
            ("TZOFFSETFROM", Some(_), Some(p)) => p.from = offset(&value),
            ("TZOFFSETTO", Some(_), Some(p)) => p.to = offset(&value),
            _ => {}
        }
    }
    out
}

/// "+0530" in seconds ("+053015" has some of its own).
fn offset(v: &str) -> Option<i32> {
    let (sign, digits) = match v.strip_prefix('-') {
        Some(d) => (-1, d),
        None => (1, v.strip_prefix('+').unwrap_or(v)),
    };
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let two = |at: usize| digits.get(at..at + 2).and_then(|n| n.parse::<i32>().ok()).unwrap_or(0);
    Some(sign * (two(0) * 3600 + two(2) * 60 + two(4)))
}

/// The name of the zone a time is written in (TZID).
fn zone_name(params: &str) -> Option<&str> {
    params.split(';').filter_map(|p| p.split_once('=')).find(|(k, _)| k.trim().eq_ignore_ascii_case("TZID")).map(|(_, zone)| zone.trim().trim_matches('"'))
}

fn when(params: &str, value: &str, zones: &[Zone]) -> Option<When> {
    let v = value.trim();
    let has = |needle: &str| params.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()));
    let date_only = has("VALUE=DATE") && !has("VALUE=DATE-TIME");
    if date_only || v.len() == 8 {
        // (the first eight bytes, when they end on a character: a broken value need not)
        return NaiveDate::parse_from_str(v.get(..8.min(v.len()))?, "%Y%m%d").ok().map(When::Day);
    }
    let (body, utc) = match v.strip_suffix(['Z', 'z']) {
        Some(b) => (b, true),
        // (some calendars name UTC in place of the `Z`)
        None => (v, zone_name(params).is_some_and(|zone| ["UTC", "Etc/UTC", "GMT"].iter().any(|z| zone.eq_ignore_ascii_case(z)))),
    };
    let t = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S").ok()?;
    if utc {
        return Some(When::Utc(t));
    }
    let zone = zone_name(params).and_then(|name| zones.iter().position(|z| z.name == name));
    Some(zone.map_or(When::Local(t), |zone| When::Zoned(t, zone)))
}

/// A DURATION in whole days (`P3D`, `P1W`); `None` for one with hours (a timed event's: its own day is enough).
fn whole_days(v: &str) -> Option<i64> {
    let v = v.trim().trim_start_matches('+');
    let body = v.strip_prefix('P')?;
    if body.contains('T') {
        return None;
    }
    if let Some(w) = body.strip_suffix('W') {
        return w.parse::<i64>().ok().and_then(|w| w.checked_mul(7));
    }
    body.strip_suffix('D')?.parse::<i64>().ok()
}

/// A DURATION as a length of time (`P1DT12H`, `PT90M`, `P1W`); `None` for one that can't be read or runs backwards.
fn length(v: &str) -> Option<Duration> {
    let mut rest = v.trim().trim_start_matches('+').strip_prefix('P')?;
    let mut sum = Duration::zero();
    let mut in_time = false;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('T') {
            (in_time, rest) = (true, r);
            continue;
        }
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let n: i64 = rest[..digits].parse().ok()?;
        let unit = match (rest.as_bytes()[digits], in_time) {
            (b'W', false) => Duration::try_weeks(n),
            (b'D', false) => Duration::try_days(n),
            (b'H', true) => Duration::try_hours(n),
            (b'M', true) => Duration::try_minutes(n),
            (b'S', true) => Duration::try_seconds(n),
            _ => None,
        }?;
        sum = sum.checked_add(&unit)?;
        rest = &rest[digits + 1..];
    }
    Some(sum)
}

fn rule(v: &str) -> Option<Rule> {
    let mut freq = None;
    let (mut interval, mut count, mut until, mut week_start) = (1u32, None, None, Weekday::Mon);
    let (mut by_day, mut by_month_day, mut by_month, mut by_set_pos) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut unread = false;
    for part in v.split(';') {
        // (some calendars close a rule with a ";", and a part that can't be read is no reason to lose the series)
        let Some((k, val)) = part.split_once('=') else { continue };
        match k.trim().to_ascii_uppercase().as_str() {
            "FREQ" => {
                freq = match val.trim().to_ascii_uppercase().as_str() {
                    "DAILY" => Some(Freq::Daily),
                    "WEEKLY" => Some(Freq::Weekly),
                    "MONTHLY" => Some(Freq::Monthly),
                    "YEARLY" => Some(Freq::Yearly),
                    // (HOURLY and the like are not shown on a calendar of days)
                    _ => None,
                }
            }
            "INTERVAL" => interval = val.trim().parse().unwrap_or(1),
            "COUNT" => count = val.trim().parse().ok(),
            "UNTIL" => until = when("", val, &[]),
            "WKST" => week_start = weekday(val.trim()).unwrap_or(Weekday::Mon),
            "BYDAY" => by_day = nth_weekdays(val),
            "BYMONTHDAY" => by_month_day = numbers(val, -31..=31),
            "BYMONTH" => by_month = numbers(val, 1..=12),
            "BYSETPOS" => by_set_pos = numbers(val, -366..=366),
            "BYYEARDAY" | "BYWEEKNO" => unread = true,
            _ => {}
        }
    }
    let freq = freq?;
    if unread && freq == Freq::Yearly {
        // (without the part that is not read, "the Monday of week 20" would be every Monday: such a rule keeps its start's own date)
        (by_day, by_month_day, by_month, by_set_pos) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    Some(Rule { freq, interval, count, until, by_day, by_month_day, by_month, by_set_pos, week_start })
}

/// The numbers of a list ("1,15,-1"), each once; what is not one, or is out of `range`, is left out. (Every day of a long series is
/// held against them, so a broken feed must not make the list long.)
fn numbers<T: std::str::FromStr + Ord>(list: &str, range: std::ops::RangeInclusive<T>) -> Vec<T> {
    let mut out: Vec<T> = list.split(',').filter_map(|n| n.trim().parse().ok()).filter(|n| range.contains(n)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The days of a BYDAY list, each once, as [`numbers`] does it: a year has no 54th Monday.
fn nth_weekdays(list: &str) -> Vec<(i32, Weekday)> {
    let mut out: Vec<(i32, Weekday)> = list.split(',').filter_map(|d| nth_weekday(d.trim())).filter(|(n, _)| (-53..=53).contains(n)).collect();
    out.sort_unstable_by_key(|(n, w)| (*n, w.num_days_from_monday()));
    out.dedup();
    out
}

/// "MO" is every Monday (0), "2MO" the second, "-1MO" the last.
fn nth_weekday(v: &str) -> Option<(i32, Weekday)> {
    let (n, day) = v.split_at_checked(v.len().checked_sub(2)?)?;
    Some((if n.is_empty() { 0 } else { n.parse().ok()? }, weekday(day)?))
}

fn weekday(v: &str) -> Option<Weekday> {
    Some(match v.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn days(occ: &[Occurrence]) -> Vec<NaiveDate> {
        occ.iter().map(|o| o.day).collect()
    }

    const CAL: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
BEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Dentist\\, Dr. Ay\r\nLOCATION:Erzincan\r\nDTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nSUMMARY:Holiday trip that has a long\r\n  name folded\r\nDTSTART;VALUE=DATE:20261210\r\nDTEND;VALUE=DATE:20261213\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nSUMMARY:Gym\r\nDTSTART;TZID=Europe/Istanbul:20261201T180000\r\nRRULE:FREQ=WEEKLY;BYDAY=TU,TH;UNTIL=20261231T000000Z\r\nEXDATE;TZID=Europe/Istanbul:20261208T180000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nSUMMARY:Gym (moved)\r\nRECURRENCE-ID;TZID=Europe/Istanbul:20261215T180000\r\nDTSTART;TZID=Europe/Istanbul:20261216T190000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:d\r\nSUMMARY:Birthday\r\nDTSTART;VALUE=DATE:19920229\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:e\r\nSUMMARY:Called off\r\nSTATUS:CANCELLED\r\nDTSTART:20261209T120000\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn lower_case_names_folded_lines_and_quoted_params_are_read() {
        let text = "begin:vevent\r\nuid:x\r\nsummary:A long name that was\r\n  folded over\r\nlocation:Room \"a:b\"\r\ndtstart;value=date:20261210\r\nbegin:valarm\r\nsummary:Alarm notification\r\nend:valarm\r\nend:vevent\r\n";
        let events = parse(text);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary, "A long name that was folded over");
        assert_eq!(events[0].start, When::Day(d(2026, 12, 10)));
    }

    #[test]
    fn an_old_series_is_shown_in_a_recent_range() {
        let text = "\
BEGIN:VEVENT\r\nUID:daily\r\nSUMMARY:Daily\r\nDTSTART;VALUE=DATE:19900101\r\nRRULE:FREQ=DAILY\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:weekly\r\nSUMMARY:Weekly\r\nDTSTART;VALUE=DATE:19900103\r\nRRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE,FR;WKST=SU\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:monthly\r\nSUMMARY:Monthly\r\nDTSTART;VALUE=DATE:19900109\r\nRRULE:FREQ=MONTHLY;BYDAY=2TU\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:yearly\r\nSUMMARY:Yearly\r\nDTSTART;VALUE=DATE:19920229\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:counted\r\nSUMMARY:Counted\r\nDTSTART;VALUE=DATE:20261201\r\nRRULE:FREQ=DAILY;COUNT=10\r\nEND:VEVENT\r\n";
        let events = parse(text);
        let jan = occurrences(&events, d(2027, 1, 1), d(2027, 1, 31), |_| 0);
        let of = |name: &str| jan.iter().filter(|o| o.summary == name).map(|o| o.day).collect::<Vec<_>>();
        assert_eq!(of("Daily").len(), 31);
        assert_eq!(of("Daily")[0], d(2027, 1, 1));
        // every other week from Wednesday 3 Jan 1990, Monday/Wednesday/Friday
        assert_eq!(of("Weekly"), [d(2027, 1, 1), d(2027, 1, 11), d(2027, 1, 13), d(2027, 1, 15), d(2027, 1, 25), d(2027, 1, 27), d(2027, 1, 29)]);
        // the second Tuesday of January 2027
        assert_eq!(of("Monthly"), [d(2027, 1, 12)]);
        assert!(of("Yearly").is_empty(), "29 February: not in 2027");
        assert!(of("Counted").is_empty(), "its ten days were in December");
        let feb = occurrences(&events, d(2028, 2, 1), d(2028, 2, 29), |_| 0);
        assert_eq!(feb.iter().filter(|o| o.summary == "Yearly").map(|o| o.day).collect::<Vec<_>>(), [d(2028, 2, 29)]);
    }

    #[test]
    fn many_overrides_and_added_dates_land_on_the_right_series() {
        let mut text = String::new();
        for i in 0..200 {
            text.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:s{i}\r\nSUMMARY:Series {i}\r\nDTSTART;VALUE=DATE:20261201\r\nRRULE:FREQ=DAILY;UNTIL=20261231\r\nRDATE;VALUE=DATE:20270105\r\nEXDATE;VALUE=DATE:20261203\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:s{i}\r\nSUMMARY:Series {i} moved\r\nRECURRENCE-ID;VALUE=DATE:20261202\r\nDTSTART;VALUE=DATE:20261220\r\nEND:VEVENT\r\n"
            ));
        }
        let events = parse(&text);
        let dec = occurrences(&events, d(2026, 12, 1), d(2027, 1, 31), |_| 0);
        let of = |name: &str| dec.iter().filter(|o| o.summary == name).map(|o| o.day).collect::<Vec<_>>();
        // the 2nd moved away, the 3rd excepted, the added 5 January present, the moved copy on the 20th
        let s7 = of("Series 7");
        assert!(!s7.contains(&d(2026, 12, 2)) && !s7.contains(&d(2026, 12, 3)));
        assert!(s7.contains(&d(2026, 12, 1)) && s7.contains(&d(2027, 1, 5)));
        assert_eq!(of("Series 7 moved"), [d(2026, 12, 20)]);
        assert_eq!(of("Series 199").len(), s7.len());
    }

    #[test]
    fn a_published_calendar_is_read_into_its_days() {
        let events = parse(CAL);
        assert_eq!(events.len(), 5, "the cancelled one is left out");
        let dec = occurrences(&events, d(2026, 12, 1), d(2026, 12, 31), |_| 180);
        let of = |name: &str| dec.iter().filter(|o| o.summary == name).map(|o| o.day).collect::<Vec<_>>();
        // UTC 09:00 is 12:00 at UTC+3, on the same day
        let dentist = dec.iter().find(|o| o.summary == "Dentist, Dr. Ay").unwrap();
        assert_eq!((dentist.day, dentist.time), (d(2026, 12, 7), NaiveTime::from_hms_opt(12, 0, 0)));
        assert_eq!(dentist.location, "Erzincan");
        // a whole-day event over three days (DTEND is the day after), its folded name joined
        assert_eq!(of("Holiday trip that has a long name folded"), [d(2026, 12, 10), d(2026, 12, 11), d(2026, 12, 12)]);
        // weekly on Tuesday and Thursday, the 8th left out, the 15th moved to the 16th
        assert_eq!(of("Gym"), [d(2026, 12, 1), d(2026, 12, 3), d(2026, 12, 10), d(2026, 12, 17), d(2026, 12, 22), d(2026, 12, 24), d(2026, 12, 29), d(2026, 12, 31)]);
        assert_eq!(of("Gym (moved)"), [d(2026, 12, 16)]);
        assert!(of("Birthday").is_empty(), "29 February: not in 2026");
        let feb = occurrences(&events, d(2028, 2, 1), d(2028, 2, 29), |_| 180);
        assert_eq!(days(&feb.iter().filter(|o| o.summary == "Birthday").cloned().collect::<Vec<_>>()), [d(2028, 2, 29)]);
    }

    #[test]
    fn whole_day_events_come_first_and_counts_and_intervals_hold() {
        let text = "BEGIN:VEVENT\nSUMMARY:late\nDTSTART:20261205T200000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:all day\nDTSTART;VALUE=DATE:20261205\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:early\nDTSTART:20261205T080000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:every other day, 3 times\nDTSTART;VALUE=DATE:20261201\nRRULE:FREQ=DAILY;INTERVAL=2;COUNT=3\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:monthly on the 31st\nDTSTART;VALUE=DATE:20260131\nRRULE:FREQ=MONTHLY\nEND:VEVENT\n";
        let events = parse(text);
        let day = occurrences(&events, d(2026, 12, 5), d(2026, 12, 5), |_| 0);
        let names: Vec<&str> = day.iter().map(|o| o.summary.as_str()).collect();
        assert_eq!(names, ["all day", "every other day, 3 times", "early", "late"]);
        let dec = occurrences(&events, d(2026, 12, 1), d(2026, 12, 31), |_| 0);
        assert_eq!(dec.iter().filter(|o| o.summary.starts_with("every")).map(|o| o.day).collect::<Vec<_>>(), [d(2026, 12, 1), d(2026, 12, 3), d(2026, 12, 5)]);
        let year = occurrences(&events, d(2026, 1, 1), d(2026, 12, 31), |_| 0);
        assert_eq!(year.iter().filter(|o| o.summary.starts_with("monthly")).count(), 7, "only the months with a 31st");
    }

    #[test]
    fn an_event_with_a_time_is_on_every_day_it_lasts() {
        let text = "BEGIN:VEVENT\nSUMMARY:fair\nDTSTART:20261204T090000\nDTEND:20261206T170000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:party\nDTSTART:20261210T200000\nDTEND:20261211T000000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:flight\nDTSTART:20261220T200000Z\nDTEND:20261220T223000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:night\nDTSTART:20261212T220000\nDTEND:20261213T020000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:camp\nDTSTART:20261201T180000\nDTEND:20261202T180000\nRRULE:FREQ=WEEKLY;COUNT=2\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:broken\nDTSTART:20261225T180000\nDTEND:20261224T100000\nEND:VEVENT\n";
        let events = parse(text);
        let of = |name: &str, offset: i32| {
            let all = occurrences(&events, d(2026, 12, 1), d(2026, 12, 31), |_| offset);
            all.into_iter().filter(|o| o.summary == name).map(|o| (o.day.day(), o.time.map(|t| t.format("%H:%M").to_string()))).collect::<Vec<_>>()
        };
        let at = |t: &str| Some(t.to_string());
        assert_eq!(of("fair", 0), [(4, at("09:00")), (5, None), (6, None)]);
        assert_eq!(of("party", 0), [(10, at("20:00"))], "it ends as the next day begins");
        assert_eq!(of("flight", 0), [(20, at("20:00"))]);
        assert_eq!(of("flight", 180), [(20, at("23:00"))], "past midnight on this PC, and still one evening");
        assert_eq!(of("night", 0), [(12, at("22:00"))]);
        assert_eq!(of("camp", 0), [(1, at("18:00")), (2, None), (8, at("18:00")), (9, None)]);
        assert_eq!(of("broken", 0), [(25, at("18:00"))]);
    }

    #[test]
    fn an_event_with_a_duration_is_on_every_day_it_lasts() {
        let event = |lines: &str| {
            let e = parse(&format!("BEGIN:VEVENT\nSUMMARY:x\n{lines}\nEND:VEVENT\n"));
            days(&occurrences(&e, d(2026, 12, 1), d(2026, 12, 31), |_| 0))
        };
        let three = [d(2026, 12, 4), d(2026, 12, 5), d(2026, 12, 6)];
        assert_eq!(event("DTSTART:20261204T180000\nDURATION:P1DT20H"), three);
        assert_eq!(event("DURATION:PT44H\nDTSTART:20261204T180000Z"), three, "in either order");
        assert_eq!(event("DTSTART:20261204T180000\nDURATION:P2D"), three);
        assert_eq!(event("DTSTART;VALUE=DATE:20261204\nDURATION:P3D"), three);
        for short in ["PT8H", "PT90M", "PT0S", "-P3D", "P", "P3", "PT", "P3H", "P99999999999999999999D", "P9223372036854775807D", "P€"] {
            assert_eq!(event(&format!("DTSTART:20261204T180000\nDURATION:{short}")), three[..1], "{short}");
        }
    }

    #[test]
    fn a_series_in_utc_skips_and_ends_on_the_pcs_own_days() {
        // daily at 21:00 on the PC's clock; at UTC-5 that is 02:00 UTC the next day, so its UTC limits name the day after
        let text = "BEGIN:VEVENT\nUID:w\nSUMMARY:Choir\nDTSTART;TZID=America/New_York:20261201T210000\n\
RRULE:FREQ=DAILY;UNTIL=20261206T045959Z\nEXDATE:20261203T020000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:w\nSUMMARY:Choir (moved)\nRECURRENCE-ID:20261204T020000Z\nDTSTART;TZID=America/New_York:20261210T210000\nEND:VEVENT\n";
        let dec = occurrences(&parse(text), d(2026, 12, 1), d(2026, 12, 31), |_| -300);
        let of = |name: &str| dec.iter().filter(|o| o.summary == name).map(|o| o.day).collect::<Vec<_>>();
        // the 2nd left out, the 3rd moved to the 10th, and the 5th the last (UNTIL is 23:59:59 that evening)
        assert_eq!(of("Choir"), [d(2026, 12, 1), d(2026, 12, 4), d(2026, 12, 5)]);
        assert_eq!(of("Choir (moved)"), [d(2026, 12, 10)]);
    }

    #[test]
    fn a_series_cut_in_two_is_on_the_day_of_the_cut_once() {
        // "this and all following" moved from 09:00 to 11:00 on the 19th: the first series ends a second before its own 09:00 there
        let text = format!(
            "{NEW_YORK}\
BEGIN:VEVENT\nUID:a\nSUMMARY:standup\nDTSTART;TZID=America/New_York:20270105T090000\nRRULE:FREQ=WEEKLY;UNTIL=20270119T135959Z\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:b\nSUMMARY:standup\nDTSTART;TZID=America/New_York:20270119T110000\nRRULE:FREQ=WEEKLY;COUNT=2\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:call\nDTSTART:20270105T140000Z\nRRULE:FREQ=WEEKLY;UNTIL=20270119T135959Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:lunch\nDTSTART;TZID=America/New_York:20270105T120000\nRRULE:FREQ=WEEKLY;UNTIL=20270119T170000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:review\nDTSTART;TZID=America/New_York:20270105T150000\nRRULE:FREQ=WEEKLY;UNTIL=20270119T045959Z\nEND:VEVENT\n"
        );
        let events = parse(&text);
        // the same in New York and in Tokyo, where the 18th at 23:59:59 is already the afternoon of the 19th
        for (offset, next_day) in [(-300, 0), (540, 1)] {
            let jan = occurrences(&events, d(2027, 1, 1), d(2027, 1, 31), |_| offset);
            let of = |name: &str| jan.iter().filter(|o| o.summary == name).map(|o| (o.day.day(), o.time.unwrap().format("%H:%M").to_string())).collect::<Vec<_>>();
            let (nine, eleven) = if offset < 0 { ("09:00", "11:00") } else { ("23:00", "01:00") };
            let at = |day: u32, t: &str| (day, t.to_string());
            assert_eq!(of("standup"), [at(5, nine), at(12, nine), at(19 + next_day, eleven), at(26 + next_day, eleven)], "{offset}");
            assert_eq!(of("call"), [at(5, nine), at(12, nine)], "{offset}");
            assert_eq!(of("lunch").len(), 3, "the last one starts just then, {offset}");
            assert_eq!(of("review").len(), 2, "{offset}");
        }
    }

    #[test]
    fn a_date_added_around_the_end_of_a_series_is_there_once() {
        // daily at 09:00 in New York, to the 7th: the 7th is added too, which the series has, and the 8th, which it has not any more
        for until in ["20270107T140000Z", "20270108T135959Z"] {
            let text = format!(
                "{NEW_YORK}BEGIN:VEVENT\nSUMMARY:x\nDTSTART;TZID=America/New_York:20270105T090000\nRRULE:FREQ=DAILY;UNTIL={until}\n\
RDATE;TZID=America/New_York:20270107T090000,20270108T090000\nEND:VEVENT\n"
            );
            let jan = occurrences(&parse(&text), d(2027, 1, 1), d(2027, 1, 31), |_| -300);
            assert_eq!(days(&jan), [d(2027, 1, 5), d(2027, 1, 6), d(2027, 1, 7), d(2027, 1, 8)], "{until}");
        }
    }

    #[test]
    fn a_time_in_utc_is_on_the_clock_of_its_own_season() {
        // a PC in Madrid: UTC+1, and UTC+2 from the last Sunday of March to the last one of October
        let madrid = |t: NaiveDateTime| if t.date() >= d(2027, 3, 28) && t.date() < d(2027, 10, 31) { 120 } else { 60 };
        let text = "BEGIN:VEVENT\nSUMMARY:winter\nDTSTART:20270115T090000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:summer\nDTSTART:20270715T080000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:night\nDTSTART:20270715T221500Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:call\nDTSTART:20270317T223000Z\nDTEND:20270317T224500Z\nRRULE:FREQ=WEEKLY;BYDAY=WE;UNTIL=20270414T223000Z\nEXDATE:20270407T223000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:party\nDTSTART:20270320T213000Z\nDTEND:20270321T223000Z\nRRULE:FREQ=WEEKLY;COUNT=3\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:choir\nDTSTART;TZID=Europe/Madrid:20270701T003000\nRRULE:FREQ=DAILY;UNTIL=20270703T223000Z\nEXDATE:20270701T223000Z\nEND:VEVENT\n";
        let events = parse(text);
        let year = occurrences(&events, d(2027, 1, 1), d(2027, 12, 31), madrid);
        let of = |name: &str| year.iter().filter(|o| o.summary == name).map(|o| (o.day, o.time.unwrap().format("%H:%M").to_string())).collect::<Vec<_>>();
        let at = |m: u32, day: u32, t: &str| (d(2027, m, day), t.to_string());
        assert_eq!(of("winter"), [at(1, 15, "10:00")]);
        assert_eq!(of("summer"), [at(7, 15, "10:00")]);
        assert_eq!(of("night"), [at(7, 16, "00:15")]);
        // every Wednesday at 22:30 UTC, which is Thursday here from the 31st of March on; the one of the 7th of April left out
        assert_eq!(of("call"), [at(3, 17, "23:30"), at(3, 24, "23:30"), at(4, 1, "00:30"), at(4, 15, "00:30")]);
        // from Saturday to Sunday 23:30, and to Monday 00:30 once the clocks have changed
        let party: Vec<_> = year.iter().filter(|o| o.summary == "party").map(|o| o.day).collect();
        assert_eq!(party, [d(2027, 3, 20), d(2027, 3, 21), d(2027, 3, 27), d(2027, 3, 28), d(2027, 3, 29), d(2027, 4, 3), d(2027, 4, 4), d(2027, 4, 5)]);
        // 22:30 UTC on the 1st is the 2nd here, and on the 3rd the 4th
        assert_eq!(of("choir"), [at(7, 1, "00:30"), at(7, 3, "00:30"), at(7, 4, "00:30")]);
        // the day alone, as the panel asks for it
        let days_with_call = |day: NaiveDate| occurrences(&events, day, day, madrid).iter().filter(|o| o.summary == "call").count();
        assert_eq!([d(2027, 3, 31), d(2027, 4, 1), d(2027, 4, 8), d(2027, 4, 15)].map(days_with_call), [0, 1, 0, 1]);
    }

    /// A zone as calendars describe it, at UTC-5 and at UTC-4 from the second Sunday of March to the first one of November.
    const NEW_YORK: &str = "BEGIN:VTIMEZONE\nTZID:America/New_York\n\
BEGIN:DAYLIGHT\nTZOFFSETFROM:-0500\nTZOFFSETTO:-0400\nDTSTART:20070311T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\nEND:DAYLIGHT\n\
BEGIN:STANDARD\nTZOFFSETFROM:-0400\nTZOFFSETTO:-0500\nDTSTART:20071104T020000\nRRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\nEND:STANDARD\nEND:VTIMEZONE\n";

    #[test]
    fn a_time_of_a_zone_the_calendar_describes_is_on_the_pcs_clock() {
        // a PC in Berlin: UTC+1, and UTC+2 from the last Sunday of March to the last one of October
        let berlin = |t: NaiveDateTime| if t.date() >= d(2027, 3, 28) && t.date() < d(2027, 10, 31) { 120 } else { 60 };
        let events = "BEGIN:VEVENT\nSUMMARY:review\nDTSTART;TZID=America/New_York:20270115T090000\nDTEND;TZID=America/New_York:20270115T100000\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:s\nSUMMARY:standup\nDTSTART;TZID=\"America/New_York\":20270302T090000\nRRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20270413T130000Z\n\
EXDATE;TZID=America/New_York:20270309T090000\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:s\nSUMMARY:standup (moved)\nRECURRENCE-ID;TZID=America/New_York:20270406T090000\nDTSTART;TZID=America/New_York:20270407T110000\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:show\nDTSTART;TZID=America/New_York:20270501T200000\nRRULE:FREQ=WEEKLY;BYDAY=SA;UNTIL=20270522\nEXDATE;VALUE=DATE:20270508\nEND:VEVENT\n\
BEGIN:VEVENT\nSUMMARY:nowhere\nDTSTART;TZID=Somewhere/Else:20270115T090000\nEND:VEVENT\n";
        let at = |m: u32, day: u32, t: &str| (d(2027, m, day), t.to_string());
        // (the description can come after the events too)
        for text in [format!("{NEW_YORK}{events}"), format!("{events}{NEW_YORK}")] {
            let year = occurrences(&parse(&text), d(2027, 1, 1), d(2027, 12, 31), berlin);
            let of = |name: &str| year.iter().filter(|o| o.summary == name).map(|o| (o.day, o.time.unwrap().format("%H:%M").to_string())).collect::<Vec<_>>();
            assert_eq!(of("review"), [at(1, 15, "15:00")]);
            // New York's clocks change two weeks before Berlin's; the 9th is left out and the 6th of April moved
            assert_eq!(of("standup"), [at(3, 2, "15:00"), at(3, 16, "14:00"), at(3, 23, "14:00"), at(3, 30, "15:00"), at(4, 13, "15:00")]);
            assert_eq!(of("standup (moved)"), [at(4, 7, "17:00")]);
            // on Sunday here, and its days are still New York's Saturdays
            assert_eq!(of("show"), [at(5, 2, "02:00"), at(5, 16, "02:00"), at(5, 23, "02:00")]);
            assert_eq!(of("nowhere"), [at(1, 15, "09:00")], "a zone nobody describes is the PC's own");
        }
    }

    #[test]
    fn an_hour_the_clocks_skip_or_repeat_has_one_time_in_utc() {
        let all = zones(&unfold(NEW_YORK).collect::<Vec<_>>());
        let utc = |m: u32, day: u32, h: u32, min: u32| all[0].utc(d(2027, m, day).and_hms_opt(h, min, 0).unwrap()).unwrap().format("%d %H:%M").to_string();
        assert_eq!(utc(3, 14, 1, 59), "14 06:59");
        assert_eq!(utc(3, 14, 2, 30), "14 07:30", "no clock shows it: as before the change");
        assert_eq!(utc(3, 14, 3, 0), "14 07:00");
        assert_eq!(utc(11, 7, 1, 30), "07 05:30", "the first of the two");
        assert_eq!(utc(11, 7, 2, 0), "07 07:00");
        assert_eq!((offset("+0530"), offset("-0330"), offset("+001530")), (Some(19_800), Some(-12_600), Some(930)));
        for broken in ["", "+", "5", "+5:30", "+€0", "05300"] {
            assert_eq!(offset(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_time_whose_zone_is_named_utc_is_a_time_in_utc() {
        let at = |start: &str| {
            let text = format!("BEGIN:VEVENT\nSUMMARY:call\nDTSTART{start}\nEND:VEVENT\n");
            occurrences(&parse(&text), d(2026, 12, 1), d(2026, 12, 31), |_| 120).into_iter().map(|o| (o.day.day(), o.time.unwrap().format("%H:%M").to_string())).collect::<Vec<_>>()
        };
        let here = [(9, "00:30".to_string())];
        for zone in ["UTC", "Etc/UTC", "GMT", "\"UTC\""] {
            assert_eq!(at(&format!(";TZID={zone}:20261208T223000")), here, "{zone}");
        }
        assert_eq!(at(";VALUE=DATE-TIME;TZID=UTC:20261208T223000"), here);
        assert_eq!(at(":20261208T223000Z"), here);
        // another zone is still taken as the PC's own
        assert_eq!(at(";TZID=Europe/Sofia:20261208T223000"), [(8, "22:30".to_string())]);
    }

    #[test]
    fn a_series_in_utc_goes_by_the_day_its_rule_names() {
        let on = |rule: &str, to: NaiveDate| {
            let text = format!("BEGIN:VEVENT\nSUMMARY:x\nDTSTART:20261208T020000Z\nRRULE:{rule}\nEND:VEVENT\n");
            let got = occurrences(&parse(&text), d(2026, 12, 1), to, |_| -300);
            assert!(got.iter().all(|o| o.time == NaiveTime::from_hms_opt(21, 0, 0)), "{rule}");
            days(&got)
        };
        // Mondays at 21:00 at UTC-5, which are Tuesdays at 02:00 in UTC: the rule should say so, and some calendars write Monday
        for day in ["TU", "MO"] {
            assert_eq!(on(&format!("FREQ=WEEKLY;BYDAY={day};COUNT=3"), d(2026, 12, 31)), [d(2026, 12, 7), d(2026, 12, 14), d(2026, 12, 21)], "{day}");
        }
        // the 7th is the first Monday of December, and the 8th the second Tuesday: the place in the month counts too
        assert_eq!(on("FREQ=MONTHLY;BYDAY=2TU", d(2027, 1, 31)), [d(2026, 12, 7), d(2027, 1, 11)]);
        assert_eq!(on("FREQ=MONTHLY;BYDAY=MO,TU;BYSETPOS=2", d(2027, 1, 31)), [d(2026, 12, 7), d(2027, 1, 5)]);
        // a rule that fits both days stays on the PC's
        let week = [7, 8, 9, 10, 11, 14].map(|day| d(2026, 12, day));
        assert_eq!(on("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;COUNT=6", d(2026, 12, 31)), week);
    }

    #[test]
    fn only_what_is_near_the_range_asks_for_the_offset() {
        // (on Windows each answer takes tens of microseconds, and the panel reads the events again at every frame)
        let mut text = String::new();
        for year in 2000..2050 {
            text += &format!("BEGIN:VEVENT\nDTSTART:{year}1208T100000Z\nDTEND:{year}1208T110000Z\nEND:VEVENT\n");
            text += &format!("BEGIN:VEVENT\nDTSTART:{year}0201T100000Z\nRRULE:FREQ=DAILY;UNTIL={year}0301T100000Z\nEND:VEVENT\n");
        }
        let asked = std::cell::Cell::new(0);
        let dec = occurrences(&parse(&text), d(2026, 12, 1), d(2026, 12, 31), |_| {
            asked.set(asked.get() + 1);
            60
        });
        assert_eq!(days(&dec), [d(2026, 12, 8)]);
        assert_eq!(asked.get(), 2, "its start and its end");
    }

    #[test]
    fn a_reminder_in_an_event_leaves_the_events_own_texts() {
        // a reminder by mail has to have a SUMMARY (RFC 5545, 3.6.6); others carry a UID, and a DURATION for how long they repeat
        let text = "BEGIN:VEVENT\nUID:g\nSUMMARY:Dentist\nDTSTART;VALUE=DATE:20261201\nRRULE:FREQ=WEEKLY;COUNT=3\n\
BEGIN:VALARM\nACTION:EMAIL\nUID:reminder-1\nSUMMARY:Alarm notification\nDESCRIPTION:This is an event reminder\nTRIGGER:-P1D\nREPEAT:2\nDURATION:P2D\nEND:VALARM\n\
LOCATION:Erzincan\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:g\nSUMMARY:Dentist (moved)\nRECURRENCE-ID;VALUE=DATE:20261208\nDTSTART;VALUE=DATE:20261209\nEND:VEVENT\n";
        let dec = occurrences(&parse(text), d(2026, 12, 1), d(2026, 12, 31), |_| 0);
        let got: Vec<(NaiveDate, &str, &str)> = dec.iter().map(|o| (o.day, o.summary.as_str(), o.location.as_str())).collect();
        assert_eq!(got, [(d(2026, 12, 1), "Dentist", "Erzincan"), (d(2026, 12, 9), "Dentist (moved)", ""), (d(2026, 12, 15), "Dentist", "Erzincan")]);
        // a reminder that is never closed ends with its event
        let two = parse("BEGIN:VEVENT\nSUMMARY:a\nDTSTART:20261201T090000\nBEGIN:VALARM\nSUMMARY:x\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:b\nDTSTART:20261202T090000\nEND:VEVENT\n");
        assert_eq!(two.iter().map(|e| e.summary.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn a_second_start_on_a_rule_day_is_a_separate_occurrence() {
        let ics = "BEGIN:VEVENT\nUID:a\nSUMMARY:Class\nDTSTART:20261201T090000\nRRULE:FREQ=DAILY;COUNT=3\n\
RDATE:20261202T090000,20261202T150000,20261203T150000\nEXDATE:20261203T150000\nEND:VEVENT\n";
        let got = occurrences(&parse(ics), d(2026, 12, 2), d(2026, 12, 3), |_| 0);
        let at = |day, hour| (d(2026, 12, day), NaiveTime::from_hms_opt(hour, 0, 0));
        assert_eq!(got.iter().map(|o| (o.day, o.time)).collect::<Vec<_>>(), [at(2, 9), at(2, 15), at(3, 9)]);
    }

    #[test]
    fn a_left_out_day_counts_however_its_time_is_written() {
        // a whole-day series whose exception carries midnight, as some calendars write it
        let days = "BEGIN:VEVENT\nUID:d\nSUMMARY:Shift\nDTSTART;VALUE=DATE:20261201\nRRULE:FREQ=DAILY;COUNT=3\nEXDATE:20261202T000000\nEND:VEVENT\n";
        let got = occurrences(&parse(days), d(2026, 12, 1), d(2026, 12, 3), |_| 0);
        assert_eq!(got.iter().map(|o| o.day.day()).collect::<Vec<_>>(), [1, 3]);
        // a start in a named zone and its moved occurrence in UTC: their clocks differ on a PC in another zone, the day is the same
        let zone = "BEGIN:VEVENT\nUID:z\nSUMMARY:Call\nDTSTART;TZID=Europe/Istanbul:20261201T150000\nRRULE:FREQ=DAILY;COUNT=3\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:z\nSUMMARY:Call (moved)\nRECURRENCE-ID:20261202T120000Z\nDTSTART;TZID=Europe/Istanbul:20261202T170000\nEND:VEVENT\n";
        let got = occurrences(&parse(zone), d(2026, 12, 2), d(2026, 12, 2), |_| 60);
        assert_eq!(got.iter().map(|o| o.summary.as_str()).collect::<Vec<_>>(), ["Call (moved)"]);
    }

    #[test]
    fn moving_an_added_time_leaves_the_regular_start_in_place() {
        let ics = "BEGIN:VEVENT\nUID:a\nSUMMARY:Class\nDTSTART:20261201T160000Z\nRRULE:FREQ=DAILY;COUNT=2\n\
RDATE:20261202T200000Z\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:a\nSUMMARY:Later\nRECURRENCE-ID:20261202T200000Z\nDTSTART:20261202T210000Z\nEND:VEVENT\n";
        let day = d(2026, 12, 2);
        let got = occurrences(&parse(ics), day, day, |_| -300);
        let times = got.iter().map(|o| (o.summary.as_str(), o.time)).collect::<Vec<_>>();
        assert_eq!(times, [("Class", NaiveTime::from_hms_opt(11, 0, 0)), ("Later", NaiveTime::from_hms_opt(16, 0, 0))]);
    }

    #[test]
    fn a_series_of_added_dates_can_leave_out_its_first_date() {
        let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Synthetic fixture//EN\r\nBEGIN:VEVENT\r\nUID:class@example.test\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Class\r\nDTSTART;VALUE=DATE:20261201\r\nRDATE;VALUE=DATE:20261203\r\nEXDATE;VALUE=DATE:20261201\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let on = |text: &str| days(&occurrences(&parse(text), d(2026, 12, 1), d(2026, 12, 4), |_| 0));
        assert_eq!(on(text), [d(2026, 12, 3)]);
        assert_eq!(on(&text.replace("EXDATE;VALUE=DATE:20261201\r\n", "")), [d(2026, 12, 1), d(2026, 12, 3)]);
        assert_eq!(on(&text.replace("EXDATE;VALUE=DATE:20261201", "EXDATE;VALUE=DATE:20261203")), [d(2026, 12, 1)]);
        assert_eq!(on(&text.replace("RDATE;VALUE=DATE:20261203\r\nEXDATE;VALUE=DATE:20261201\r\n", "")), [d(2026, 12, 1)]);
        assert_eq!(on(&text.replace("RDATE;VALUE=DATE:20261203", "RRULE:FREQ=DAILY;COUNT=3")), [d(2026, 12, 2), d(2026, 12, 3)]);
    }

    #[test]
    fn the_first_time_and_an_added_time_on_the_same_day_can_be_left_out_separately() {
        let text = "BEGIN:VEVENT\nUID:a\nSUMMARY:Class\nDTSTART:20261201T090000Z\nRDATE:20261201T150000Z\nEXDATE:20261201T090000Z\nEND:VEVENT\n";
        let on = |text: &str| occurrences(&parse(text), d(2026, 12, 1), d(2026, 12, 1), |_| 0).into_iter().map(|o| o.time).collect::<Vec<_>>();
        assert_eq!(on(text), [NaiveTime::from_hms_opt(15, 0, 0)]);
        assert_eq!(on(&text.replace("EXDATE:20261201T090000Z", "EXDATE:20261201T150000Z")), [NaiveTime::from_hms_opt(9, 0, 0)]);
    }

    #[test]
    fn dates_added_to_a_series_are_shown() {
        let ics = "BEGIN:VEVENT\nUID:r\nSUMMARY:Match\nDTSTART:20261205T180000\nDTEND:20261205T200000\nRRULE:FREQ=WEEKLY;COUNT=2\n\
RDATE:20261205T180000,20261209T200000,20261212T180000\nRDATE:20261216T180000,20261217T180000\nEXDATE:20261217T180000\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:r\nSUMMARY:Match (moved)\nRECURRENCE-ID:20261216T180000\nDTSTART:20261218T180000\nEND:VEVENT\n\
BEGIN:VEVENT\nUID:t\nSUMMARY:Trip\nDTSTART;VALUE=DATE:20261201\nDTEND;VALUE=DATE:20261203\nRDATE;VALUE=DATE:20261220\nEND:VEVENT\n";
        let events = parse(ics);
        let on = |name: &str| {
            let of: Vec<_> = events.iter().filter(|e| e.summary == name).cloned().collect();
            occurrences(&of, d(2026, 12, 1), d(2026, 12, 31), |_| 0)
        };
        let matches = on("Match");
        assert_eq!(days(&matches), [d(2026, 12, 5), d(2026, 12, 9), d(2026, 12, 12)], "each once; not the one left out or moved");
        assert_eq!(matches[1].time, NaiveTime::from_hms_opt(20, 0, 0), "at its own time");
        assert_eq!(days(&on("Match (moved)")), [d(2026, 12, 18)]);
        assert_eq!(days(&on("Trip")), [d(2026, 12, 1), d(2026, 12, 2), d(2026, 12, 20), d(2026, 12, 21)], "as long as the first");
    }

    /// A real calendar file named by RF_ICS_FILE (a published calendar saved to disk): every event read, the days of its first year
    /// printed. `cargo test -p rf-core ical -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn a_real_feed_from_a_file() {
        let Ok(path) = std::env::var("RF_ICS_FILE") else { return };
        let text = std::fs::read_to_string(path).unwrap();
        let events = parse(&text);
        println!("{} events (VEVENTs in the file: {})", events.len(), text.matches("BEGIN:VEVENT").count());
        for o in occurrences(&events, d(2026, 12, 1), d(2027, 1, 31), |_| 180) {
            println!("{} {:?} {}", o.day, o.time, o.summary);
        }
    }

    #[test]
    fn a_series_falls_on_the_days_its_rule_names() {
        let days_of = |start: &str, rule: &str, to: NaiveDate| {
            let text = format!("BEGIN:VEVENT\nSUMMARY:x\nDTSTART;VALUE=DATE:{start}\nRRULE:{rule}\nEND:VEVENT\n");
            days(&occurrences(&parse(&text), d(2026, 1, 1), to, |_| 0))
        };
        // the second Monday, and the last Friday, of each month
        assert_eq!(days_of("20261214", "FREQ=MONTHLY;BYDAY=2MO", d(2027, 3, 31)), [d(2026, 12, 14), d(2027, 1, 11), d(2027, 2, 8), d(2027, 3, 8)]);
        assert_eq!(days_of("20261225", "FREQ=MONTHLY;BYDAY=-1FR", d(2027, 2, 28)), [d(2026, 12, 25), d(2027, 1, 29), d(2027, 2, 26)]);
        // the last working day (one way to write it), the last day, and two days of a month
        assert_eq!(days_of("20270129", "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=3", d(2027, 12, 31)), [d(2027, 1, 29), d(2027, 2, 26), d(2027, 3, 31)]);
        assert_eq!(days_of("20261231", "FREQ=MONTHLY;BYMONTHDAY=-1", d(2027, 3, 31)), [d(2026, 12, 31), d(2027, 1, 31), d(2027, 2, 28), d(2027, 3, 31)]);
        assert_eq!(days_of("20261201", "FREQ=MONTHLY;BYMONTHDAY=1,15", d(2027, 1, 31)), [d(2026, 12, 1), d(2026, 12, 15), d(2027, 1, 1), d(2027, 1, 15)]);
        // a year's: the fourth Thursday of November, one day in two months, and the first Monday of the year
        assert_eq!(days_of("20261126", "FREQ=YEARLY;BYMONTH=11;BYDAY=4TH", d(2028, 12, 31)), [d(2026, 11, 26), d(2027, 11, 25), d(2028, 11, 23)]);
        assert_eq!(days_of("20260610", "FREQ=YEARLY;BYMONTH=6,12", d(2027, 6, 30)), [d(2026, 6, 10), d(2026, 12, 10), d(2027, 6, 10)]);
        assert_eq!(days_of("20260105", "FREQ=YEARLY;BYDAY=1MO", d(2027, 12, 31)), [d(2026, 1, 5), d(2027, 1, 4)]);
        // every working day, and every other week when the week begins on Sunday
        assert_eq!(days_of("20261203", "FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR", d(2026, 12, 8)), [d(2026, 12, 3), d(2026, 12, 4), d(2026, 12, 7), d(2026, 12, 8)]);
        assert_eq!(days_of("20261206", "FREQ=WEEKLY;WKST=SU;INTERVAL=2;BYDAY=SU,MO", d(2026, 12, 31)), [d(2026, 12, 6), d(2026, 12, 7), d(2026, 12, 20), d(2026, 12, 21)]);
        // a part that is not read: the start's own date each year, not every Monday
        assert_eq!(days_of("20260511", "FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO", d(2027, 12, 31)), [d(2026, 5, 11), d(2027, 5, 11)]);
    }

    #[test]
    fn a_rule_that_ends_with_a_semicolon_is_still_a_series() {
        let closed = rule("FREQ=WEEKLY;BYDAY=MO,WE;").expect("a rule");
        assert_eq!(Some(closed), rule("FREQ=WEEKLY;BYDAY=MO,WE"));
        assert_eq!(rule(";FREQ=DAILY;;X;COUNT=3").map(|r| (r.freq, r.count)), Some((Freq::Daily, Some(3))));
        assert_eq!(rule("nonsense;"), None);
    }

    #[test]
    fn a_rule_keeps_each_part_once_and_only_what_a_calendar_has() {
        let long = format!("FREQ=YEARLY;BYDAY={}-1FR,MO,MO,54TU;BYMONTHDAY=32,1,-31,1,-32;BYMONTH=13,12,0,12;BYSETPOS=367,-1,-1", "99MO,".repeat(1000));
        let r = rule(&long).unwrap();
        assert_eq!(r.by_day, [(-1, Weekday::Fri), (0, Weekday::Mon)]);
        assert_eq!((r.by_month_day, r.by_month, r.by_set_pos), (vec![-31, 1], vec![12], vec![-1]));
    }

    #[test]
    fn broken_text_never_panics() {
        for t in ["", "BEGIN:VEVENT", "BEGIN:VEVENT\nDTSTART:garbage\nEND:VEVENT", "BEGIN:VEVENT\nDTSTART;VALUE=DATE:2026\nRRULE:FREQ=DAILY;INTERVAL=0\nEND:VEVENT",
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nDTEND;VALUE=DATE:29991231\nRRULE:FREQ=WEEKLY;BYDAY=XX,2MO\nEND:VEVENT", "END:VEVENT\nSUMMARY:x",
            // a date value that is not ASCII, a rule interval and a duration too big to count with
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:€€€\nEND:VEVENT",
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=DAILY;INTERVAL=4294967295\nEND:VEVENT",
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=YEARLY;INTERVAL=4294967295\nEND:VEVENT",
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nDURATION:P999999999999999999W\nEND:VEVENT",
            // BY parts that name nothing: no such place, day or month, an empty list, and a day that is not ASCII
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=MONTHLY;BYDAY=0MO,9TU,-2147483648WE,MO€,€,M;BYMONTHDAY=0,99,-99;BYSETPOS=0,-400\nEND:VEVENT",
            "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nRRULE:FREQ=YEARLY;BYMONTH=0,13;BYDAY=;BYMONTHDAY=;WKST=XX\nEND:VEVENT"] {
            let e = parse(t);
            let _ = occurrences(&e, d(2026, 1, 1), d(2026, 12, 31), |_| 0);
        }
        // a whole-day event that runs to the year 2999 is shown for a year at most
        let e = parse("BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260101\nDTEND;VALUE=DATE:29991231\nEND:VEVENT");
        assert_eq!(occurrences(&e, d(2026, 1, 1), d(2030, 12, 31), |_| 0).len(), MAX_SPAN_DAYS as usize);
    }
}
