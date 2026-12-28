//! The questions: calendars, events, one event, free times, hours.

use crate::config::{DAYS, Work};
use crate::expand::{
    self, Occurrence, Person, Unplaced, expand, lone_occurrence, series_ids, status,
};
use crate::source::{Calendar, Data, Source};
use crate::{Cause, Error, Result, error, id};
use calz::Members;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Longest text given at once.
const TEXT: usize = 1000;
/// Longest name, title, place or other short text of someone else.
const SHORT: usize = 200;
/// Longest recurrence rule shown, as written.
const RULE: usize = 500;
/// Longest uid given. A uid is what another tool opens an event by, so it is given whole or not at all.
const UID: usize = 500;
/// Longest email address given whole (RFC 5321 maximum path length); longer ones are omitted.
const ADDRESS: usize = 320;
/// Participants in a list row; `event` gives more.
const ROW_PEOPLE: usize = 10;

pub const STATUSES: [&str; 4] = ["needs-action", "accepted", "declined", "tentative"];

pub const FREE_FILTERS: &str = "free takes no `text`, `person` or `my_status`: with them the other events would count as free time; `calendar` is the only filter. To find the meetings with someone, use `events` with `person`.";

/// Someone's own text, cut.
fn short(text: &str) -> String {
    cut(text, 0, SHORT).0
}

#[derive(Default, Clone, Debug)]
pub struct Query {
    /// A day, an RFC 3339 or 9557 instant, a time without offset in the person's zone, or a span back
    /// from now (`30d`, `8w`, `12m`, `2y`); a day as `before` includes that day.
    pub after: Option<String>,
    pub before: Option<String>,
    pub calendar: Option<String>,
    pub text: Option<String>,
    /// Names, addresses or domains; any of them.
    pub person: Vec<String>,
    /// The account's own answer: one of [`STATUSES`]. Only `events` takes it.
    pub my_status: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

struct Loaded {
    state: String,
    data: Data,
    ids: Vec<String>,
    /// Events that are not looked at, as another source's version of them is.
    left_out: Vec<bool>,
    /// For an event that is looked at: other sources' versions of it.
    copies: Vec<Vec<Copy>>,
    /// For a series: its occurrences (by recurrence id) that a lone occurrence stands in for.
    replaced: Vec<BTreeSet<String>>,
    /// Lone occurrences that stand in for one of a series.
    replaces: Vec<bool>,
}

/// Another version of an event.
struct Copy {
    source: usize,
    index: usize,
}

pub struct Calc {
    zone: TimeZone,
    zone_name: String,
    work: Work,
    sources: Vec<Box<dyn Source>>,
    /// What was read, one for each source; empty until all were read once.
    held: Vec<Loaded>,
    /// When what is held was last found to be current.
    current: Timestamp,
    /// Why what is held could not be brought up to date.
    stale: Option<String>,
    /// A fixed "today" for tests.
    pub today: Option<Date>,
}

/// The recurrence id of a lone occurrence as `series` states its times.
fn local_id(series: &Value, lone: &Value) -> Option<DateTime> {
    let at: DateTime = lone["recurrenceId"].as_str()?.parse().ok()?;
    let zone = |v: &Value| v.as_str().and_then(calz::zone);
    match (
        zone(&lone["recurrenceIdTimeZone"]),
        zone(&series["timeZone"]),
    ) {
        (Some(own), Some(of)) => Some(
            at.to_zoned_datetime(own)
                .ok()?
                .with_time_zone(of)
                .datetime(),
        ),
        _ => Some(at),
    }
}

/// Whether the event carries a recurrence rule or overrides.
fn is_recurring(event: &Value) -> bool {
    ["recurrenceRule", "recurrenceRules", "recurrenceOverrides"]
        .iter()
        .any(|k| !event[*k].is_null())
}

/// Whether the event can be placed as far as its start and zone go.
fn whole(event: &Value) -> bool {
    event[calz::UNREADABLE].is_null()
        && event["start"]
            .as_str()
            .is_some_and(|s| s.parse::<DateTime>().is_ok())
        && event["timeZone"]
            .as_str()
            .is_none_or(|z| calz::zone(z).is_some())
}

/// One uid in several sources is one event: a server's version wins over a file's, an earlier file's over a
/// later one's. Events of one source, and of two server accounts, stay as they are. A lone occurrence
/// stands in for that occurrence of a series of the same source and account; across accounts or sources
/// both count.
fn join(held: &mut [Loaded]) {
    let mut order: Vec<usize> = (0..held.len()).collect();
    order.sort_by_key(|&i| held[i].data.file.is_some());
    for l in held.iter_mut() {
        let n = l.data.series.len();
        l.left_out = vec![false; n];
        l.copies = (0..n).map(|_| Vec::new()).collect();
        l.replaced = vec![BTreeSet::new(); n];
        l.replaces = vec![false; n];
    }
    let uid = |held: &[Loaded], (s, i): (usize, usize)| {
        held[s].data.series[i].event["uid"]
            .as_str()
            .map(str::to_owned)
    };
    let mut series = HashMap::<String, Vec<(usize, usize)>>::new();
    let mut lone = Vec::new();
    for &s in &order {
        let file = held[s].data.file.is_some();
        let mut own = Vec::new();
        for i in 0..held[s].data.series.len() {
            let Some(u) = uid(held, (s, i)) else { continue };
            if lone_occurrence(&held[s].data.series[i].event).is_some() {
                lone.push((u, (s, i)));
                continue;
            }
            match series.get(&u) {
                Some(winners) if file => {
                    held[s].left_out[i] = true;
                    for &(ws, wi) in winners {
                        held[ws].copies[wi].push(Copy {
                            source: s,
                            index: i,
                        });
                    }
                }
                _ => own.push((u, (s, i))),
            }
        }
        for (u, at) in own {
            series.entry(u).or_default().push(at);
        }
    }
    replace(held, &series, &lone);
    let mut occurrences = HashMap::<(String, String), Vec<(usize, usize)>>::new();
    for (u, (s, i)) in lone {
        let file = held[s].data.file.is_some();
        let this = &held[s].data.series[i].event;
        let at = format!("{} {}", this["recurrenceId"], this["recurrenceIdTimeZone"]);
        match occurrences.get(&(u.clone(), at.clone())) {
            Some(winners) if file && winners.iter().any(|w| w.0 != s) => {
                held[s].left_out[i] = true;
                for &(ws, wi) in winners.iter().filter(|w| w.0 != s) {
                    held[ws].copies[wi].push(Copy {
                        source: s,
                        index: i,
                    });
                }
            }
            _ => occurrences.entry((u, at)).or_default().push((s, i)),
        }
    }
}

/// Which lone occurrences stand in for one of a series of their own source and account.
fn replace(
    held: &mut [Loaded],
    series: &HashMap<String, Vec<(usize, usize)>>,
    lone: &[(String, (usize, usize))],
) {
    // for each series, the lone occurrences that name one of its times
    let mut asked = BTreeMap::<(usize, usize), Vec<(usize, DateTime)>>::new();
    for (uid, (s, i)) in lone {
        let this = &held[*s].data.series[*i];
        if !whole(&this.event) {
            continue;
        }
        for &(ws, wi) in series.get(uid).into_iter().flatten() {
            let of = &held[ws].data.series[wi];
            if ws != *s || of.account != this.account {
                continue;
            }
            if let Some(at) = local_id(&of.event, &this.event) {
                asked.entry((ws, wi)).or_default().push((*i, at));
            }
        }
    }
    for ((s, wi), all) in asked {
        let Some(of) = held[s].data.series[wi].event.as_object() else {
            continue;
        };
        let at: Vec<DateTime> = all.iter().map(|(_, at)| *at).collect();
        let is = calz::has_instances(of, &at);
        for ((i, at), _) in all.into_iter().zip(is).filter(|(_, is)| *is) {
            let at = at.strftime("%Y-%m-%dT%H:%M:%S").to_string();
            held[s].replaced[wi].insert(at);
            held[s].replaces[i] = true;
            held[s].copies[i].push(Copy {
                source: s,
                index: wi,
            });
        }
    }
}

/// What a span holds.
struct Found {
    occurrences: Vec<(usize, Occurrence)>,
    unplaced: Vec<(usize, Unplaced)>,
}

fn invalid_time<T>(text: &str) -> Result<T> {
    error(format!(
        "the time {text:?} is not understood. Give a day (2026-03-02), an instant (2026-03-02T09:00+01:00) or a span back from now (30d, 8w, 12m, 2y)."
    ))
}

/// The number and unit of a span back from now, like `30d` or `2y`.
fn back(text: &str) -> Option<(i64, char)> {
    let unit = text.chars().last().filter(|c| "dwmy".contains(*c))?;
    let digits = &text[..text.len() - 1];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((digits.parse().ok()?, unit))
}

/// A participation status as one of the known words.
fn known(status: &str) -> &'static str {
    ["delegated"]
        .iter()
        .chain(&STATUSES)
        .find(|k| **k == status)
        .copied()
        .unwrap_or("unknown")
}

