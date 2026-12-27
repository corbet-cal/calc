//! The questions: calendars, events, one event, free times, hours.

use crate::config::{DAYS, Work};
use crate::expand::{self, Occurrence, Unplaced, expand, lone_occurrence, series_ids, status};
use crate::source::{Calendar, Data, Source};
use crate::{Cause, Error, Result, error, id};
use cal::time::{Instant, Span, merge};
use calz::Members;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Longest text given at once.
const TEXT: usize = 1000;
/// Longest name, title, place or other short text of someone else.
const SHORT: usize = 200;
/// Longest recurrence rule shown, as written.
const RULE: usize = 500;

pub const FREE_FILTERS: &str = "free takes no `text` or `person`: with them the other events would count as free time; `calendar` is the only filter";

/// Someone's own text, cut.
fn short(text: &str) -> String {
    cut(text, 0, SHORT).0
}

#[derive(Default, Clone, Debug)]
pub struct Query {
    /// `YYYY-MM-DD` or `YYYY-MM-DDTHH:MM`, in the person's zone; a date as `to` includes that day.
    pub from: Option<String>,
    pub to: Option<String>,
    pub calendar: Option<String>,
    pub text: Option<String>,
    pub person: Option<String>,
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

fn invalid<T>(what: &str, text: &str) -> Result<T> {
    error(format!("{what} {text:?} is not understood"))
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

    fn instant(&self, text: &str, end: bool) -> Result<Timestamp> {
        let at: DateTime = if text.len() == 10 {
            let date: Date = text.parse().or_else(|_| invalid("the date", text))?;
            let date = if end {
                date.tomorrow().or_else(|_| invalid("the date", text))?
            } else {
                date
            };
            date.to_datetime(Time::midnight())
        } else {
            text.parse().or_else(|_| invalid("the time", text))?
        };
        at.to_zoned_datetime(self.zone.clone())
            .map(|z| z.timestamp())
            .or_else(|_| invalid("the time", text))
    }

    /// The span asked for; without one, seven days from today.
    pub fn span(&self, query: &Query) -> Result<(Timestamp, Timestamp)> {
        let today = self
            .today
            .unwrap_or_else(|| Timestamp::now().to_zoned_datetime(self.zone.clone()).date());
        let from = self.instant(query.from.as_deref().unwrap_or(&today.to_string()), false)?;
        let to = match &query.to {
            Some(t) => self.instant(t, true)?,
            None => from
                .to_zoned_datetime(self.zone.clone())
                .checked_add(7.days())
                .map_err(|e| Error::new(e.to_string()))?
                .timestamp(),
        };
        if to <= from {
            return error("the span ends before it starts");
        }
        if to.as_second() - from.as_second() > 11 * 366 * 86_400 {
            return error("a span is at most eleven years");
        }
        Ok((from, to))
    }

    fn local(&self, t: Timestamp) -> String {
        t.to_zoned_datetime(self.zone.clone())
            .strftime("%Y-%m-%dT%H:%M%:z")
            .to_string()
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
            error("there is no such calendar; `calendars` lists them")
        }
    }

    fn account_of(&self, source: usize, index: usize) -> &str {
        &self.held[source].data.series[index].account
    }

