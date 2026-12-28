//! Stored events to occurrences with ids, by the family's expansion (`calz`). A time zone or rule that is
//! not understood makes the event [`Unplaced`]; it is never guessed.

use crate::id;
use crate::source::Series;
use calz::Members;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct Person {
    pub name: Option<String>,
    pub address: Option<String>,
    pub status: Option<String>,
    pub organizer: bool,
}

#[derive(Clone, Debug)]
pub struct Occurrence {
    pub id: String,
    pub series: String,
    pub index: usize,
    /// The original local start of an occurrence of a recurring event.
    pub recurrence_id: Option<String>,
    pub start: Timestamp,
    pub end: Timestamp,
    pub all_day: bool,
    /// The event's own zone; none for floating times and dates, read in the person's zone.
    pub zone: Option<String>,
    /// The members after the occurrence's changes.
    pub event: Members,
}

impl Occurrence {
    pub fn title(&self) -> String {
        title(&self.event)
    }
    pub fn status(&self) -> &'static str {
        status(self.event.get("status").as_deref())
    }
    pub fn location(&self) -> Option<String> {
        location(&self.event)
    }
    pub fn people(&self) -> Vec<Person> {
        people(&self.event)
    }
    /// Whether it takes the account's time: not cancelled, not marked free, not declined by the account.
    pub fn busy(&self, account: Option<&str>) -> bool {
        self.status() != "cancelled"
            && self
                .event
                .get("freeBusyStatus")
                .as_deref()
                .and_then(Value::as_str)
                != Some("free")
            && !account.is_some_and(|account| {
                self.people().iter().any(|p| {
                    p.status.as_deref() == Some("declined")
                        && p.address
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(account))
                })
            })
    }
}

/// One text member; empty when it is not there.
pub fn text(event: &Members, member: &str) -> String {
    let value = event.get(member);
    value
        .as_deref()
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

pub fn title(event: &Members) -> String {
    text(event, "title")
}

pub fn location(event: &Members) -> Option<String> {
    let all = event.get("locations")?;
    let mut all = all.as_object()?.values();
    all.find_map(|l| l["name"].as_str()).map(str::to_owned)
}

/// The participants and the organizer.
pub fn people(event: &Members) -> Vec<Person> {
    let mail = |v: &Value| {
        let v = v.as_str()?.to_ascii_lowercase();
        Some(v.strip_prefix("mailto:").unwrap_or(&v).to_owned())
    };
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let organizer = event.get("organizerCalendarAddress");
    let organizer = organizer.as_deref().and_then(mail);
    let mut out: Vec<Person> = event
        .get("participants")
        .as_deref()
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(_, p)| {
            let address = mail(&p["calendarAddress"])
                .or_else(|| mail(&p["sendTo"]["imip"]))
                .or_else(|| mail(&p["email"]));
            Person {
                name: text(&p["name"]),
                organizer: p["roles"]["owner"] == true
                    || organizer.is_some() && address == organizer,
                address,
                status: text(&p["participationStatus"]),
            }
        })
        .collect();
    if let Some(organizer) = organizer
        && !out.iter().any(|p| p.address.as_deref() == Some(&organizer))
    {
        out.push(Person {
            name: None,
            address: Some(organizer),
            status: None,
            organizer: true,
        });
    }
    out
}

/// An event that could touch the span but cannot be given a time.
#[derive(Clone, Debug)]
pub struct Unplaced {
    pub id: String,
    pub index: usize,
    /// Our words.
    pub why: &'static str,
    /// The event's own texts, as written.
    pub title: String,
    pub local_start: String,
    pub detail: Option<String>,
}

/// A JSCalendar `status` as one of its known values.
pub fn status(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str) {
        None | Some("confirmed") => "confirmed",
        Some("tentative") => "tentative",
        Some("cancelled") => "cancelled",
        Some(_) => "unknown",
    }
}