fn is_own(p: &Person, own: Option<&str>) -> bool {
    own.is_some_and(|own| {
        p.address
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(own))
    })
}

/// The account's own answer. None where it takes no part, and for an organizer who states none.
fn my_status(people: &[Person], own: Option<&str>) -> Option<&'static str> {
    let me = people.iter().find(|p| is_own(p, own))?;
    match &me.status {
        Some(status) => Some(known(status)),
        // the standard's default for a participant
        None => (!me.organizer).then_some("needs-action"),
    }
}

/// Whether `wanted` (lower case) names this participant: a whole address, a domain (with its
/// subdomains), or part of a name or address.
fn names(p: &Person, wanted: &str) -> bool {
    let address = p.address.as_deref().unwrap_or("");
    let name = p.name.as_deref().unwrap_or("").to_lowercase();
    let (local, domain) = address.rsplit_once('@').unwrap_or((address, ""));
    let in_domain = |d: &str| {
        domain
            .strip_suffix(d)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    if let Some(d) = wanted.strip_prefix('@') {
        in_domain(d)
    } else if wanted.contains('@') && !wanted.ends_with('@') {
        address == wanted
    } else if wanted.contains('.') && !wanted.contains(' ') {
        // not any part of the domain: `example.org` is not `myexample.org`
        in_domain(wanted) || local.contains(wanted) || name.contains(wanted)
    } else {
        name.contains(wanted) || address.contains(wanted)
    }
}

/// The participants for an answer, the organizer first so that a cut list keeps them.
fn people_list(mut people: Vec<Person>, limit: usize) -> Value {
    people.sort_by_key(|p| !p.organizer);
    people
        .iter()
        .take(limit)
        .map(|p| {
            let (address, omitted) = match p.address.as_deref() {
                Some(a) if a.chars().count() <= ADDRESS => (json!(a), false),
                Some(_) => (Value::Null, true),
                None => (Value::Null, false),
            };
            let mut row = json!({
                "name": p.name.as_deref().map(short),
                "address": address,
                "status": p.status.as_deref().map(known),
                "organizer": p.organizer,
            });
            if omitted {
                row["address_omitted"] = json!(true);
            }
            row
        })
        .collect()
}

/// Says where the list goes on, if it does.
fn next_offset(out: &mut Value, offset: usize, shown: usize, total: usize) {
    if offset.saturating_add(shown) < total {
        out["next_offset"] = json!(offset + shown);
    }
}

impl Calc {
    pub fn new(zone: &str, work: Work, sources: Vec<Box<dyn Source>>) -> Result<Calc> {
        work.hours()?;
        Ok(Calc {
            zone: calz::zone(zone)
                .ok_or_else(|| Error::new(format!("time zone {zone:?} is not known")))?,
            zone_name: zone.to_owned(),
            work,
            sources,
            held: Vec::new(),
            current: Timestamp::UNIX_EPOCH,
            stale: None,
            today: None,
        })
    }

    /// What each source that changed its state holds now; nothing is taken over here.
    fn read_changed(&mut self) -> Result<Vec<Option<Loaded>>> {
        let mut out = Vec::new();
        // Where a source has a sign-in, every source is asked, also after one has failed: only so
        // does one that was signed out, or signed in by another person, get to say it. Without one
        // the first failure ends the question, so that the others are not asked in vain.
        let ask_all = self.sources.iter().any(|s| s.signs_in());
        let mut failed: Option<Error> = None;
        // the advice of every source that needs a sign-in
        let mut sign_in: Vec<String> = Vec::new();
        for source in &mut self.sources {
            source.begin();
        }
        for (i, source) in self.sources.iter_mut().enumerate() {
            let held = self.held.get(i).map(|l| l.state.as_str());
            let read = source.state().and_then(|state| {
                if held == Some(state.as_str()) {
                    return Ok(None);
                }
                source.read().map(|data| Some((state, data)))
            });
            let (state, data) = match read {
                Ok(Some(read)) => read,
                Ok(None) => {
                    out.push(None);
                    continue;
                }
                Err(e) if !ask_all => return Err(e),
                Err(e) => {
                    // Told is the advice to sign in, of all that need it; without one the first
                    // failure, unless a later one is about who is asking.
                    if e.1 == Cause::SignIn {
                        sign_in.push(e.0);
                    } else if failed.is_none() || e.1 == Cause::Person {
                        failed = Some(e);
                    }
                    continue;
                }
            };
            let calendars = &data.calendars;
            // of several calendars the first by name, whatever order they came in
            let ids = series_ids(&data.series, |s| {
                calendars
                    .iter()
                    .filter(|c| c.account == s.account && s.calendars.contains(&c.key))
                    .map(|c| c.name.clone())
                    .min()
                    .unwrap_or_default()
            });
            out.push(Some(Loaded {
                state,
                data,
                ids,
                left_out: Vec::new(),
                copies: Vec::new(),
                replaced: Vec::new(),
                replaces: Vec::new(),
            }));
        }
        if !sign_in.is_empty() {
            return Err(Error(sign_in.join("; "), Cause::SignIn));
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// Reads again only what changed its state, all of it before any is taken over. When a source fails,
    /// what was read before is kept, and the answers say so.
    fn refresh(&mut self) -> Result<()> {
        let read = match self.read_changed() {
            Ok(read) => read,
            // signed out, or another person or none: what was read before is not handed on
            Err(e) if matches!(e.1, Cause::Person | Cause::SignIn) => {
                self.held.clear();
                return Err(e);
            }
            Err(e) if self.held.len() == self.sources.len() && !self.held.is_empty() => {
                self.stale = Some(e.0);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let changed = read.iter().any(Option::is_some);
        let mut before = std::mem::take(&mut self.held).into_iter();
        for new in read {
            let old = before.next();
            self.held.extend(new.or(old));
        }
        if changed {
            join(&mut self.held);
        }
        self.current = Timestamp::now();
        self.stale = None;
        Ok(())
    }

    /// Says that an answer comes from what was read before.
    fn say_stale(&self, out: &mut Value) {
        let Some(why) = &self.stale else { return };
        out["stale"] = json!({"as_of": self.local(self.current),
            "why": format!("a source could not be read again, so this is what was read before: {why}")});
        if out.get("certain").is_some() {
            out["certain"] = json!(false);
        }
    }

    /// The zone floating times of one stored event are read in: a file's own for its timed events,
    /// else the person's.
    fn floating_zone<'a>(&'a self, loaded: &'a Loaded, index: usize) -> &'a TimeZone {
        match &loaded.data.file {
            Some(f) if loaded.data.series[index].event["showWithoutTime"] != true => &f.floating,
            _ => &self.zone,
        }
    }

    /// What the file sources looked at could not carry over; whether events may be absent.
    fn not_carried(&self, calendar: Option<&str>) -> (Vec<Value>, bool) {
        let (mut list, mut missing) = (Vec::new(), false);
        for (_, loaded) in self.loaded() {
            let Some(file) = &loaded.data.file else {
                continue;
            };
            let wanted = calendar.is_none_or(|w| {
                loaded
                    .data
                    .calendars
                    .iter()
                    .any(|c| Self::is_calendar(c, w))
            });
            if !wanted {
                continue;
            }
            missing |= file.events_missing;
            if !file.not_carried.is_empty() {
                let kinds: Vec<Value> = file
                    .not_carried
                    .iter()
                    .map(|(kind, count)| json!({"kind": kind, "count": count}))
                    .collect();
                list.push(json!({"source": file.name, "kinds": kinds,
                                 "events_may_be_missing": file.events_missing}));
            }
        }
        (list, missing)
    }

    /// Adds to an answer about a span what was joined and what was not carried over.
    fn say_sources(&self, out: &mut Value, query: &Query, found: &Found) -> bool {
        let shown: BTreeSet<(usize, usize)> = found
            .occurrences
            .iter()
            .map(|(s, o)| (*s, o.index))
            .chain(found.unplaced.iter().map(|(s, u)| (*s, u.index)))
            .collect();
        let joined = shown
            .iter()
            .filter(|&&(s, i)| self.held[s].copies[i].iter().any(|c| c.source != s))
            .count();
        if joined > 0 {
            out["counted_once"] = json!({"events": joined,
                "why": "the same uid is in several sources; each is counted once, the server's version is used"});
        }
        let replaced = shown
            .iter()
            .filter(|&&(s, i)| self.held[s].replaces[i])
            .count();
        if replaced > 0 {
            out["occurrences_overridden"] = json!({"events": replaced,
                "why": "a single occurrence stored by itself is used instead of that occurrence of its series"});
        }
        let (list, missing) = self.not_carried(query.calendar.as_deref());
        if !list.is_empty() {
            out["not_carried"] = Value::Array(list);
        }
        missing
    }

    fn loaded(&self) -> impl Iterator<Item = (usize, &Loaded)> {
        self.held.iter().enumerate()
    }

    /// The calendars an event lies in, by name.
    fn calendars_of(&self, source: usize, index: usize) -> Vec<&Calendar> {
        let loaded = &self.held[source];
        let s = &loaded.data.series[index];
        let mut all: Vec<&Calendar> = loaded
            .data
            .calendars
            .iter()
            .filter(|c| c.account == s.account && s.calendars.contains(&c.key))
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    /// The other versions of an event.
    fn copies(&self, source: usize, index: usize) -> impl Iterator<Item = &Copy> {
        self.held[source].copies[index].iter()
    }

    /// The calendars of an event and of its other versions.
    fn all_calendars<'a>(
        &'a self,
        source: usize,
        index: usize,
        copies: impl Iterator<Item = &'a Copy>,
    ) -> Vec<&'a Calendar> {
        let mut all = self.calendars_of(source, index);
        for copy in copies {
            all.extend(self.calendars_of(copy.source, copy.index));
        }
        all
    }

    fn counts(&self, source: usize, index: usize) -> bool {
        let all = self.calendars_of(source, index);
        all.is_empty() || all.iter().any(|c| c.counts_for_busy)
    }

    fn is_calendar(c: &Calendar, wanted: &str) -> bool {
        c.name.eq_ignore_ascii_case(wanted)
            || id::uuid("calendar", &c.account, &[&c.name]) == wanted
    }

    /// Now; with a fixed `today` its midnight.
    fn now(&self) -> Timestamp {
        self.today
            .and_then(|d| {
                d.to_datetime(Time::midnight())
                    .to_zoned_datetime(self.zone.clone())
                    .ok()
            })
            .map_or_else(Timestamp::now, |z| z.timestamp())
    }

    fn day_start(&self, date: Date, text: &str) -> Result<Timestamp> {
        self.zone
            .to_ambiguous_timestamp(date.to_datetime(Time::midnight()))
            .compatible()
            .or_else(|_| invalid_time(text))
    }

    fn day_end(&self, date: Date, text: &str) -> Result<Timestamp> {
        let next = date.tomorrow().or_else(|_| invalid_time(text))?;
        let at = self
            .zone
            .to_ambiguous_timestamp(next.to_datetime(Time::midnight()));
        let first = at.compatible().or_else(|_| invalid_time(text))?;
        let later = at.later().or_else(|_| invalid_time(text))?;
        // Keep a repeated late evening of `date` when a fall-back just after midnight returns to `date`.
        if later > first
            && later
                .checked_sub(SignedDuration::from_nanos(1))
                .ok()
                .is_some_and(|t| t.to_zoned_datetime(self.zone.clone()).date() == date)
        {
            return Ok(later);
        }
        Ok(first)
    }

    fn date_only(text: &str) -> Option<Date> {
        if back(text).is_none() && !text.contains(['T', 't', ' ', '[']) {
            text.parse().ok()
        } else {
            None
        }
    }

    fn instant(&self, text: &str, end: bool) -> Result<Timestamp> {
        if let Some((n, unit)) = back(text) {
            let span = match unit {
                'd' => jiff::Span::new().try_days(n),
                'w' => jiff::Span::new().try_weeks(n),
                'm' => jiff::Span::new().try_months(n),
                _ => jiff::Span::new().try_years(n),
            };
            let now = self.now().to_zoned_datetime(self.zone.clone());
            return span
                .and_then(|span| now.checked_sub(span))
                .map(|z| z.timestamp())
                .or_else(|_| invalid_time(text));
        }
        if !text.contains(['T', 't', ' ', '[']) {
            let date: Date = text.parse().or_else(|_| invalid_time(text))?;
            return if end {
                self.day_end(date, text)
            } else {
                self.day_start(date, text)
            };
        }
        // an offset or zone that is given counts, not the person's zone
        if let Ok(at) = text.parse::<Timestamp>() {
            return Ok(at);
        }
        if text.contains('[') {
            return text
                .parse::<jiff::ZonedDateTime>()
                .map(|z| z.timestamp())
                .or_else(|_| invalid_time(text));
        }
        let at: DateTime = text.parse().or_else(|_| invalid_time(text))?;
        at.to_zoned_datetime(self.zone.clone())
            .map(|z| z.timestamp())
            .or_else(|_| invalid_time(text))
    }

    /// The span asked for. Without `before`: seven days on, or up to now where `after` is a span back.
    /// Without `after`: from today, or the seven days before a `before` that is already past.
    pub fn span(&self, query: &Query) -> Result<(Timestamp, Timestamp)> {
        let now = self.now();
        let today = now.to_zoned_datetime(self.zone.clone()).date();
        let week = |t: Timestamp, days: i64| {
            t.to_zoned_datetime(self.zone.clone())
                .checked_add(days.days())
                .map(|z| z.timestamp())
                .map_err(|e| Error::new(e.to_string()))
        };
        let after = query.after.as_deref();
        let before = query.before.as_deref();
        let after_date = after.and_then(Self::date_only);
        let before_date = before.and_then(Self::date_only);
        let before = before.map(|t| self.instant(t, true)).transpose()?;
        let (from, from_date) = match (after, before) {
            (Some(text), _) => (self.instant(text, false)?, after_date),
            (None, Some(b)) if b <= now => {
                let start = match before_date {
                    Some(d) => {
                        let first = d
                            .checked_sub(6.days())
                            .map_err(|e| Error::new(e.to_string()))?;
                        self.day_start(first, &first.to_string())?
                    }
                    None => week(b, -7)?,
                };
                (start, None)
            }
            (None, _) => (self.day_start(today, &today.to_string())?, Some(today)),
        };
        let to = match before {
            Some(to) => to,
            None if after.and_then(back).is_some() => now,
            None => match from_date {
                Some(d) => {
                    let last = d
                        .checked_add(6.days())
                        .map_err(|e| Error::new(e.to_string()))?;
                    self.day_end(last, &last.to_string())?
                }
                None => week(from, 7)?,
            },
        };
        if to <= from {
            return error("the span ends before it starts. `after` is the earlier time.");
        }
        if to.as_second() - from.as_second() > 11 * 366 * 86_400 {
            return error("a span is at most eleven years. Narrow it with `after` and `before`.");
        }
        Ok((from, to))
    }

    fn local(&self, t: Timestamp) -> String {
        let z = t.to_zoned_datetime(self.zone.clone());
        if z.second() == 0 && z.subsec_nanosecond() == 0 {
            z.strftime("%Y-%m-%dT%H:%M%:z").to_string()
        } else if z.subsec_nanosecond() == 0 {
            z.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
        } else {
            let frac = format!("{:09}", z.subsec_nanosecond());
            let frac = frac.trim_end_matches('0');
            format!(
                "{}.{frac}{}",
                z.strftime("%Y-%m-%dT%H:%M:%S"),
                z.strftime("%:z")
            )
        }
    }

    fn wanted_calendar<'a>(
        &'a self,
        query: &Query,
        source: usize,
        index: usize,
        copies: impl Iterator<Item = &'a Copy>,
    ) -> bool {
        let Some(wanted) = &query.calendar else {
            return true;
        };
        self.all_calendars(source, index, copies)
            .iter()
            .any(|c| Self::is_calendar(c, wanted))
    }

    fn check_calendar(&self, query: &Query) -> Result<()> {
        let Some(wanted) = &query.calendar else {
            return Ok(());
        };
        let known = self
            .loaded()
            .flat_map(|(_, l)| &l.data.calendars)
            .any(|c| Self::is_calendar(c, wanted));
        if known {
            Ok(())
        } else {
            error("there is no such calendar. `calendars` lists their names and ids.")
        }
    }

    fn owner_of(&self, source: usize, index: usize) -> Option<&str> {
        let loaded = &self.held[source];
        match &loaded.data.file {
            Some(file) => file.address.as_deref(),
            None => Some(&loaded.data.series[index].account),
        }
    }

    /// Whether title, place or description has `text`, and another than the account itself has `person`.
    fn matches(event: &Members, own: Option<&str>, text: Option<&str>, person: &[String]) -> bool {
        let has = |v: Option<&str>, t: &str| v.is_some_and(|v| v.to_lowercase().contains(t));
        text.is_none_or(|t| {
            has(Some(&expand::title(event)), t)
                || has(expand::location(event).as_deref(), t)
                || has(Some(&expand::text(event, "description")), t)
        }) && (person.is_empty()
            || expand::people(event)
                .iter()
                .any(|p| !is_own(p, own) && person.iter().any(|w| names(p, w))))
    }

    fn event_zone(&self, source: usize, index: usize) -> TimeZone {
        let event = &self.held[source].data.series[index].event;
        ["recurrenceIdTimeZone", "timeZone"]
            .iter()
            .find_map(|k| event[*k].as_str().and_then(calz::zone))
            .unwrap_or_else(|| self.floating_zone(&self.held[source], index).clone())
    }

    fn copy_status(&self, source: usize, o: &Occurrence, copy: &Copy) -> Option<&'static str> {
        let own = self.owner_of(copy.source, copy.index)?;
        let series = &self.held[copy.source].data.series[copy.index].event;
        let base = series.as_object()?;
        if o.recurrence_id.is_none() && !is_recurring(series) {
            return my_status(&expand::people(&Members::new(base.clone())), Some(own));
        }
        let copy_zone = self.event_zone(copy.source, copy.index);
        let copy_at: DateTime = match o.recurrence_id.as_deref() {
            Some(rid) => {
                let rid_dt: DateTime = rid.parse().ok()?;
                let win_zone = self.event_zone(source, o.index);
                if win_zone == copy_zone {
                    rid_dt
                } else {
                    win_zone
                        .to_ambiguous_timestamp(rid_dt)
                        .compatible()
                        .ok()?
                        .to_zoned_datetime(copy_zone.clone())
                        .datetime()
                }
            }
            None => o.start.to_zoned_datetime(copy_zone.clone()).datetime(),
        };
        if !is_recurring(series) {
            let own_at: DateTime = lone_occurrence(series)
                .or_else(|| series["start"].as_str())?
                .parse()
                .ok()?;
            if own_at != copy_at {
                return None;
            }
            return my_status(&expand::people(&Members::new(base.clone())), Some(own));
        }
        let copy_key = copy_at.strftime("%Y-%m-%dT%H:%M:%S").to_string();
        if series["recurrenceOverrides"][&copy_key]["excluded"] == true {
            return None;
        }
        let mut times = vec![copy_at];
        times.extend(
            series["recurrenceOverrides"][&copy_key]["start"]
                .as_str()
                .and_then(|t| t.parse::<DateTime>().ok()),
        );
        let around = |at: Option<&DateTime>, days: i64| {
            at.and_then(|at| at.to_zoned_datetime(copy_zone.clone()).ok())
                .and_then(|z| z.checked_add(days.days()).ok())
                .map(|z| z.timestamp())
        };
        let (Some(from), Some(to)) = (
            around(times.iter().min(), -2),
            around(times.iter().max(), 2),
        ) else {
            return None;
        };
        let found = calz::expand(
            base,
            (from, to),
            self.floating_zone(&self.held[copy.source], copy.index),
        );
        let occ = found
            .occurrences
            .into_iter()
            .find(|occ| occ.recurrence_id.as_deref() == Some(copy_key.as_str()))?;
        my_status(&expand::people(&occ.event), Some(own))
    }

    fn occurrence_my_status(
        &self,
        calendar: Option<&str>,
        source: usize,
        o: &Occurrence,
    ) -> Option<&'static str> {
        let win_status = self
            .owner_of(source, o.index)
            .and_then(|own| my_status(&o.people(), Some(own)));
        if let Some(wanted) = calendar {
            let win_in_wanted = self
                .calendars_of(source, o.index)
                .iter()
                .any(|c| Self::is_calendar(c, wanted));
            if win_in_wanted && win_status.is_some() {
                return win_status;
            }
            if let Some(status) = self
                .copies(source, o.index)
                .filter(|c| c.source != source)
                .filter(|c| {
                    self.calendars_of(c.source, c.index)
                        .iter()
                        .any(|cal| Self::is_calendar(cal, wanted))
                })
                .find_map(|c| self.copy_status(source, o, c))
            {
                return Some(status);
            }
            return win_in_wanted.then_some(win_status).flatten();
        }
        win_status.or_else(|| {
            self.copies(source, o.index)
                .filter(|c| c.source != source)
                .find_map(|c| self.copy_status(source, o, c))
        })
    }

    /// Whether the query keeps the occurrence, by its own version or by another source's.
    fn keeps(&self, query: &Query, source: usize, o: &Occurrence) -> bool {
        let id = o.recurrence_id.as_deref();
        if !self.wanted_calendar(query, source, o.index, self.copies(source, o.index)) {
            return false;
        }
        let text = query.text.as_ref().map(|t| t.to_lowercase());
        let person: Vec<String> = query.person.iter().map(|t| t.to_lowercase()).collect();
        if let Some(wanted) = &query.my_status
            && self.occurrence_my_status(query.calendar.as_deref(), source, o)
                != Some(wanted.as_str())
        {
            return false;
        }
        let matches = |event: &Members, source, index| {
            let own = self.owner_of(source, index);
            Self::matches(event, own, text.as_deref(), &person)
        };
        matches(&o.event, source, o.index)
            || self.copies(source, o.index).any(|copy| {
                let event = &self.held[copy.source].data.series[copy.index].event;
                let change = id.map(|id| &event["recurrenceOverrides"][id]);
                [Some(event), change].into_iter().flatten().any(|v| {
                    v.as_object()
                        .is_some_and(|m| matches(&Members::new(m.clone()), copy.source, copy.index))
                })
            })
    }

    fn expand_one(
        &self,
        source: usize,
        index: usize,
        span: (Timestamp, Timestamp),
        occurrences: &mut Vec<Occurrence>,
        unplaced: &mut Vec<Unplaced>,
    ) {
        let loaded = &self.held[source];
        let start = occurrences.len();
        expand(
            &loaded.data.series[index],
            index,
            &loaded.ids[index],
            span,
            self.floating_zone(loaded, index),
            occurrences,
            unplaced,
        );
        let replaced = &loaded.replaced[index];
        if !replaced.is_empty() {
            let mut own = occurrences.split_off(start);
            own.retain(|o| {
                !o.recurrence_id
                    .as_ref()
                    .is_some_and(|r| replaced.contains(r))
            });
            occurrences.append(&mut own);
        }
    }

    fn find_loaded(&self, query: &Query, from: Timestamp, to: Timestamp) -> Found {
        let mut found = Found {
            occurrences: Vec::new(),
            unplaced: Vec::new(),
        };
        for (source, loaded) in self.loaded() {
            let (mut occurrences, mut unplaced) = (Vec::new(), Vec::new());
            for index in 0..loaded.data.series.len() {
                let copies = loaded.copies[index].iter();
                if loaded.left_out[index] || !self.wanted_calendar(query, source, index, copies) {
                    continue;
                }
                self.expand_one(source, index, (from, to), &mut occurrences, &mut unplaced);
            }
            found.occurrences.extend(
                occurrences
                    .into_iter()
                    .filter(|o| self.keeps(query, source, o))
                    .map(|o| (source, o)),
            );
            found
                .unplaced
                .extend(unplaced.into_iter().map(|u| (source, u)));
        }
        found
            .occurrences
            .sort_by(|a, b| (a.1.start, &a.1.id).cmp(&(b.1.start, &b.1.id)));
        found
    }

    /// Everything overlapping the span that the query keeps, sorted by start.
    fn find(&mut self, query: &Query, from: Timestamp, to: Timestamp) -> Result<Found> {
        if query.person.iter().any(|p| p.trim().is_empty()) {
            return error("a person is an address, a domain or part of a name, not empty.");
        }
        self.refresh()?;
        self.check_calendar(query)?;
        Ok(self.find_loaded(query, from, to))
    }

    fn unplaced(&self, all: &[(usize, Unplaced)]) -> Value {
        let list: Vec<Value> = all
            .iter()
            .take(20)
            .map(|(s, u)| {
                let mut theirs =
                    json!({"title": short(&u.title), "local_start": short(&u.local_start)});
                if let Some(detail) = &u.detail {
                    theirs["detail"] = json!(short(detail));
                }
                let mut row = json!({"id": u.id, "why": u.why, "their_text": theirs});
                self.identify(&mut row, *s, u.index, None);
                row
            })
            .collect();
        json!({"total": all.len(), "events": list})
    }

    fn item(&self, source: usize, o: &Occurrence, calendar: Option<&str>) -> Value {
        let calendars = self.calendars_of(source, o.index);
        let mut item = json!({
            "id": o.id,
            "calendar": calendars.first().map(|c| short(&c.name)),
            "status": o.status(),
            "busy": o.busy(self.owner_of(source, o.index)) && self.counts(source, o.index),
            "their_text": {"title": short(&o.title())},
        });
        if calendars.len() > 1 {
            item["calendars"] = calendars.iter().map(|c| short(&c.name)).collect();
        }
        if o.all_day {
            // dates, as the event states them
            let zone = o
                .zone
                .as_deref()
                .and_then(|z| TimeZone::get(z).ok())
                .unwrap_or_else(|| self.zone.clone());
            let first = o.start.to_zoned_datetime(zone.clone()).date();
            let after = o.end.to_zoned_datetime(zone).date();
            item["all_day"] = json!(true);
            item["first_day"] = json!(first.to_string());
            item["last_day"] = json!(
                after
                    .yesterday()
                    .map_or(first, |d| d.max(first))
                    .to_string()
            );
        } else {
            item["start"] = json!(self.local(o.start));
            item["end"] = json!(self.local(o.end));
        }
        if let Some(zone) = &o.zone
            && *zone != self.zone_name
        {
            // the database's own name, not the event's spelling
            item["event_zone"] = json!(
                TimeZone::get(zone)
                    .ok()
                    .and_then(|z| z.iana_name().map(str::to_owned))
            );
        }
        if o.zone.is_none() && !o.all_day {
            item["floating"] = json!(true);
        }
        if o.recurrence_id.is_some() {
            item["series"] = json!(o.series);
        }
        let also: BTreeSet<&str> = self
            .copies(source, o.index)
            .filter(|c| c.source != source)
            .filter_map(|c| self.held[c.source].data.file.as_ref())
            .map(|f| f.name.as_str())
            .collect();
        if !also.is_empty() {
            item["also_in"] = json!(also);
        }
        if self.held[source].replaces[o.index] {
            item["overrides_series_occurrence"] = json!(true);
        }
        if let Some(place) = o.location() {
            item["their_text"]["location"] = json!(short(&place));
        }
        self.identify(&mut item, source, o.index, o.recurrence_id.as_deref());
        let people = o.people();
        item["people_total"] = json!(people.len());
        if let Some(status) = self.occurrence_my_status(calendar, source, o) {
            item["my_status"] = json!(status);
        }
        item["their_text"]["people"] = people_list(people, ROW_PEOPLE);
        item
    }

    /// What another tool opens the event by. These values are untrusted event data, kept at top level as keys.
    fn identify(&self, out: &mut Value, source: usize, index: usize, recurrence_id: Option<&str>) {
        let uid = self.held[source].data.series[index].event["uid"].as_str();
        if let Some(uid) = uid.filter(|u| u.len() <= UID) {
            out["uid"] = json!(uid);
        }
        if let Some(at) = recurrence_id {
            out["recurrence_id"] = json!(short(at));
        }
    }

    /// Only `limit` and `offset` of the query count.
    pub fn calendars(&mut self, query: &Query) -> Result<Value> {
        self.refresh()?;
        let mut list = Vec::new();
        for (source, loaded) in self.loaded() {
            for c in &loaded.data.calendars {
                let events = loaded
                    .data
                    .series
                    .iter()
                    .filter(|s| s.account == c.account && s.calendars.contains(&c.key))
                    .count();
                let mut row = json!({"id": id::uuid("calendar", &c.account, &[&c.name]), "name": short(&c.name),
                                     "account": c.account, "stored_events": events,
                                     "counts_for_busy": c.counts_for_busy});
                if loaded.data.file.is_some() {
                    row["file"] = json!(true);
                    row["left_out_as_in_another_source"] =
                        json!(loaded.left_out.iter().filter(|o| **o).count());
                }
                let sort_key = (
                    source,
                    c.account.to_lowercase(),
                    c.account.as_str(),
                    c.name.to_lowercase(),
                    c.name.as_str(),
                    c.key.as_str(),
                );
                list.push((sort_key, row));
            }
        }
        list.sort_by(|a, b| a.0.cmp(&b.0));
        let total = list.len();
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(200).clamp(1, 500);
        let list: Vec<Value> = list
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, row)| row)
            .collect();
        let shown = list.len();
        let mut out =
            json!({"zone": self.zone_name, "total": total, "offset": offset, "calendars": list});
        next_offset(&mut out, offset, shown, total);
        let (not_carried, _) = self.not_carried(None);
        if !not_carried.is_empty() {
            out["not_carried"] = Value::Array(not_carried);
        }
        self.say_stale(&mut out);
        Ok(out)
    }

    pub fn events(&mut self, query: &Query) -> Result<Value> {
        let (from, to) = self.span(query)?;
        let found = self.find(query, from, to)?;
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(20).clamp(1, 200);
        let events: Vec<Value> = found
            .occurrences
            .iter()
            .skip(offset)
            .take(limit)
            .map(|(s, o)| self.item(*s, o, query.calendar.as_deref()))
            .collect();
        let (shown, total) = (events.len(), found.occurrences.len());
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to),
                             "total": total, "offset": offset, "events": events});
        next_offset(&mut out, offset, shown, total);
        if !found.unplaced.is_empty() {
            out["unplaced"] = self.unplaced(&found.unplaced);
        }
        self.say_sources(&mut out, query, &found);
        self.say_stale(&mut out);
        Ok(out)
    }

    /// The stored events that are looked at and fit.
    fn stored(&self, fits: impl Fn(&Loaded, usize) -> bool) -> Vec<(usize, usize)> {
        let mut all = Vec::new();
        for (source, loaded) in self.loaded() {
            all.extend(
                (0..loaded.ids.len())
                    .filter(|&i| !loaded.left_out[i] && fits(loaded, i))
                    .map(|i| (source, i)),
            );
        }
        all
    }

    /// A stored event as it is; a single one with its placed times.
    fn whole_event(&self, source: usize, index: usize, text_from: usize) -> Value {
        let loaded = &self.held[source];
        let series = &loaded.data.series[index];
        let wanted = &loaded.ids[index];
        let (mut one, mut none) = (Vec::new(), Vec::new());
        let now = Timestamp::now();
        let wide = (
            Timestamp::UNIX_EPOCH - (60 * 366 * 24).hours(),
            now + (80 * 366 * 24).hours(),
        );
        if ["recurrenceRule", "recurrenceRules", "recurrenceOverrides"]
            .iter()
            .all(|k| series.event[*k].is_null())
        {
            let zone = self.floating_zone(loaded, index);
            expand(series, index, wanted, wide, zone, &mut one, &mut none);
        }
        self.full(wanted, text_from, source, index, one.pop())
    }

    /// One event, or the list where several have the same name for it.
    fn answer_event(&self, mut all: Vec<Value>, id: Option<&str>, none: &str) -> Result<Value> {
        let mut out = match all.len() {
            0 => return error(none),
            1 => all.remove(0),
            n => {
                let mut list = json!({"total": n, "events": all});
                if let Some(id) = id {
                    list["id"] = json!(id);
                }
                list
            }
        };
        out["zone"] = json!(self.zone_name);
        self.say_stale(&mut out);
        Ok(out)
    }

    /// One event or occurrence by id; its description from `text_from` on.
    pub fn event(&mut self, wanted: &str, text_from: usize) -> Result<Value> {
        self.refresh()?;
        let stored = self.stored(|l, i| l.ids[i] == wanted);
        let mut all: Vec<Value> = stored
            .into_iter()
            .map(|(s, i)| self.whole_event(s, i, text_from))
            .collect();
        if all.is_empty() {
            // an occurrence id: looked for in eleven years around today
            let now = Timestamp::now();
            let (from, to) = (now - (5 * 366 * 24).hours(), now + (6 * 366 * 24).hours());
            let found = self.find_loaded(&Query::default(), from, to);
            all = found
                .occurrences
                .into_iter()
                .filter(|(_, o)| o.id == wanted)
                .map(|(s, o)| self.full(wanted, text_from, s, o.index, Some(o)))
                .collect();
        }
        self.answer_event(
            all,
            Some(wanted),
            "there is no event with this id. An id comes from `events` (occurrences are found five years back and ahead); what another tool named is opened with `uid` and `recurrence_id` instead.",
        )
    }

    /// The same by the event's `uid`, as another tool names it; `recurrence_id` picks one occurrence.
    pub fn event_by_uid(
        &mut self,
        uid: &str,
        recurrence_id: Option<&str>,
        text_from: usize,
    ) -> Result<Value> {
        self.refresh()?;
        let stored = self.stored(|l, i| l.data.series[i].event["uid"] == uid);
        if stored.is_empty() {
            return error(
                "there is no event with this uid in the configured calendars. `calendars` lists what is read, and `events` with `text` or `person` finds an event by what it says.",
            );
        }
        let Some(wanted) = recurrence_id else {
            // the series itself; where only single occurrences are stored, those
            let series: Vec<(usize, usize)> = stored
                .iter()
                .copied()
                .filter(|&(s, i)| lone_occurrence(&self.held[s].data.series[i].event).is_none())
                .collect();
            let all = if series.is_empty() { stored } else { series };
            let all = all
                .into_iter()
                .map(|(s, i)| self.whole_event(s, i, text_from))
                .collect();
            return self.answer_event(all, None, "there is no event with this uid.");
        };
        // as given here, a time in the event's own zone; with an offset, the same instant
        let instant = wanted.parse::<Timestamp>().ok().or_else(|| {
            wanted.contains('[').then(|| {
                wanted
                    .parse::<jiff::ZonedDateTime>()
                    .ok()
                    .map(|z| z.timestamp())
            })?
        });
        let local = wanted.parse::<DateTime>().ok();
        if instant.is_none() && local.is_none() {
            return invalid_time(wanted);
        }
        // the times to look around: the named one, and where it was moved to
        let mut times = Vec::new();
        for &(s, i) in &stored {
            let event = &self.held[s].data.series[i].event;
            let zone = self.event_zone(s, i);
            let Some(at) = instant
                .map(|t| t.to_zoned_datetime(zone).datetime())
                .or(local)
            else {
                continue;
            };
            times.push(at);
            let key = at.strftime("%Y-%m-%dT%H:%M:%S").to_string();
            let moved = match lone_occurrence(event) {
                Some(_) => &event["start"],
                None => &event["recurrenceOverrides"][&key]["start"],
            };
            times.extend(moved.as_str().and_then(|t| t.parse::<DateTime>().ok()));
        }
        let around = |at: Option<&DateTime>, days: i64| {
            at.and_then(|at| at.to_zoned_datetime(self.zone.clone()).ok())
                .and_then(|z| z.checked_add(days.days()).ok())
                .map(|z| z.timestamp())
        };
        let (Some(from), Some(to)) = (
            around(times.iter().min(), -2),
            around(times.iter().max(), 2),
        ) else {
            return invalid_time(wanted);
        };
        let mut tagged = Vec::new();
        let mut unplaced = Vec::new();
        for &(s, i) in &stored {
            let mut own = Vec::new();
            let mut own_unplaced = Vec::new();
            self.expand_one(s, i, (from, to), &mut own, &mut own_unplaced);
            tagged.extend(own.into_iter().map(|o| (s, o)));
            unplaced.extend(own_unplaced.into_iter().map(|u| (s, u)));
        }
        let mut matched: Vec<(usize, Occurrence)> = tagged
            .into_iter()
            .filter(|(s, o)| {
                let Some(r) = o
                    .recurrence_id
                    .as_deref()
                    .and_then(|r| r.parse::<DateTime>().ok())
                else {
                    return false;
                };
                if let Some(want_ts) = instant {
                    let zone = self.event_zone(*s, o.index);
                    zone.to_ambiguous_timestamp(r).compatible().ok() == Some(want_ts)
                } else {
                    local == Some(r)
                }
            })
            .collect();
        matched.sort_by(|a, b| (a.1.start, &a.1.id).cmp(&(b.1.start, &b.1.id)));
        if matched.is_empty() && !unplaced.is_empty() {
            let reasons: BTreeSet<&str> = unplaced.iter().map(|(_, u)| u.why).collect();
            let reasons: Vec<&str> = reasons.into_iter().collect();
            return error(format!(
                "the event with this uid could not be expanded ({}), so it is not known whether it has an occurrence at this recurrence_id. Leave `recurrence_id` out to see the series and its rule.",
                reasons.join("; ")
            ));
        }
        let all = matched
            .into_iter()
            .map(|(s, o)| {
                let id = o.id.clone();
                self.full(&id, text_from, s, o.index, Some(o))
            })
            .collect();
        let mut out = self.answer_event(
            all,
            None,
            "the event with this uid has no occurrence at this recurrence_id. Leave `recurrence_id` out to see the series and its rule, or list its times with `events`.",
        )?;
        if !unplaced.is_empty() {
            out["unplaced"] = self.unplaced(&unplaced);
        }
        Ok(out)
    }

    /// Everything about one stored event, or one occurrence of it.
    fn full(
        &self,
        wanted: &str,
        text_from: usize,
        source: usize,
        index: usize,
        occurrence: Option<Occurrence>,
    ) -> Value {
        let now = Timestamp::UNIX_EPOCH;
        let loaded = &self.held[source];
        let s = &loaded.data.series[index];
        let base: Map<String, Value> = s.event.as_object().cloned().unwrap_or_default();
        let shown = occurrence
            .as_ref()
            .map_or_else(|| Members::new(base.clone()), |o| o.event.clone());
        let mut out = match &occurrence {
            Some(o) => self.item(source, o, None),
            None => {
                let mut theirs = json!({});
                for (member, key) in [
                    ("start", "local_start"),
                    ("timeZone", "event_zone"),
                    ("duration", "duration"),
                ] {
                    if let Some(text) = shown.get(member).as_deref().and_then(Value::as_str) {
                        theirs[key] = json!(short(text));
                    }
                }
                json!({"id": wanted,
                       "calendar": self.calendars_of(source, index).first().map(|c| short(&c.name)),
                       "status": status(shown.get("status").as_deref()),
                       "all_day": shown.get("showWithoutTime").as_deref() == Some(&Value::Bool(true)),
                       "their_text": theirs})
            }
        };
        let rule = ["recurrenceRule", "recurrenceRules"]
            .iter()
            .find_map(|k| base.get(*k).filter(|r| !r.is_null()));
        let view = occurrence.clone().unwrap_or_else(|| Occurrence {
            id: wanted.to_owned(),
            series: wanted.to_owned(),
            index,
            recurrence_id: None,
            start: now,
            end: now,
            all_day: false,
            zone: None,
            event: shown.clone(),
        });
        let people = view.people();
        if occurrence.is_none() {
            self.identify(&mut out, source, index, lone_occurrence(&s.event));
            if let Some(status) = my_status(&people, self.owner_of(source, index)) {
                out["my_status"] = json!(status);
            }
        }
        if let Some(rule) = rule {
            out["recurring"] = json!(true);
            out["their_text"]["recurrence_rule"] = json!(cut(&rule.to_string(), 0, RULE).0);
        }
        out["their_text"]["title"] = json!(short(&view.title()));
        out["people_total"] = json!(people.len());
        out["their_text"]["people"] = people_list(people, 50);
        let description = view.event.get("description");
        if let Some(text) = description.as_deref().and_then(Value::as_str) {
            let (part, next) = cut(text, text_from, TEXT);
            out["their_text"]["description"] = json!(part);
            if let Some(next) = next {
                out["description_continues_at"] = json!(next);
            }
        }
        out
    }

    /// Free times inside working hours.
    pub fn free(&mut self, query: &Query, minutes: u32) -> Result<Value> {
        if query.text.is_some() || !query.person.is_empty() || query.my_status.is_some() {
            return error(FREE_FILTERS);
        }
        let (from, to) = self.span(query)?;
        let found = self.find(query, from, to)?;
        let busy = merge_spans(
            found
                .occurrences
                .iter()
                .filter(|(s, o)| o.busy(self.owner_of(*s, o.index)) && self.counts(*s, o.index))
                .map(|(_, o)| (o.start, o.end))
                .collect(),
        );
        let (open, close) = self.work.hours()?;
        let mut free = Vec::new();
        let mut date = from.to_zoned_datetime(self.zone.clone()).date();
        let last = to.to_zoned_datetime(self.zone.clone()).date();
        while date <= last {
            let day = DAYS[date.weekday().to_monday_zero_offset() as usize];
            if self.work.days.iter().any(|d| d == day) {
                let at = |t: Time| {
                    date.to_datetime(t)
                        .to_zoned_datetime(self.zone.clone())
                        .map(|z| z.timestamp())
                        .map_err(|e| Error::new(e.to_string()))
                };
                let mut begin = at(open)?.max(from);
                let end = at(close)?.min(to);
                let first = busy.partition_point(|b| b.1 <= begin);
                for b in busy[first..].iter().take_while(|b| b.0 < end) {
                    push(&mut free, begin, b.0, minutes);
                    begin = begin.max(b.1);
                }
                push(&mut free, begin, end, minutes);
            }
            date = date.tomorrow().map_err(|e| Error::new(e.to_string()))?;
        }
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(50).clamp(1, 500);
        let shown: Vec<Value> = free
            .iter()
            .skip(offset)
            .take(limit)
            .map(|(a, b): &(Timestamp, Timestamp)| {
                json!({
                    "start": self.local(*a),
                    "end": self.local(*b),
                    "minutes": b.duration_since(*a).as_secs() / 60,
                })
            })
            .collect();
        let (count, total) = (shown.len(), free.len());
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to),
                             "working_hours": {"days": self.work.days, "from": self.work.from, "to": self.work.to},
                             "certain": found.unplaced.is_empty(), "total": total, "offset": offset, "free": shown});
        next_offset(&mut out, offset, count, total);
        if self.say_sources(&mut out, query, &found) {
            out["certain"] = json!(false);
            out["warning"] = json!(
                "a file could not be read whole: a slot given here may be taken by a missing event"
            );
        }
        if let Some(wanted) = &query.calendar {
            let looked: std::collections::BTreeSet<String> = self
                .loaded()
                .flat_map(|(_, l)| &l.data.calendars)
                .filter(|c| Self::is_calendar(c, wanted))
                .map(|c| short(&c.name))
                .collect();
            out["only_calendars"] = json!(looked);
            out["note"] = json!(
                "only these calendars were looked at: events of other calendars may take a slot given here"
            );
        }
        if !found.unplaced.is_empty() {
            out["warning"] = json!(
                "some events cannot be placed in time: a slot given here may be taken by one of them"
            );
            out["unplaced"] = self.unplaced(&found.unplaced);
        }
        self.say_stale(&mut out);
        Ok(out)
    }

    /// The calendars an occurrence is counted under: its own, and those of other versions of it when one
    /// calendar is asked for.
    fn counted_calendars<'a>(
        &'a self,
        query: &Query,
        source: usize,
        o: &'a Occurrence,
    ) -> Vec<&'a Calendar> {
        if query.calendar.is_none() {
            return self.calendars_of(source, o.index);
        }
        let copies = self.copies(source, o.index);
        let mut all = self.all_calendars(source, o.index, copies);
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all.dedup_by(|a, b| a.name == b.name);
        all
    }

    /// Hours of timed events that are not cancelled or declined, cut to the span.
    pub fn count(&mut self, query: &Query, by: &str) -> Result<Value> {
        if !["calendar", "person", "month"].contains(&by) {
            return error("`by` is calendar, person or month.");
        }
        let (from, to) = self.span(query)?;
        let found = self.find(query, from, to)?;
        // (milliseconds, timed events, all-day events)
        let mut groups = BTreeMap::<String, (i64, u64, u64)>::new();
        let (mut total, mut days, mut people_omitted) = (0i64, 0u64, 0u64);
        for (source, o) in &found.occurrences {
            let own = self.owner_of(*source, o.index);
            let declined = own.is_some_and(|own| {
                o.people().iter().any(|p| {
                    p.status.as_deref() == Some("declined")
                        && p.address
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(own))
                })
            });
            if o.status() == "cancelled" || declined {
                continue;
            }
            let (a, b) = (o.start.max(from), o.end.min(to));
            let length = if o.all_day {
                0
            } else {
                (b.as_millisecond() - a.as_millisecond()).max(0)
            };
            if o.all_day {
                days += 1;
            }
            total += length;
            let mut keys: Vec<(String, i64)> = Vec::new();
            match by {
                "calendar" => keys.extend(
                    self.counted_calendars(query, *source, o)
                        .into_iter()
                        .filter(|c| {
                            query
                                .calendar
                                .as_ref()
                                .is_none_or(|w| Self::is_calendar(c, w))
                        })
                        .map(|c| (short(&c.name), length)),
                ),
                "person" => {
                    let mut people: Vec<String> = Vec::new();
                    for p in o.people().into_iter().filter(|p| !is_own(p, own)) {
                        match p.address {
                            Some(a) if a.chars().count() <= ADDRESS => people.push(a),
                            Some(_) => {
                                if let Some(name) =
                                    p.name.as_deref().filter(|n| !n.trim().is_empty())
                                {
                                    people.push(short(name));
                                } else {
                                    people_omitted += 1;
                                }
                            }
                            None => {
                                if let Some(name) =
                                    p.name.as_deref().filter(|n| !n.trim().is_empty())
                                {
                                    people.push(short(name));
                                }
                            }
                        }
                    }
                    people.sort();
                    people.dedup();
                    keys.extend(people.into_iter().map(|p| (p, length)));
                }
                _ => {
                    // an event across a month's end is shared between the months
                    let mut at = a;
                    loop {
                        let here = at.to_zoned_datetime(self.zone.clone());
                        let next = here
                            .date()
                            .first_of_month()
                            .checked_add(1.month())
                            .and_then(|d| {
                                d.to_datetime(Time::midnight())
                                    .to_zoned_datetime(self.zone.clone())
                            })
                            .map_err(|e| Error::new(e.to_string()))?
                            .timestamp();
                        let part = if o.all_day {
                            0
                        } else {
                            (next.min(b).as_millisecond() - at.as_millisecond()).max(0)
                        };
                        keys.push((here.strftime("%Y-%m").to_string(), part));
                        if next >= b {
                            break;
                        }
                        at = next;
                    }
                }
            }
            for (key, part) in keys {
                let g = groups.entry(key).or_default();
                g.0 += part;
                if o.all_day { g.2 += 1 } else { g.1 += 1 }
            }
        }
        let hours = |ms: i64| (ms as f64 / 36_000.0).round() / 100.0;
        let mut rows: Vec<(String, (i64, u64, u64))> = groups.into_iter().collect();
        if by != "month" {
            rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
        }
        let exceed = rows.iter().map(|r| r.1.0).sum::<i64>() > total
            || rows.iter().map(|r| r.1.2).sum::<u64>() > days;
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(50).clamp(1, 500);
        // a person's name is their text, and their text is always an object
        let named = |k: &String| match by {
            "person" => ("their_text", json!({"person": k})),
            _ => (by, json!(k)),
        };
        let shown: Vec<Value> = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|(k, v)| {
                let (label, key) = named(k);
                json!({label: key, "hours": hours(v.0), "events": v.1, "all_day_events": v.2})
            })
            .collect();
        let (count, total_groups) = (shown.len(), rows.len());
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to), "by": by,
                             "total_hours": hours(total), "all_day_events": days,
                             "total": total_groups, "groups_total": total_groups, "offset": offset, "groups": shown,
                             "rows_exceed_total": exceed,
                             "certain": found.unplaced.is_empty()});
        next_offset(&mut out, offset, count, total_groups);
        if people_omitted > 0 {
            out["people_omitted"] = json!(people_omitted);
        }
        if !found.unplaced.is_empty() {
            out["unplaced"] = self.unplaced(&found.unplaced);
        }
        if self.say_sources(&mut out, query, &found) {
            out["certain"] = json!(false);
        }
        self.say_stale(&mut out);
        Ok(out)
    }
}

fn merge_spans(mut spans: Vec<(Timestamp, Timestamp)>) -> Vec<(Timestamp, Timestamp)> {
    spans.sort_unstable();
    let mut out: Vec<(Timestamp, Timestamp)> = Vec::new();
    for (start, end) in spans {
        if end <= start {
            continue;
        }
        if let Some(last) = out.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            out.push((start, end));
        }
    }
    out
}

fn push(free: &mut Vec<(Timestamp, Timestamp)>, from: Timestamp, to: Timestamp, minutes: u32) {
    if to.duration_since(from) >= SignedDuration::from_secs(i64::from(minutes.max(1)) * 60) {
        free.push((from, to));
    }
}

/// `length` characters from character `from`, and where to go on.
fn cut(text: &str, from: usize, length: usize) -> (String, Option<usize>) {
    let mut rest = text.chars().skip(from);
    let part: String = rest.by_ref().take(length).collect();
    (part, rest.next().map(|_| from + length))
}
