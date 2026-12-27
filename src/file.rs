//! The second kind of source: an iCalendar (`.ics`) file, read by `cali`. The file is only read.

use crate::source::{Calendar, Data, FileFacts, Series, Source};
use crate::{Error, Result, error};
use cali::{Class, Limits, Report};
use jiff::tz::TimeZone;
use serde_json::Value;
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
    /// Whose calendar it is: the person's address if given, else the source's name.
    account: String,
    floating: TimeZone,
}

impl IcsFile {
    pub fn new(path: PathBuf, name: &str, zone: &str, address: Option<&str>) -> Result<IcsFile> {
        let floating = calz::zone(zone).ok_or_else(|| {
            Error::new(format!("source {name:?}: time zone {zone:?} is not known"))
        })?;
        Ok(IcsFile {
            path,
            name: name.to_owned(),
            account: address.unwrap_or(name).to_ascii_lowercase(),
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
        let read =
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
                floating: self.floating.clone(),
                not_carried: lost(&read.report),
                events_missing: read.report.events_missing(),
            }),
        })
    }
}
