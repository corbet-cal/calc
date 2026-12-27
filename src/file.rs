//! The second kind of source: an iCalendar (`.ics`) file, read by `cali`. The file is only read.

use crate::source::{Calendar, Data, FileFacts, Series, Source};
use crate::{Error, Result, error};
use cali::{Class, Limits, Report};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::path::PathBuf;

/// Names of RFC 5545 and RFC 7986 that may be said in a report. Any other name is the file's own text
/// and is not repeated.
const KNOWN: [&str; 28] = [
    "ACTION",
    "ATTACH",
    "COLOR",
    "COMMENT",
    "CONFERENCE",
    "CONTACT",
    "CREATED",
    "GEO",
    "IMAGE",
    "LAST-MODIFIED",
    "NAME",
    "METHOD",
    "REFRESH-INTERVAL",
    "RELATED-TO",
    "REQUEST-STATUS",
    "RESOURCES",
    "SOURCE",
    "TRIGGER",
    "VALARM",
    "VTODO",
    "VJOURNAL",
    "VFREEBUSY",
    "VAVAILABILITY",
    "AVAILABLE",
    "PARTICIPANT",
    "VLOCATION",
    "VRESOURCE",
    "DESCRIPTION",
];

pub struct IcsFile {
    path: PathBuf,
    name: String,
    /// File identity for ids and source-local grouping: the owner address if given, else the source's name.
    account: String,
    /// The person's address if configured; absent when the file has no owner address.
    address: Option<String>,
    floating: TimeZone,
}

impl IcsFile {
    pub fn new(path: PathBuf, name: &str, zone: &str, address: Option<&str>) -> Result<IcsFile> {
        let floating = calz::zone(zone).ok_or_else(|| {
            Error::new(format!("source {name:?}: time zone {zone:?} is not known"))
        })?;
        let address = address.map(str::to_ascii_lowercase);
        Ok(IcsFile {
            path,
            name: name.to_owned(),
            account: address.clone().unwrap_or_else(|| name.to_ascii_lowercase()),
            address,
            floating,
        })
    }

    fn failed(&self, e: std::io::Error) -> Error {
        Error::new(format!("the file of source {:?}: {e}", self.name))
    }
}

/// A report kind without any name the file made up.
fn said(kind: &str) -> String {
    for prefix in ["calendar property ", "property ", "component "] {
        if let Some(rest) = kind.strip_prefix(prefix) {
            let (name, tail) = rest.split_once(' ').unwrap_or((rest, ""));
            // "component not closed" is our own wording
            if name.bytes().any(|b| b.is_ascii_lowercase()) || KNOWN.contains(&name) {
                return kind.to_owned();
            }
            let name = if name.starts_with("X-") {
                "(an extension)"
            } else {
                "(another name)"
            };
            return format!("{prefix}{name} {tail}").trim_end().to_owned();
        }
    }
    kind.to_owned()
}

fn lost(report: &Report) -> Vec<(String, u64)> {
    let mut all = BTreeMap::<String, u64>::new();
    for ((class, kind), entry) in &report.entries {
        if matches!(class, Class::NotCarried | Class::Unreadable) {
            *all.entry(said(kind)).or_default() += entry.count;
        }
    }
    all.into_iter().collect()
}