/// The `recurrenceId` of a stored event that is one occurrence of a series and not the series.
pub fn lone_occurrence(event: &Value) -> Option<&str> {
    let recurring = ["recurrenceRule", "recurrenceRules", "recurrenceOverrides"]
        .iter()
        .any(|k| !event[*k].is_null());
    event["recurrenceId"].as_str().filter(|_| !recurring)
}

/// What an event says, without what only its server says about it.
fn content(event: &Value) -> String {
    let mut event = event.clone();
    if let Some(members) = event.as_object_mut() {
        members.remove("id");
        members.remove("calendarIds");
    }
    event.to_string()
}

/// Gives the ids that several events share something more to tell them apart.
fn tell_apart(ids: &mut [String], more: impl Fn(usize, &str) -> String) {
    let mut seen = std::collections::HashMap::<&str, u32>::new();
    for id in ids.iter() {
        *seen.entry(id).or_default() += 1;
    }
    let twins: Vec<usize> = (0..ids.len())
        .filter(|&i| seen[ids[i].as_str()] > 1)
        .collect();
    for i in twins {
        ids[i] = more(i, &ids[i]);
    }
}

/// The id of each stored event: from its uid, and of a lone occurrence also from its recurrence id. Those
/// that share one add calendar name and start, and if they share these too, what they say.
pub fn series_ids(series: &[Series], calendar_name: impl Fn(&Series) -> String) -> Vec<String> {
    let uid = |s: &Series| s.event["uid"].as_str().unwrap_or("").to_owned();
    let mut ids: Vec<String> = series
        .iter()
        .map(|s| {
            let of_uid = id::uuid("event", &s.account, &[&uid(s)]);
            match lone_occurrence(&s.event) {
                Some(r) => id::uuid("occurrence", &s.account, &[&of_uid, r]),
                None => of_uid,
            }
        })
        .collect();
    tell_apart(&mut ids, |i, _| {
        let s = &series[i];
        let start = s.event["start"].as_str().unwrap_or("");
        id::uuid("event", &s.account, &[&uid(s), &calendar_name(s), start])
    });
    tell_apart(&mut ids, |i, shared| {
        id::uuid(
            "event",
            &series[i].account,
            &[shared, &content(&series[i].event)],
        )
    });
    ids
}

/// The occurrences of one stored event that overlap `from..to`.
pub fn expand(
    s: &Series,
    index: usize,
    series_id: &str,
    span: (Timestamp, Timestamp),
    person: &TimeZone,
    out: &mut Vec<Occurrence>,
    unplaced: &mut Vec<Unplaced>,
) {
    let Some(base) = s.event.as_object() else {
        return;
    };
    let lone = lone_occurrence(&s.event);
    let found = calz::expand(base, span, person);
    out.extend(found.occurrences.into_iter().map(|o| {
        let (id, series, recurrence_id) = match (&o.recurrence_id, lone) {
            (Some(r), _) => (
                id::uuid("occurrence", &s.account, &[series_id, r]),
                series_id.to_owned(),
                Some(r.clone()),
            ),
            (None, Some(r)) => {
                let uid = s.event["uid"].as_str().unwrap_or("");
                let series = id::uuid("event", &s.account, &[uid]);
                (series_id.to_owned(), series, Some(r.to_owned()))
            }
            (None, None) => (series_id.to_owned(), series_id.to_owned(), None),
        };
        Occurrence {
            id,
            series,
            index,
            recurrence_id,
            start: o.start,
            end: o.end,
            all_day: o.all_day,
            zone: o.zone,
            event: o.event,
        }
    }));
    if let Some(why) = found.unplaced {
        let text = |k: &str| base.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        unplaced.push(Unplaced {
            id: series_id.to_owned(),
            index,
            title: text("title"),
            local_start: text("start"),
            why: why.what(),
            detail: why.theirs().map(str::to_owned),
        });
    }
}
