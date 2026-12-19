//! Read-only ICS URL subscriptions (SPEC §8.2 "Also"; ticket 17).
//!
//! Each `[integrations.ics.accounts.<id>]` is one subscription. The feed is fetched with a
//! conditional GET (`If-None-Match` with the last `ETag`) on its own cadence (default 60 min,
//! `poll_minutes`), parsed by a minimal in-house RFC 5545 reader (VEVENT `UID`, `DTSTART`,
//! `DTEND` / `DURATION`, `SUMMARY`, `LOCATION`, `STATUS`, `TRANSP`, `RRULE`, `EXDATE`,
//! `RECURRENCE-ID`), expanded over the `-30d..+180d` window through the existing date-level
//! `rrule` adapter (ADR-0006), and mirrored as read-only events (edits are refused).

use std::collections::{BTreeMap, HashMap, HashSet};

use async_trait::async_trait;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use muster_core::calendar_config::IcsSettings;
use muster_core::recurrence::{RRuleRecurrence, RecurrenceMode, local_timestamp};
use muster_core::timeblock::local_date;
use muster_core::{AccountConfig, EventStatus, EventTransparency};
use muster_store::{
    CalendarRow, CalendarSyncRepo, DEFAULT_WORKSPACE_SLUG, RemoteEvent, Store, WorkspacesRepo,
};

use crate::provider::{
    Capabilities, Cursor, LocalChange, Provider, ProviderError, ProviderId, PullResult, RemoteAck,
    StoreResult, parse_retry_after, scrub,
};

/// Provider id.
pub const PROVIDER: &str = "ics";
/// Most instances expanded per recurring event.
const MAX_INSTANCES: usize = 1000;
/// Runaway recurrence scans one feed may make (ticket 28 P-77). A valid RRULE that never
/// matches (`BYMONTH=2;BYMONTHDAY=30`) makes the `rrule` crate scan up to its own loop limit,
/// about 21 ms per event in release. Expansion starts near the window, so ordinary series
/// (however old) cost only the window and never count here, and neither do rules the crate
/// gets wrong as written (mixed ordinal and plain `BYDAY`), which `muster_core` rewrites to a
/// form the crate evaluates. After this many runaway scans, the feed's later rules that could
/// also run away (any `BY*` part other than plain weekdays) are not expanded: each shows only
/// its `DTSTART` instance, and only when that instance is inside the window, so such a series
/// that began before the window shows nothing. One warning is logged. Simple rules (`FREQ`,
/// `INTERVAL`, `COUNT`, `UNTIL`, `WKST`, plain `BYDAY`) match every period and always expand.
const MAX_RUNAWAY_SCANS: usize = 10;
/// Longest accepted event span (`DTEND - DTSTART` or `DURATION`); longer events are skipped.
const MAX_EVENT_SPAN: SignedDuration = SignedDuration::from_hours(24 * 3660);

/// One expanded event instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsEvent {
    /// `UID` for single events, `UID@YYYYMMDD` for recurring instances.
    pub id: String,
    pub title: String,
    pub start: Timestamp,
    pub end: Timestamp,
    pub all_day: bool,
    pub location: Option<String>,
    pub transparent: bool,
    pub tentative: bool,
}

#[derive(Debug, Clone)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    fn is(&self, value: &str) -> bool {
        self.value.trim().eq_ignore_ascii_case(value)
    }
}

fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = out.last_mut() {
                last.push_str(rest);
            }
        } else if !line.is_empty() {
            out.push(line.to_owned());
        }
    }
    out
}

fn parse_prop(line: &str) -> Option<Prop> {
    let mut in_quote = false;
    let mut colon = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quote = !in_quote,
            ':' if !in_quote => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_ascii_uppercase(),
                v.trim_matches('"').to_owned(),
            )
        })
        .collect();
    Some(Prop {
        name,
        params,
        value: value.to_owned(),
    })
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A parsed date / date-time property.
#[derive(Debug, Clone)]
struct When {
    ts: Timestamp,
    all_day: bool,
    date: Date,
    time: Time,
    tz: TimeZone,
}

fn num(s: &str, a: usize, b: usize) -> Option<i8> {
    s.get(a..b)?.parse().ok()
}

fn parse_when(p: &Prop, local: &TimeZone) -> Option<When> {
    let v = p.value.trim();
    // `YYYYMMDD` must be plain ASCII digits (no sign, no non-ASCII), so slicing is safe.
    if !v.get(0..8)?.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i16 = v.get(0..4)?.parse().ok()?;
    // Out-of-range years (e.g. `0000`, `9999`) are rejected; the event is skipped.
    if !(1000..=9000).contains(&year) {
        return None;
    }
    let date = Date::new(year, num(v, 4, 6)?, num(v, 6, 8)?).ok()?;
    if p.param("VALUE")
        .is_some_and(|t| t.eq_ignore_ascii_case("DATE"))
        || v.len() == 8
    {
        let ts = local_timestamp(date, Time::midnight(), &TimeZone::UTC).ok()?;
        return Some(When {
            ts,
            all_day: true,
            date,
            time: Time::midnight(),
            tz: TimeZone::UTC,
        });
    }
    if v.as_bytes().get(8) != Some(&b'T')
        || !v
            .get(9..15)
            .is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let time = Time::new(num(v, 9, 11)?, num(v, 11, 13)?, num(v, 13, 15)?, 0).ok()?;
    let tz = if v.ends_with('Z') || v.ends_with('z') {
        TimeZone::UTC
    } else if let Some(name) = p.param("TZID") {
        TimeZone::get(name).unwrap_or_else(|_| local.clone())
    } else {
        local.clone()
    };
    let ts = tz
        .to_ambiguous_zoned_datetime(DateTime::from_parts(date, time))
        .compatible()
        .ok()?
        .timestamp();
    Some(When {
        ts,
        all_day: false,
        date,
        time,
        tz,
    })
}