impl Source for IcsFile {
    /// Which file it is (another one may have taken its place), its size and the times of its last change.
    fn state(&mut self) -> Result<String> {
        let meta = std::fs::metadata(&self.path).map_err(|e| self.failed(e))?;
        let changed = meta.modified().map_err(|e| self.failed(e))?;
        #[cfg(unix)]
        let which = {
            use std::os::unix::fs::MetadataExt as _;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let which = ();
        Ok(format!("{} {changed:?} {which:?}", meta.len()))
    }

    fn read(&mut self) -> Result<Data> {
        let file = std::fs::File::open(&self.path).map_err(|e| self.failed(e))?;
        let mut read =
            cali::read(BufReader::new(file), Limits::default()).map_err(|e| self.failed(e))?;
        // an empty answer for a file of another kind would look like a free calendar
        if read.events.is_empty()
            && (read.report.count("file without a calendar") > 0
                || read.report.count("file in UTF-16 (nothing is read)") > 0)
        {
            return error(format!(
                "the file of source {:?} is not an iCalendar file that can be read",
                self.name
            ));
        }
        // Resolve floating DTSTART/DTEND pairs in the file's zone so DST changes keep the full wall-clock span.
        if read.events.iter().any(|ev| {
            ev.get("showWithoutTime") != Some(&Value::Bool(true))
                && ev.get("timeZone").is_none_or(Value::is_null)
                && ev.get(calz::UNREADABLE).is_none_or(Value::is_null)
        }) && let Ok(bytes) = std::fs::read(&self.path)
        {
            patch_floating_durations(&mut read.events, &bytes, &self.floating);
        }
        Ok(Data {
            calendars: vec![Calendar {
                account: self.account.clone(),
                key: self.name.clone(),
                name: self.name.clone(),
                counts_for_busy: true,
            }],
            series: read
                .events
                .into_iter()
                .map(|event| Series {
                    account: self.account.clone(),
                    calendars: vec![self.name.clone()],
                    event: Value::Object(event),
                })
                .collect(),
            file: Some(FileFacts {
                name: self.name.clone(),
                address: self.address.clone(),
                floating: self.floating.clone(),
                not_carried: lost(&read.report),
                events_missing: read.report.events_missing(),
            }),
        })
    }
}

fn unfold_lines(bytes: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != b'\r' && bytes[i] != b'\n' {
            i += 1;
        }
        let slice = &bytes[start..i];
        if i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
        }
        let Ok(text) = std::str::from_utf8(slice) else {
            continue;
        };
        if let Some(cont) = text.strip_prefix([' ', '\t'])
            && let Some(prev) = lines.last_mut()
        {
            prev.push_str(cont);
        } else {
            lines.push(text.to_owned());
        }
    }
    lines
}

fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_floating_datetime(head: &str, value: &str) -> Option<DateTime> {
    let mut parts = head.split(';');
    let _name = parts.next()?;
    for param in parts {
        let (key, val) = param.split_once('=').unwrap_or((param, ""));
        if key.eq_ignore_ascii_case("TZID") {
            return None;
        }
        if key.eq_ignore_ascii_case("VALUE") && !val.eq_ignore_ascii_case("DATE-TIME") {
            return None;
        }
    }
    if value.len() != 15 || value.as_bytes()[8] != b'T' || !value.is_ascii() {
        return None;
    }
    let formatted = format!(
        "{}-{}-{}T{}:{}:{}",
        &value[0..4],
        &value[4..6],
        &value[6..8],
        &value[9..11],
        &value[11..13],
        &value[13..15]
    );
    formatted.parse().ok()
}

fn iso_seconds(total: i64) -> String {
    if total == 0 {
        return "PT0S".to_owned();
    }
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    let mut out = String::from("PT");
    if hours > 0 {
        out.push_str(&format!("{hours}H"));
    }
    if minutes > 0 {
        out.push_str(&format!("{minutes}M"));
    }
    if seconds > 0 {
        out.push_str(&format!("{seconds}S"));
    }
    out
}