    /// Whether title, place or description has `text`, and another than the account itself has `person`.
    fn matches(event: &Members, own: &str, text: Option<&str>, person: Option<&str>) -> bool {
        let has = |v: Option<&str>, t: &str| v.is_some_and(|v| v.to_lowercase().contains(t));
        text.is_none_or(|t| {
            has(Some(&expand::title(event)), t)
                || has(expand::location(event).as_deref(), t)
                || has(Some(&expand::text(event, "description")), t)
        }) && person.is_none_or(|t| {
            expand::people(event).iter().any(|p| {
                !p.address
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(own))
                    && (has(p.name.as_deref(), t) || has(p.address.as_deref(), t))
            })
        })
    }

    /// Whether the query keeps the occurrence, by its own version or by another source's.
    fn keeps(&self, query: &Query, source: usize, o: &Occurrence) -> bool {
        let id = o.recurrence_id.as_deref();
        if !self.wanted_calendar(query, source, o.index, self.copies(source, o.index)) {
            return false;
        }
        let text = query.text.as_ref().map(|t| t.to_lowercase());
        let person = query.person.as_ref().map(|t| t.to_lowercase());
        let matches = |event: &Members, source, index| {
            let own = self.account_of(source, index);
            Self::matches(event, own, text.as_deref(), person.as_deref())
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

    /// Everything overlapping the span that the query keeps, sorted by start.
    fn find(&mut self, query: &Query, from: Timestamp, to: Timestamp) -> Result<Found> {
        self.refresh()?;
        self.check_calendar(query)?;
        let mut found = Found {
            occurrences: Vec::new(),
            unplaced: Vec::new(),
        };
        for (source, loaded) in self.loaded() {
            let (mut occurrences, mut unplaced) = (Vec::new(), Vec::new());
            for (index, s) in loaded.data.series.iter().enumerate() {
                let copies = loaded.copies[index].iter();
                if loaded.left_out[index] || !self.wanted_calendar(query, source, index, copies) {
                    continue;
                }
                let start = occurrences.len();
                expand(
                    s,
                    index,
                    &loaded.ids[index],
                    (from, to),
                    self.floating_zone(loaded, index),
                    &mut occurrences,
                    &mut unplaced,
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
        Ok(found)
    }

    fn unplaced(&self, all: &[(usize, Unplaced)]) -> Value {
        let list: Vec<Value> = all
            .iter()
            .take(20)
            .map(|(_, u)| {
                let mut theirs =
                    json!({"title": short(&u.title), "local_start": short(&u.local_start)});
                if let Some(detail) = &u.detail {
                    theirs["detail"] = json!(short(detail));
                }
                json!({"id": u.id, "why": u.why, "their_text": theirs})
            })
            .collect();
        json!({"total": all.len(), "events": list})
    }

    fn item(&self, source: usize, o: &Occurrence) -> Value {
        let calendars = self.calendars_of(source, o.index);
        let mut item = json!({
            "id": o.id,
            "calendar": calendars.first().map(|c| short(&c.name)),
            "status": o.status(),
            "busy": o.busy(self.account_of(source, o.index)) && self.counts(source, o.index),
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
        item
    }

    pub fn calendars(&mut self) -> Result<Value> {
        self.refresh()?;
        let mut list = Vec::new();
        for (_, loaded) in self.loaded() {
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
                list.push(row);
            }
        }
        let mut out = json!({"total": list.len(), "calendars": list});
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
            .map(|(s, o)| self.item(*s, o))
            .collect();
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to),
                             "total": found.occurrences.len(), "offset": offset, "events": events});
        if !found.unplaced.is_empty() {
            out["unplaced"] = self.unplaced(&found.unplaced);
        }
        self.say_sources(&mut out, query, &found);
        self.say_stale(&mut out);
        Ok(out)
    }

    /// One event or occurrence by id; its description from `text_from` on.
    pub fn event(&mut self, wanted: &str, text_from: usize) -> Result<Value> {
        self.refresh()?;
        let now = Timestamp::now();
        let stored: Vec<(usize, usize)> = self
            .loaded()
            .flat_map(|(s, l)| {
                (0..l.ids.len())
                    .filter(move |&i| !l.left_out[i] && l.ids[i] == wanted)
                    .map(move |i| (s, i))
            })
            .collect();
        let mut all: Vec<Value> = stored
            .into_iter()
            .map(|(s, i)| {
                // a single event is shown with its placed times
                let loaded = &self.held[s];
                let series = &loaded.data.series[i];
                let (mut one, mut none) = (Vec::new(), Vec::new());
                let wide = (
                    Timestamp::UNIX_EPOCH - (60 * 366 * 24).hours(),
                    now + (80 * 366 * 24).hours(),
                );
                if ["recurrenceRule", "recurrenceRules", "recurrenceOverrides"]
                    .iter()
                    .all(|k| series.event[*k].is_null())
                {
                    let zone = self.floating_zone(loaded, i);
                    expand(series, i, wanted, wide, zone, &mut one, &mut none);
                }
                self.full(wanted, text_from, s, i, one.pop())
            })
            .collect();
        if all.is_empty() {
            // an occurrence id: looked for in eleven years around today
            let (from, to) = (now - (5 * 366 * 24).hours(), now + (6 * 366 * 24).hours());
            let found = self.find(&Query::default(), from, to)?;
            all = found
                .occurrences
                .into_iter()
                .filter(|(_, o)| o.id == wanted)
                .map(|(s, o)| self.full(wanted, text_from, s, o.index, Some(o)))
                .collect();
        }
        let mut out = match all.len() {
            0 => {
                return error(
                    "there is no event with this id (occurrences are found five years back and ahead)",
                );
            }
            1 => all.remove(0),
            n => json!({"id": wanted, "total": n, "events": all}),
        };
        self.say_stale(&mut out);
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
            Some(o) => self.item(source, o),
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
        if let Some(rule) = rule {
            out["recurring"] = json!(true);
            out["their_text"]["recurrence_rule"] = json!(cut(&rule.to_string(), 0, RULE).0);
        }
        out["their_text"]["title"] = json!(short(&view.title()));
        out["their_text"]["people"] = people
            .iter()
            .take(50)
            .map(|p| {
                let answer = match p.status.as_deref() {
                    None => None,
                    Some(
                        known @ ("accepted" | "declined" | "tentative" | "delegated"
                        | "needs-action"),
                    ) => Some(known),
                    Some(_) => Some("unknown"),
                };
                json!({"name": p.name.as_deref().map(short),
                       "address": p.address.as_deref().map(short), "status": answer})
            })
            .collect();
        out["people_total"] = json!(people.len());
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
        if query.text.is_some() || query.person.is_some() {
            return error(FREE_FILTERS);
        }
        let (from, to) = self.span(query)?;
        let found = self.find(query, from, to)?;
        let ms = |t: Timestamp| Instant::from_unix_ms(t.as_millisecond());
        let busy = merge(
            found
                .occurrences
                .iter()
                .filter(|(s, o)| o.busy(self.account_of(*s, o.index)) && self.counts(*s, o.index))
                .filter_map(|(_, o)| Span::new(ms(o.start), ms(o.end)).ok())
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
                let mut begin = ms(at(open)?.max(from));
                let end = ms(at(close)?.min(to));
                let first = busy.partition_point(|b| b.end() <= begin);
                for b in busy[first..].iter().take_while(|b| b.start() < end) {
                    push(&mut free, begin, b.start(), minutes);
                    begin = begin.max(b.end());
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
            .map(|(a, b): &(Instant, Instant)| {
                let t = |i: &Instant| {
                    self.local(Timestamp::from_millisecond(i.unix_ms()).unwrap_or_default())
                };
                json!({"start": t(a), "end": t(b), "minutes": (b.unix_ms() - a.unix_ms()) / 60_000})
            })
            .collect();
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to),
                             "working_hours": {"days": self.work.days, "from": self.work.from, "to": self.work.to},
                             "certain": found.unplaced.is_empty(), "total": free.len(), "offset": offset, "free": shown});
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
            return invalid("the grouping", by);
        }
        let (from, to) = self.span(query)?;
        let found = self.find(query, from, to)?;
        // (milliseconds, timed events, all-day events)
        let mut groups = BTreeMap::<String, (i64, u64, u64)>::new();
        let (mut total, mut days) = (0i64, 0u64);
        for (source, o) in &found.occurrences {
            let own = self.account_of(*source, o.index);
            let declined = o.people().iter().any(|p| {
                p.status.as_deref() == Some("declined")
                    && p.address
                        .as_deref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(own))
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
                    let mut people: Vec<String> = o
                        .people()
                        .into_iter()
                        .filter_map(|p| p.address.or(p.name))
                        .filter(|p| !p.eq_ignore_ascii_case(own))
                        .map(|p| short(&p))
                        .collect();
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
        let mut out = json!({"zone": self.zone_name, "from": self.local(from), "until": self.local(to), "by": by,
                             "total_hours": hours(total), "all_day_events": days,
                             "groups_total": rows.len(), "offset": offset, "groups": shown,
                             "rows_exceed_total": exceed,
                             "certain": found.unplaced.is_empty()});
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

fn push(free: &mut Vec<(Instant, Instant)>, from: Instant, to: Instant, minutes: u32) {
    if to.unix_ms() - from.unix_ms() >= i64::from(minutes.max(1)) * 60_000 {
        free.push((from, to));
    }
}

/// `length` characters from character `from`, and where to go on.
fn cut(text: &str, from: usize, length: usize) -> (String, Option<usize>) {
    let mut rest = text.chars().skip(from);
    let part: String = rest.by_ref().take(length).collect();
    (part, rest.next().map(|_| from + length))
}