/// RFC 5545 `DURATION` (`P1D`, `PT1H30M`, `P1W`, `-PT15M`). Checked arithmetic: values that
/// overflow, exceed [`MAX_EVENT_SPAN`], or are malformed return `None`.
fn parse_duration(s: &str) -> Option<SignedDuration> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let s = s.strip_prefix('P')?;
    let mut secs: i64 = 0;
    let mut digits = String::new();
    let mut in_time = false;
    let mut any = false;
    let mut time_any = false;
    for c in s.chars() {
        match c {
            '0'..='9' => digits.push(c),
            'T' if !in_time && digits.is_empty() => in_time = true,
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = digits.parse().ok()?;
                digits.clear();
                let unit: i64 = match (c, in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
                secs = secs.checked_add(n.checked_mul(unit)?)?;
                any = true;
                time_any |= in_time;
            }
            _ => return None,
        }
    }
    if !any || !digits.is_empty() || (in_time && !time_any) {
        return None;
    }
    let d = SignedDuration::from_secs(if neg { -secs } else { secs });
    (d.abs() <= MAX_EVENT_SPAN).then_some(d)
}

fn ymd(d: Date) -> String {
    format!("{:04}{:02}{:02}", d.year(), d.month(), d.day())
}

/// Make `UNTIL` UTC (the adapter anchors `DTSTART` in UTC; `rrule` rejects a local `UNTIL`).
fn utc_until(rule: &str) -> String {
    rule.split(';')
        .map(|part| match part.split_once('=') {
            Some((k, v))
                if k.eq_ignore_ascii_case("UNTIL") && v.len() == 15 && !v.ends_with('Z') =>
            {
                format!("{k}={v}Z")
            }
            _ => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

struct Fields<'a>(&'a [Prop]);

impl Fields<'_> {
    fn get(&self, n: &str) -> Option<&Prop> {
        self.0.iter().find(|p| p.name == n)
    }
    fn text(&self, n: &str) -> Option<String> {
        self.get(n)
            .map(|p| unescape(&p.value))
            .filter(|s| !s.is_empty())
    }
    fn cancelled(&self) -> bool {
        self.get("STATUS").is_some_and(|p| p.is("CANCELLED"))
    }
    fn instance(&self, id: String, start: Timestamp, end: Timestamp, all_day: bool) -> IcsEvent {
        IcsEvent {
            id,
            title: self
                .text("SUMMARY")
                .unwrap_or_else(|| "(no title)".to_owned()),
            start,
            end: end.max(start),
            all_day,
            location: self.text("LOCATION"),
            transparent: self.get("TRANSP").is_some_and(|p| p.is("TRANSPARENT")),
            tentative: self.get("STATUS").is_some_and(|p| p.is("TENTATIVE")),
        }
    }
}

/// Civil date that names an occurrence (`EXDATE`, `RECURRENCE-ID`): date values as written,
/// date-times converted into the series' `DTSTART` zone (a UTC form names the local day).
fn occurrence_date(w: &When, series: Option<&When>) -> Date {
    match series {
        Some(s) if !w.all_day && !s.all_day => local_date(w.ts, &s.tz),
        _ => w.date,
    }
}

/// Length of an event from `DTEND` or `DURATION` (default 1 h, or 1 day for date values).
/// A present but malformed `DTEND` / `DURATION`, or a span longer than [`MAX_EVENT_SPAN`],
/// is an error: the event is skipped (and logged) rather than guessed.
fn event_span(
    f: &Fields<'_>,
    start: &When,
    local: &TimeZone,
) -> Result<SignedDuration, &'static str> {
    let length = if let Some(p) = f.get("DTEND") {
        parse_when(p, local)
            .ok_or("invalid DTEND")?
            .ts
            .duration_since(start.ts)
    } else if let Some(p) = f.get("DURATION") {
        parse_duration(&p.value).ok_or("invalid or out-of-range DURATION")?
    } else if start.all_day {
        SignedDuration::from_hours(24)
    } else {
        SignedDuration::from_hours(1)
    };
    if length > MAX_EVENT_SPAN {
        return Err("event span out of range");
    }
    Ok(length.max(SignedDuration::ZERO))
}

/// Parse an iCalendar feed into event instances overlapping `[from, to]`. Floating times use
/// `local`. Unsupported recurrences (sub-day rules) keep only their first instance.
#[must_use]
pub fn parse_ics(text: &str, from: Timestamp, to: Timestamp, local: &TimeZone) -> Vec<IcsEvent> {
    parse_ics_counted(text, from, to, local, MAX_RUNAWAY_SCANS).0
}

/// Recurrence-expansion counters of one [`parse_ics`] call (tests, logging).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ExpansionStats {
    /// Recurring events expanded over the window.
    expanded: usize,
    /// Expansions that ran into the `rrule` loop limit (rules that never match).
    runaway: usize,
    /// Recurring events not expanded once the runaway limit was reached (only a `DTSTART`
    /// inside the window is shown).
    unexpanded: usize,
}

/// Whether every period of `rule` (already accepted by the adapter) has an occurrence, so its
/// expansion can never run into the `rrule` loop limit.
fn simple_rule(rule: &str) -> bool {
    rule.split(';')
        .filter(|p| !p.trim().is_empty())
        .all(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            match key.trim().to_ascii_uppercase().as_str() {
                "FREQ" | "INTERVAL" | "COUNT" | "UNTIL" | "WKST" => true,
                "BYDAY" => value
                    .split(',')
                    .all(|d| d.trim().bytes().all(|b| b.is_ascii_alphabetic())),
                _ => false,
            }
        })
}