fn patch_floating_durations(
    events: &mut [serde_json::Map<String, Value>],
    bytes: &[u8],
    zone: &TimeZone,
) {
    let lines = unfold_lines(bytes);
    let mut depth = 0usize;
    let mut vevent_depth: Option<usize> = None;
    let mut uid: Option<String> = None;
    let mut recurrence_id: Option<DateTime> = None;
    let mut dtstarts: Vec<DateTime> = Vec::new();
    let mut dtends: Vec<DateTime> = Vec::new();

    for line in &lines {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let prop = head.split(';').next().unwrap_or("");
        if prop.eq_ignore_ascii_case("BEGIN") {
            depth += 1;
            if depth == 2 && value.eq_ignore_ascii_case("VEVENT") {
                vevent_depth = Some(depth);
                uid = None;
                recurrence_id = None;
                dtstarts.clear();
                dtends.clear();
            }
            continue;
        }
        if prop.eq_ignore_ascii_case("END") {
            if vevent_depth == Some(depth) && value.eq_ignore_ascii_case("VEVENT") {
                vevent_depth = None;
                if let (Some(u), [start], [end]) =
                    (uid.take(), dtstarts.as_slice(), dtends.as_slice())
                    && end >= start
                    && let (Ok(s_ts), Ok(e_ts), Ok(sc_ts), Ok(ec_ts)) = (
                        zone.to_ambiguous_timestamp(*start).compatible(),
                        zone.to_ambiguous_timestamp(*end).compatible(),
                        TimeZone::UTC.to_ambiguous_timestamp(*start).compatible(),
                        TimeZone::UTC.to_ambiguous_timestamp(*end).compatible(),
                    )
                {
                    let zoned_secs = e_ts.duration_since(s_ts).as_secs();
                    let civil_secs = ec_ts.duration_since(sc_ts).as_secs();
                    if zoned_secs != civil_secs && zoned_secs >= 0 {
                        let start_str = start.strftime("%Y-%m-%dT%H:%M:%S").to_string();
                        let rid_str =
                            recurrence_id.map(|r| r.strftime("%Y-%m-%dT%H:%M:%S").to_string());
                        let fixed = json!(iso_seconds(zoned_secs));
                        for ev in events.iter_mut() {
                            if ev.get("uid").and_then(Value::as_str) != Some(&u) {
                                continue;
                            }
                            if let Some(ref rid) = rid_str {
                                if ev.get("recurrenceId").and_then(Value::as_str) == Some(rid)
                                    && ev.get("start").and_then(Value::as_str) == Some(&start_str)
                                    && ev.get("timeZone").is_none_or(Value::is_null)
                                    && ev.get("showWithoutTime") != Some(&Value::Bool(true))
                                    && ev.get(calz::UNREADABLE).is_none_or(Value::is_null)
                                {
                                    ev.insert("duration".to_owned(), fixed.clone());
                                } else if let Some(ov) = ev
                                    .get_mut("recurrenceOverrides")
                                    .and_then(Value::as_object_mut)
                                    .and_then(|m| m.get_mut(rid))
                                    .and_then(Value::as_object_mut)
                                    && ov.get("start").and_then(Value::as_str) == Some(&start_str)
                                    && ov.get("timeZone").is_none_or(Value::is_null)
                                    && ov.get("showWithoutTime") != Some(&Value::Bool(true))
                                {
                                    ov.insert("duration".to_owned(), fixed.clone());
                                }
                            } else if ev.get("recurrenceId").is_none_or(Value::is_null)
                                && ev.get("start").and_then(Value::as_str) == Some(&start_str)
                                && ev.get("timeZone").is_none_or(Value::is_null)
                                && ev.get("showWithoutTime") != Some(&Value::Bool(true))
                                && ev.get(calz::UNREADABLE).is_none_or(Value::is_null)
                            {
                                ev.insert("duration".to_owned(), fixed.clone());
                            }
                        }
                    }
                }
            }
            depth = depth.saturating_sub(1);
            continue;
        }
        if vevent_depth != Some(depth) {
            continue;
        }
        if prop.eq_ignore_ascii_case("UID") {
            uid = Some(unescape_text(value));
        } else if prop.eq_ignore_ascii_case("RECURRENCE-ID") {
            recurrence_id = parse_floating_datetime(head, value);
        } else if prop.eq_ignore_ascii_case("DTSTART") {
            if let Some(dt) = parse_floating_datetime(head, value) {
                dtstarts.push(dt);
            }
        } else if prop.eq_ignore_ascii_case("DTEND")
            && let Some(dt) = parse_floating_datetime(head, value)
        {
            dtends.push(dt);
        }
    }
}