/// [`parse_ics`] plus its expansion counters, with an explicit runaway limit (tests).
fn parse_ics_counted(
    text: &str,
    from: Timestamp,
    to: Timestamp,
    local: &TimeZone,
    max_runaway: usize,
) -> (Vec<IcsEvent>, ExpansionStats) {
    let mut stats = ExpansionStats::default();
    let mut events: Vec<Vec<Prop>> = Vec::new();
    let mut current: Option<Vec<Prop>> = None;
    let mut nested = 0_u32;
    for line in unfold(text) {
        let Some(p) = parse_prop(&line) else {
            continue;
        };
        let value = p.value.trim().to_ascii_uppercase();
        match (p.name.as_str(), value.as_str()) {
            ("BEGIN", "VEVENT") => {
                if current.is_some() {
                    tracing::warn!("ICS: VEVENT without END:VEVENT; dropping the partial event");
                }
                current = Some(Vec::new());
                nested = 0;
            }
            ("BEGIN", _) if current.is_some() => nested += 1,
            // `END:VEVENT` always closes the event, even when a nested component (`VALARM`) was
            // left unterminated, so the following events are not swallowed.
            ("END", "VEVENT") => {
                if nested > 0 {
                    tracing::warn!("ICS: unterminated component inside VEVENT");
                }
                nested = 0;
                if let Some(ev) = current.take() {
                    events.push(ev);
                }
            }
            ("END", _) if nested > 0 => nested -= 1,
            _ => {
                if nested == 0
                    && let Some(ev) = current.as_mut()
                {
                    ev.push(p);
                }
            }
        }
    }

    // RECURRENCE-ID overrides replace one generated instance of their series.
    let mut rids: Vec<(String, When, Vec<Prop>)> = Vec::new();
    let mut masters = Vec::new();
    for ev in events {
        let uid = Fields(&ev)
            .get("UID")
            .map_or_else(String::new, |p| p.value.trim().to_owned());
        let rid = Fields(&ev)
            .get("RECURRENCE-ID")
            .and_then(|p| parse_when(p, local));
        match rid {
            Some(w) => rids.push((uid, w, ev)),
            None => masters.push((uid, ev)),
        }
    }
    // Each series' DTSTART: a UTC-form EXDATE / RECURRENCE-ID names the occurrence by its civil
    // date in the series zone, not by its own (UTC) date.
    let series: HashMap<String, When> = masters
        .iter()
        .filter_map(|(uid, ev)| {
            let w = Fields(ev)
                .get("DTSTART")
                .and_then(|p| parse_when(p, local))?;
            Some((uid.clone(), w))
        })
        .collect();
    let mut overrides: BTreeMap<(String, Date), Vec<Prop>> = BTreeMap::new();
    for (uid, w, ev) in rids {
        let d = occurrence_date(&w, series.get(&uid));
        overrides.insert((uid, d), ev);
    }

    let in_window = |e: &IcsEvent| e.end >= from && e.start <= to;
    let mut out = Vec::new();
    for (uid, ev) in &masters {
        let f = Fields(ev);
        let Some(start) = f.get("DTSTART").and_then(|p| parse_when(p, local)) else {
            if f.get("DTSTART").is_some() {
                tracing::warn!(uid = %uid, "ICS: skipping event with an invalid DTSTART");
            }
            continue;
        };
        if f.cancelled() {
            continue;
        }
        let length = match event_span(&f, &start, local) {
            Ok(l) => l,
            Err(why) => {
                tracing::warn!(uid = %uid, reason = why, "ICS: skipping event");
                continue;
            }
        };
        let base_id = if uid.is_empty() {
            format!(
                "{}-{}",
                f.text("SUMMARY").unwrap_or_default(),
                ymd(start.date)
            )
        } else {
            uid.clone()
        };
        let make = |id: String, s: Timestamp| {
            f.instance(id, s, s.checked_add(length).unwrap_or(s), start.all_day)
        };
        let rec = f.get("RRULE").map(|rule| {
            let exdates: Vec<Date> = ev
                .iter()
                .filter(|p| p.name == "EXDATE")
                .flat_map(|p| {
                    p.value
                        .split(',')
                        .filter_map(|v| {
                            let one = Prop {
                                name: p.name.clone(),
                                params: p.params.clone(),
                                value: v.to_owned(),
                            };
                            parse_when(&one, local).map(|w| occurrence_date(&w, Some(&start)))
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            RRuleRecurrence::new(
                &utc_until(&rule.value),
                RecurrenceMode::Fixed,
                start.date,
                exdates,
            )
        });
        let rec = match rec {
            None => None,
            Some(Ok(r)) => Some(r),
            Some(Err(_)) => {
                tracing::debug!(uid = %uid, "unsupported RRULE; keeping the first instance");
                None
            }
        };
        let rec = match rec {
            Some(_)
                if stats.runaway >= max_runaway
                    && !f.get("RRULE").is_some_and(|r| simple_rule(&r.value)) =>
            {
                stats.unexpanded += 1;
                None
            }
            rec => rec,
        };
        let Some(rec) = rec else {
            let e = make(base_id, start.ts);
            if in_window(&e) {
                out.push(e);
            }
            continue;
        };
        let first_day = from
            .checked_sub(length)
            .unwrap_or(from)
            .to_zoned_datetime(start.tz.clone())
            .date()
            .yesterday()
            .unwrap_or(start.date)
            .max(start.date);
        // One day past `to` in the series zone covers any instance starting at or before it.
        let last_day = to
            .to_zoned_datetime(start.tz.clone())
            .date()
            .tomorrow()
            .unwrap_or(Date::MAX);
        let Ok(window) = rec.occurrences_between(first_day, last_day, MAX_INSTANCES) else {
            continue;
        };
        stats.expanded += 1;
        if window.runaway {
            // Never matches: keep the first instance, as for an unsupported rule.
            stats.runaway += 1;
            let e = make(base_id, start.ts);
            if in_window(&e) {
                out.push(e);
            }
            continue;
        }
        for d in window.dates {
            let s = if start.all_day {
                local_timestamp(d, Time::midnight(), &TimeZone::UTC)
            } else {
                local_timestamp(d, start.time, &start.tz)
            };
            let Ok(s) = s else {
                continue;
            };
            if s > to {
                break;
            }
            if overrides.contains_key(&(uid.clone(), d)) {
                continue;
            }
            let e = make(format!("{base_id}@{}", ymd(d)), s);
            if in_window(&e) {
                out.push(e);
            }
        }
    }
    if stats.unexpanded > 0 {
        tracing::warn!(
            runaway = stats.runaway,
            events = stats.unexpanded,
            "ICS: too many recurrence rules never match; later complex rules are not expanded (only a DTSTART inside the window is shown)"
        );
    }
    for ((uid, d), ev) in &overrides {
        let f = Fields(ev);
        if f.cancelled() {
            continue;
        }
        let Some(start) = f.get("DTSTART").and_then(|p| parse_when(p, local)) else {
            tracing::warn!(uid = %uid, "ICS: skipping override with an invalid DTSTART");
            continue;
        };
        let length = match event_span(&f, &start, local) {
            Ok(l) => l,
            Err(why) => {
                tracing::warn!(uid = %uid, reason = why, "ICS: skipping override");
                continue;
            }
        };
        let end = start.ts.checked_add(length).unwrap_or(start.ts);
        let e = f.instance(format!("{uid}@{}", ymd(*d)), start.ts, end, start.all_day);
        if in_window(&e) {
            out.push(e);
        }
    }
    out.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
    (out, stats)
}

/// One ICS subscription.
#[derive(Debug)]
pub struct IcsProvider {
    account_id: String,
    label: Option<String>,
    settings: IcsSettings,
    workspace_slug: String,
    http: reqwest::Client,
}

impl IcsProvider {
    /// Build from `[integrations.ics.accounts.<id>]`.
    pub fn from_config(account_id: &str, cfg: &AccountConfig) -> Result<Self, String> {
        let settings =
            IcsSettings::from_account(cfg, account_id, "config.toml").map_err(|e| e.to_string())?;
        Ok(Self {
            account_id: account_id.to_owned(),
            label: cfg.label.clone(),
            settings,
            workspace_slug: cfg
                .default_workspace
                .clone()
                .unwrap_or_else(|| DEFAULT_WORKSPACE_SLUG.to_owned()),
            http: crate::google::oauth::http_client()?,
        })
    }

    /// Local `calendars.id`.
    #[must_use]
    pub fn calendar_id(&self) -> String {
        format!("ics:{}", self.account_id)
    }

    fn url(&self) -> String {
        let u = self.settings.url.trim();
        match u.get(..9) {
            Some(p) if p.eq_ignore_ascii_case("webcal://") => format!("https://{}", &u[9..]),
            _ => u.to_owned(),
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn pull_impl(&self, store: &mut Store, now: Timestamp) -> StoreResult<usize> {
        let ws = match WorkspacesRepo::get_by_slug(store.connection(), &self.workspace_slug)? {
            Some(w) => w.id,
            None => {
                match WorkspacesRepo::get_by_slug(store.connection(), DEFAULT_WORKSPACE_SLUG)? {
                    Some(w) => w.id,
                    None => return Ok(Ok(0)),
                }
            }
        };
        let row = CalendarRow {
            id: self.calendar_id(),
            workspace_id: ws,
            provider: PROVIDER.to_owned(),
            account_id: Some(self.account_id.clone()),
            external_id: self.account_id.clone(),
            name: self
                .label
                .clone()
                .unwrap_or_else(|| self.account_id.clone()),
            color: None,
            is_primary: false,
            read_only: true,
            enabled: true,
            visible: self.settings.visible,
            blocks_planner: self.settings.blocks_planner,
            access_role: Some("reader".to_owned()),
            sync_token: None,
        };
        CalendarSyncRepo::upsert_calendar(store.connection(), &row, now)?;
        // `calendars.sync_token` holds the feed's last ETag.
        let etag =
            CalendarSyncRepo::get_calendar(store.connection(), &row.id)?.and_then(|c| c.sync_token);
        let mut req = self.http.get(self.url()).header("accept", "text/calendar");
        if let Some(e) = &etag {
            req = req.header("If-None-Match", e);
        }
        let resp = match req.send().await {
            Ok(r) => r,
            // Never echo the URL: private ICS links embed a secret.
            Err(e) => return Ok(Err(ProviderError::Network(e.without_url().to_string()))),
        };
        let status = resp.status().as_u16();
        if status == 304 {
            return Ok(Ok(0));
        }
        if !(200..300).contains(&status) {
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| parse_retry_after(v, Timestamp::now()));
            let body = resp.text().await.unwrap_or_default();
            return Ok(Err(ProviderError::Http {
                status,
                message: scrub(&body, None),
                retry_after,
                rate_limit_reset: None,
            }));
        }
        let new_etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = match resp.text().await {
            Ok(t) => t,
            Err(e) => return Ok(Err(ProviderError::Network(e.without_url().to_string()))),
        };
        if !text.contains("BEGIN:VCALENDAR") {
            return Ok(Err(ProviderError::InvalidResponse(
                "not an iCalendar feed".to_owned(),
            )));
        }
        let from = now
            .checked_sub(SignedDuration::from_hours(24 * 30))
            .unwrap_or(now);
        let to = now
            .checked_add(SignedDuration::from_hours(24 * 180))
            .unwrap_or(now);
        let events = parse_ics(&text, from, to, &TimeZone::system());
        let conn = store.connection();
        let mut seen = HashSet::new();
        for e in &events {
            seen.insert(e.id.clone());
            CalendarSyncRepo::upsert_remote_event(
                conn,
                &RemoteEvent {
                    calendar_id: row.id.clone(),
                    workspace_id: ws,
                    provider_id: e.id.clone(),
                    etag: None,
                    title: e.title.clone(),
                    start: e.start,
                    end: e.end,
                    all_day: e.all_day,
                    location: e.location.clone(),
                    meet_url: None,
                    attendees: Vec::new(),
                    status: if e.tentative {
                        EventStatus::Tentative
                    } else {
                        EventStatus::Confirmed
                    },
                    transparency: if e.transparent {
                        EventTransparency::Transparent
                    } else {
                        EventTransparency::Opaque
                    },
                    organizer_self: false,
                    visible: row.visible,
                    blocks_planner: row.blocks_planner,
                },
                now,
            )?;
        }
        for old in CalendarSyncRepo::remote_ids(conn, &row.id)? {
            if !seen.contains(&old) {
                CalendarSyncRepo::delete_remote_event(conn, &row.id, &old)?;
            }
        }
        CalendarSyncRepo::set_sync_token(conn, &row.id, new_etag.as_deref())?;
        Ok(Ok(events.len()))
    }
}

#[async_trait]
impl Provider for IcsProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER.to_owned())
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    async fn pull(&self, _since: Option<Cursor>) -> Result<PullResult, ProviderError> {
        Ok(PullResult::default())
    }

    async fn push(&self, _change: &LocalChange) -> Result<RemoteAck, ProviderError> {
        Err(ProviderError::Unsupported(
            "ICS subscriptions are read-only".to_owned(),
        ))
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn needs_credential(&self) -> bool {
        false
    }

    async fn pull_store(
        &self,
        store: &mut Store,
        _full: bool,
        now: Timestamp,
    ) -> Option<StoreResult<usize>> {
        Some(self.pull_impl(store, now).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
BEGIN:VEVENT\r\nUID:single-1\r\nDTSTART:20270110T090000Z\r\nDTEND:20270110T100000Z\r\n\
SUMMARY:Team sync\\, weekly\r\nLOCATION:Room 1\r\nBEGIN:VALARM\r\nTRIGGER:-PT15M\r\n\
SUMMARY:alarm text\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:holiday\r\nDTSTART;VALUE=DATE:20270115\r\nSUMMARY:Holiday\r\n\
TRANSP:TRANSPARENT\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:standup\r\nDTSTART;TZID=Europe/Berlin:20270104T093000\r\n\
DURATION:PT15M\r\nRRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=4\r\nEXDATE;TZID=Europe/Berlin:20270111T093000\r\n\
SUMMARY:Stand\r\n  up\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:standup\r\nRECURRENCE-ID;TZID=Europe/Berlin:20270118T093000\r\n\
DTSTART;TZID=Europe/Berlin:20270118T110000\r\nDTEND;TZID=Europe/Berlin:20270118T113000\r\n\
SUMMARY:Stand up (moved)\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:gone\r\nDTSTART:20270112T090000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:old\r\nDTSTART:20200112T090000Z\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn parses_singles_all_day_recurrences_overrides_and_window() {
        let ev = parse_ics(
            FEED,
            ts("2027-01-01T00:00:00Z"),
            ts("2027-02-01T00:00:00Z"),
            &TimeZone::UTC,
        );
        let ids: Vec<&str> = ev.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "standup@20270104",
                "single-1",
                "holiday",
                "standup@20270118",
                "standup@20270125"
            ]
        );
        let single = ev.iter().find(|e| e.id == "single-1").unwrap();
        assert_eq!(single.title, "Team sync, weekly");
        assert_eq!(single.location.as_deref(), Some("Room 1"));
        assert_eq!(single.end, ts("2027-01-10T10:00:00Z"));
        let holiday = ev.iter().find(|e| e.id == "holiday").unwrap();
        assert!(holiday.all_day && holiday.transparent);
        assert_eq!(holiday.start, ts("2027-01-15T00:00:00Z"));
        assert_eq!(holiday.end, ts("2027-01-16T00:00:00Z"));
        // 09:30 Berlin (UTC+1 in January), 15 minutes, folded SUMMARY.
        let first = &ev[0];
        assert_eq!(first.start, ts("2027-01-04T08:30:00Z"));
        assert_eq!(first.end, ts("2027-01-04T08:45:00Z"));
        assert_eq!(first.title, "Stand up");
        let moved = ev.iter().find(|e| e.id == "standup@20270118").unwrap();
        assert_eq!(moved.title, "Stand up (moved)");
        assert_eq!(moved.start, ts("2027-01-18T10:00:00Z"));
    }

    #[test]
    fn durations_and_fallbacks() {
        assert_eq!(
            parse_duration("PT1H30M"),
            Some(SignedDuration::from_mins(90))
        );
        assert_eq!(parse_duration("P1W"), Some(SignedDuration::from_hours(168)));
        assert_eq!(
            parse_duration("P1DT2H"),
            Some(SignedDuration::from_hours(26))
        );
        assert_eq!(
            parse_duration("-PT15M"),
            Some(SignedDuration::from_mins(-15))
        );
        assert_eq!(parse_duration("garbage"), None);
        // Sub-day rules are unsupported by the date-level adapter: first instance only.
        let feed = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:h\nDTSTART:20270105T090000Z\nRRULE:FREQ=HOURLY;COUNT=3\nEND:VEVENT\nEND:VCALENDAR\n";
        let from = ts("2027-01-01T00:00:00Z");
        let to = ts("2027-02-01T00:00:00Z");
        let ev = parse_ics(feed, from, to, &TimeZone::UTC);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].end, ts("2027-01-05T10:00:00Z"));
        assert!(parse_ics("not a calendar", from, to, &TimeZone::UTC).is_empty());
    }

    fn wrap(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n")
    }

    fn window() -> (Timestamp, Timestamp) {
        (ts("2026-11-01T00:00:00Z"), ts("2027-06-01T00:00:00Z"))
    }

    fn ids(feed: &str) -> Vec<String> {
        let (from, to) = window();
        parse_ics(feed, from, to, &TimeZone::UTC)
            .into_iter()
            .map(|e| e.id)
            .collect()
    }

    #[test]
    fn overflowing_or_malformed_durations_are_rejected_not_panicking() {
        // R1-2: these used to multiply/add unchecked (debug panic, release wrap).
        for bad in [
            "P99999999999999999W",
            "P9223372036854775807D",
            "PT9223372036854775807H",
            "P1067519911673W",
            "P20000D",
            "-P99999999999999999W",
            "P",
            "PT",
            "P1",
            "P1H",
            "PT1D",
            "P1DT",
            "P1D2",
            "P1TT1H",
            "P１D",
            "",
        ] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
        assert_eq!(
            parse_duration("P3660D"),
            Some(SignedDuration::from_hours(24 * 3660))
        );
    }

    #[test]
    fn events_with_bad_spans_or_dates_are_skipped_and_the_rest_kept() {
        let feed = wrap(
            "BEGIN:VEVENT\r\nUID:huge\r\nDTSTART:20261219T090000Z\r\nDURATION:P99999999999999999W\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:huge-rec\r\nDTSTART:20261219T090000Z\r\nDURATION:P9223372036854775807D\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:long-span\r\nDTSTART:20261219T090000Z\r\nDTEND:99991231T235959Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:bad-end\r\nDTSTART:20261219T090000Z\r\nDTEND:2026-12-19\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:signed-year\r\nDTSTART:-0011219T090000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:month-13\r\nDTSTART:20261319T090000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:hour-99\r\nDTSTART:20261219T990000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:unicode\r\nDTSTART:2026é219T090000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:unicode-time\r\nDTSTART:20261219T09é000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:year-0\r\nDTSTART:00000101T000000Z\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:ok\r\nDTSTART:20261219T090000Z\r\nDURATION:PT30M\r\nEND:VEVENT\r\n",
        );
        assert_eq!(ids(&feed), ["ok"]);
    }

    /// Ticket 28 P-77 (t28e R1-1): a busy feed of ordinary series, many of them anchored
    /// years or centuries before the window, expands every series in full. Nothing counts as a
    /// runaway scan, so no series is cut, whatever the machine load.
    #[test]
    fn p77_a_busy_feed_of_ordinary_series_expands_every_series() {
        let mut body = String::new();
        for i in 0..600 {
            body.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:weekly-{i}\r\nDTSTART:20250106T090000Z\r\nDURATION:PT30M\r\n\
                 RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR\r\nEND:VEVENT\r\n"
            ));
        }
        for i in 0..20 {
            body.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:daily-{i}\r\nDTSTART:18500101T080000Z\r\nDURATION:PT15M\r\n\
                 RRULE:FREQ=DAILY\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:lastfri-{i}\r\nDTSTART:20150130T160000Z\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=MONTHLY;BYDAY=-1FR\r\nEND:VEVENT\r\n"
            ));
        }
        let feed = wrap(&body);
        let (from, to) = window();
        let (ev, stats) = parse_ics_counted(&feed, from, to, &TimeZone::UTC, MAX_RUNAWAY_SCANS);
        assert_eq!(
            stats,
            ExpansionStats {
                expanded: 640,
                runaway: 0,
                unexpanded: 0
            }
        );
        let count = |prefix: &str| ev.iter().filter(|e| e.id.starts_with(prefix)).count();
        // 2026-11-01 .. 2027-06-01: 30 weeks of Mon/Wed/Fri plus Mon 31 May = 91.
        for i in 0..600 {
            assert_eq!(count(&format!("weekly-{i}@")), 91, "weekly-{i}");
        }
        for i in 0..20 {
            assert_eq!(count(&format!("daily-{i}@")), 212, "daily-{i}");
            assert_eq!(count(&format!("lastfri-{i}@")), 7, "lastfri-{i}");
        }
    }

    /// Ticket 28 P-77: rules that never match (31 February/April/June/September/November) are
    /// bounded by a count of runaway scans, not by time. Each costs one bounded `rrule` scan;
    /// after the limit, later complex rules keep their first instance while simple rules (which
    /// match every period) still expand. Ordinary series before and after are unaffected.
    #[test]
    fn p77_never_matching_rrules_are_bounded_by_a_runaway_count() {
        let mut body = String::from(
            "BEGIN:VEVENT\r\nUID:daily\r\nDTSTART:20261201T090000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n",
        );
        for i in 0..40 {
            body.push_str(&format!(
                "BEGIN:VEVENT\r\nUID:never-{i}\r\nDTSTART:20261231T090000Z\r\n\
                 RRULE:FREQ=MONTHLY;BYMONTHDAY=31;BYMONTH=2,4,6,9,11\r\nEND:VEVENT\r\n"
            ));
        }
        body.push_str(
            "BEGIN:VEVENT\r\nUID:weekly\r\nDTSTART:20200106T090000Z\r\nRRULE:FREQ=WEEKLY;BYDAY=MO\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:lastfri\r\nDTSTART:20261127T160000Z\r\nRRULE:FREQ=MONTHLY;BYDAY=-1FR\r\nEND:VEVENT\r\n",
        );
        let feed = wrap(&body);
        let (from, to) = window();
        let (ev, stats) = parse_ics_counted(&feed, from, to, &TimeZone::UTC, 2);
        assert_eq!(
            stats,
            ExpansionStats {
                expanded: 4,
                runaway: 2,
                unexpanded: 39
            }
        );
        let count = |prefix: &str| ev.iter().filter(|e| e.id.starts_with(prefix)).count();
        assert_eq!(count("daily@"), 3);
        assert_eq!(count("weekly@"), 31, "a simple rule always expands");
        let lastfri: Vec<&str> = ev
            .iter()
            .filter(|e| e.id.starts_with("lastfri"))
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(lastfri, ["lastfri"], "first instance only past the limit");
        // A never-matching rule keeps its first instance (DTSTART), expanded or not.
        assert_eq!(count("never-"), 40);
        assert!(MAX_RUNAWAY_SCANS >= 2 && simple_rule("FREQ=WEEKLY;BYDAY=MO,WE;WKST=SU"));
        assert!(!simple_rule("FREQ=MONTHLY;BYDAY=-1FR") && !simple_rule("FREQ=YEARLY;BYMONTH=2"));
    }

    /// t28e R2-1: RFC 5545 rules the `rrule` crate cannot evaluate as written (mixed ordinal
    /// and plain `BYDAY`, such as `1MO,TU`) are expanded, so they never count toward the
    /// runaway limit. With 15 of them first, every later complex series (including `COUNT`,
    /// `UNTIL` and `BYSETPOS` ones that began years ago) expands exactly as it does alone.
    #[test]
    fn r2_1_mixed_byday_rules_do_not_cut_later_complex_series() {
        const LEGIT: [(&str, &str, &str); 12] = [
            ("lastfri", "20150130T160000Z", "FREQ=MONTHLY;BYDAY=-1FR"),
            (
                "monthday15",
                "20120115T100000Z",
                "FREQ=MONTHLY;BYMONTHDAY=15",
            ),
            (
                "lastworkday",
                "20160129T170000Z",
                "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1",
            ),
            ("secondtue", "20180109T090000Z", "FREQ=MONTHLY;BYDAY=2TU"),
            (
                "quarterly",
                "20140115T110000Z",
                "FREQ=MONTHLY;INTERVAL=3;BYMONTHDAY=15",
            ),
            (
                "firstmon",
                "20100104T090000Z",
                "FREQ=YEARLY;BYMONTH=1,4;BYDAY=1MO",
            ),
            (
                "febmar",
                "20190201T080000Z",
                "FREQ=WEEKLY;BYMONTH=2,3;BYDAY=MO,WE",
            ),
            (
                "countlastfri",
                "20200131T160000Z",
                "FREQ=MONTHLY;BYDAY=-1FR;COUNT=120",
            ),
            (
                "until15",
                "20160115T100000Z",
                "FREQ=MONTHLY;BYMONTHDAY=15;UNTIL=20271231T235959Z",
            ),
            ("lastday", "20110131T170000Z", "FREQ=MONTHLY;BYMONTHDAY=-1"),
            (
                "setposweekly",
                "20140312T090000Z",
                "FREQ=WEEKLY;BYDAY=MO,SU;BYSETPOS=1",
            ),
            (
                "mixedcount",
                "20150105T090000Z",
                "FREQ=MONTHLY;BYDAY=1MO,FR;BYSETPOS=-1;COUNT=500",
            ),
        ];
        let event = |uid: &str, start: &str, rule: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nDURATION:PT30M\r\n\
                 RRULE:{rule}\r\nEND:VEVENT\r\n"
            )
        };
        let mixed = [
            "FREQ=MONTHLY;BYDAY=1MO,TU",
            "FREQ=YEARLY;BYMONTH=1;BYDAY=1MO,FR",
            "FREQ=WEEKLY;BYDAY=1MO,TU",
        ];
        let mut body = String::new();
        for i in 0..15 {
            body.push_str(&event(
                &format!("mixed-{i}"),
                "20150105T090000Z",
                mixed[i % 3],
            ));
        }
        for (uid, start, rule) in LEGIT {
            body.push_str(&event(uid, start, rule));
        }
        let (from, to) = window();
        let (ev, stats) =
            parse_ics_counted(&wrap(&body), from, to, &TimeZone::UTC, MAX_RUNAWAY_SCANS);
        assert_eq!(
            stats,
            ExpansionStats {
                expanded: 27,
                runaway: 0,
                unexpanded: 0
            }
        );
        let ids = |ev: &[IcsEvent], prefix: &str| -> Vec<String> {
            ev.iter()
                .filter(|e| e.id.starts_with(prefix))
                .map(|e| e.id.clone())
                .collect()
        };
        for (uid, start, rule) in LEGIT {
            let (alone, _) = parse_ics_counted(
                &wrap(&event(uid, start, rule)),
                from,
                to,
                &TimeZone::UTC,
                MAX_RUNAWAY_SCANS,
            );
            let want = ids(&alone, &format!("{uid}@"));
            assert!(want.len() >= 2, "{uid} expands");
            assert_eq!(ids(&ev, &format!("{uid}@")), want, "{uid}");
        }
        // 2026-11-01 .. 2027-06-01: the first Monday and every Tuesday of each month.
        assert_eq!(ids(&ev, "mixed-0@").len(), 7 + 30);
        // R2-2: the first of Monday and Sunday in each week is the Monday. The re-anchored
        // partial first week (Wednesday to Sunday 1 November) is not in the window.
        assert_eq!(ids(&ev, "setposweekly@")[0], "setposweekly@20261102");
    }

    #[test]
    fn unterminated_nested_component_does_not_swallow_later_events() {
        // R1-6: BEGIN:VALARM with no END:VALARM.
        let feed = wrap(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261219T090000Z\r\nBEGIN:VALARM\r\nTRIGGER:-PT5M\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nDTSTART:20261220T090000Z\r\nSUMMARY:B\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:partial\r\nDTSTART:20261221T090000Z\r\n\
BEGIN:VEVENT\r\nUID:c\r\nDTSTART:20261222T090000Z\r\nEND:VEVENT\r\n",
        );
        assert_eq!(ids(&feed), ["a", "b", "c"]);
    }

    #[test]
    fn utc_exdate_and_recurrence_id_match_the_series_zone() {
        // R1-4: 20:00 New York daily; 01:00Z on Dec 23 is Dec 22 20:00 in New York.
        let feed = wrap(
            "BEGIN:VEVENT\r\nUID:eve\r\nDTSTART;TZID=America/New_York:20261221T200000\r\n\
DURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=4\r\nEXDATE:20261223T010000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:eve\r\nRECURRENCE-ID:20261224T010000Z\r\n\
DTSTART;TZID=America/New_York:20261223T210000\r\nDURATION:PT1H\r\nSUMMARY:moved\r\nEND:VEVENT\r\n",
        );
        let (from, to) = window();
        let ev = parse_ics(&feed, from, to, &TimeZone::UTC);
        let got: Vec<(&str, Timestamp)> = ev.iter().map(|e| (e.id.as_str(), e.start)).collect();
        assert_eq!(
            got,
            [
                ("eve@20261221", ts("2026-12-22T01:00:00Z")),
                ("eve@20261223", ts("2026-12-24T02:00:00Z")),
                ("eve@20261224", ts("2026-12-25T01:00:00Z")),
            ]
        );
        assert_eq!(ev[1].title, "moved");
    }

    /// Lines the generator mixes: real-looking property names with hostile values.
    fn line_strategy() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let names = prop::sample::select(vec![
            "BEGIN:VEVENT",
            "END:VEVENT",
            "BEGIN:VALARM",
            "END:VALARM",
            "BEGIN:VCALENDAR",
            "END:VCALENDAR",
            "UID:",
            "DTSTART:",
            "DTSTART;VALUE=DATE:",
            "DTSTART;TZID=America/New_York:",
            "DTSTART;TZID=\"Nope/Zone\":",
            "DTEND:",
            "DURATION:",
            "RRULE:",
            "RRULE:FREQ=DAILY;COUNT=",
            "RRULE:FREQ=WEEKLY;INTERVAL=",
            "RRULE:FREQ=MONTHLY;BYMONTHDAY=",
            "RRULE:FREQ=YEARLY;UNTIL=",
            "EXDATE:",
            "EXDATE;VALUE=DATE:",
            "RECURRENCE-ID:",
            "SUMMARY:",
            "STATUS:",
            "TRANSP:",
            " ",
            "",
        ]);
        let values = prop_oneof![
            "[0-9]{0,20}",
            "[0-9]{8}(T[0-9]{6}Z?)?",
            "-?P[0-9]{0,22}[WDTHMS]{0,4}[0-9]{0,22}[HMS]?",
            "[0-9TZ:;,=\\-+PWDHMS]{0,24}",
            "\\PC{0,16}",
            prop::sample::select(vec![
                "99999999T999999Z".to_owned(),
                "P99999999999999999W".to_owned(),
                "FREQ=SECONDLY;INTERVAL=0".to_owned(),
                "FREQ=YEARLY;BYSETPOS=-366;BYDAY=MO".to_owned(),
                "FREQ=DAILY;COUNT=99999999999999999999".to_owned(),
                "00000101T000000Z".to_owned(),
                "99991231".to_owned(),
                "é𝄞\u{0}".to_owned(),
            ]),
        ];
        (names, values).prop_map(|(n, v)| format!("{n}{v}"))
    }

    /// A whole, well-formed VEVENT whose `DURATION` is hostile (ticket 28 P-78): a valid
    /// `DTSTART` (UTC, floating, date-only or zoned) and an optional valid RRULE, so the value
    /// reaches `parse_duration`, `event_span` and recurrence expansion instead of being
    /// dropped by the line parser first.
    fn hostile_duration_event() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let start = prop::sample::select(vec![
            "DTSTART:20261219T090000Z",
            "DTSTART:20261219T090000",
            "DTSTART;VALUE=DATE:20261219",
            "DTSTART;TZID=America/New_York:20261219T090000",
        ]);
        // Day part (`W`, `D`) and time part (`H`, `M`, `S`) with numbers up to `i64::MAX`, so
        // the unit multiplication and the running sum can overflow.
        let number = prop_oneof![0_u64..=100, 0_u64..=i64::MAX.unsigned_abs()];
        let day =
            prop::collection::vec((number.clone(), prop::sample::select(vec!['W', 'D'])), 0..3);
        let time = prop::collection::vec((number, prop::sample::select(vec!['H', 'M', 'S'])), 0..4);
        let sign = prop::sample::select(vec!["", "-", "+"]);
        let rrule = prop::sample::select(vec![
            "",
            "RRULE:FREQ=DAILY;COUNT=3\r\n",
            "RRULE:FREQ=WEEKLY;BYDAY=MO,WE\r\n",
        ]);
        (start, sign, day, time, rrule).prop_map(|(start, sign, day, time, rrule)| {
            let mut dur = format!("{sign}P");
            for (n, u) in day {
                dur.push_str(&format!("{n}{u}"));
            }
            if !time.is_empty() {
                dur.push('T');
                for (n, u) in time {
                    dur.push_str(&format!("{n}{u}"));
                }
            }
            format!(
                "BEGIN:VEVENT\r\nUID:hostile\r\n{start}\r\nDURATION:{dur}\r\n{rrule}SUMMARY:x\r\nEND:VEVENT\r\n"
            )
        })
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

        /// Ticket 28 P-78: hostile `DURATION` values inside otherwise valid events never panic
        /// (checked arithmetic in `parse_duration` / `event_span`), and every kept instance
        /// ends at or after its start.
        #[test]
        fn hostile_durations_in_valid_events_never_panic(
            events in proptest::collection::vec(hostile_duration_event(), 1..6),
        ) {
            let feed = wrap(&events.concat());
            let (from, to) = window();
            for zone in ["UTC", "America/New_York"] {
                let tz = TimeZone::get(zone).unwrap();
                for e in parse_ics(&feed, from, to, &tz) {
                    proptest::prop_assert!(e.end >= e.start);
                }
            }
        }

        /// R1-2: the parser never panics, on structured hostile feeds or arbitrary text.
        #[test]
        fn parse_ics_never_panics_on_hostile_feeds(
            lines in proptest::collection::vec(line_strategy(), 0..40),
            crlf in proptest::bool::ANY,
        ) {
            let sep = if crlf { "\r\n" } else { "\n" };
            let body = format!("BEGIN:VCALENDAR{sep}{}{sep}END:VCALENDAR{sep}", lines.join(sep));
            let (from, to) = window();
            for zone in ["UTC", "America/New_York", "Asia/Tokyo"] {
                let tz = TimeZone::get(zone).unwrap();
                for e in parse_ics(&body, from, to, &tz) {
                    proptest::prop_assert!(e.end >= e.start);
                }
            }
        }

        #[test]
        fn parse_ics_never_panics_on_arbitrary_text(text in "\\PC{0,400}") {
            let (from, to) = window();
            let _ = parse_ics(&text, from, to, &TimeZone::UTC);
            let _ = parse_duration(&text);
        }
    }
}
