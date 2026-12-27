//! What a place with calendars offers: reading only. An implementation changes nothing.

use crate::Result;
use jiff::tz::TimeZone;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Calendar {
    /// The configured account it belongs to.
    pub account: String,
    /// The id at the source; only used to join events to it.
    pub key: String,
    pub name: String,
    /// False when the calendar is declared to make nobody busy.
    pub counts_for_busy: bool,
}

/// One stored event: a single one, or a recurring one with its rule and changed occurrences.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub account: String,
    /// The keys of the calendars it lies in; at least one.
    pub calendars: Vec<String>,
    /// JSCalendar (RFC 8984) members as the source states them.
    pub event: Value,
}

#[derive(Clone, Debug, Default)]
pub struct Data {
    pub calendars: Vec<Calendar>,
    pub series: Vec<Series>,
    /// Set when the source is a file and not a server.
    pub file: Option<FileFacts>,
}

/// What a file source adds: its events yield to those of a server.
#[derive(Clone, Debug)]
pub struct FileFacts {
    pub name: String,
    /// The configured owner address for this file, if any.
    pub address: Option<String>,
    /// The zone its floating times are read in.
    pub floating: TimeZone,
    /// What was not carried over: our own words for the kind, and how often. Never content of the file.
    pub not_carried: Vec<(String, u64)>,
    /// Some events of the file may be absent altogether.
    pub events_missing: bool,
}

pub trait Source {
    /// A new question begins; all sources are told before the first of them is asked.
    fn begin(&mut self) {}
    /// A text that differs whenever anything [`Source::read`] returns may differ.
    fn state(&mut self) -> Result<String>;
    /// Everything: all calendars and all stored events.
    fn read(&mut self) -> Result<Data>;
    /// Whether it answers for a person who signed in. Where one source does, a failure of another
    /// must not keep it from saying that this person is gone.
    fn signs_in(&self) -> bool {
        false
    }
}

/// The stand-in.
#[derive(Default)]
pub struct Memory {
    pub data: Data,
    pub version: u64,
}

impl Source for Memory {
    fn state(&mut self) -> Result<String> {
        Ok(self.version.to_string())
    }
    fn read(&mut self) -> Result<Data> {
        Ok(self.data.clone())
    }
}

/// The contract every implementation passes; panics where one does not.
pub fn contract(source: &mut dyn Source) {
    let before = source.state().expect("state");
    let data = source.read().expect("read");
    for s in &data.series {
        assert!(
            !s.calendars.is_empty()
                && s.calendars.iter().all(|key| data
                    .calendars
                    .iter()
                    .any(|c| c.account == s.account && c.key == *key)),
            "every event lies in listed calendars"
        );
        assert!(
            s.event["uid"].as_str().is_some_and(|u| !u.is_empty()),
            "every event has a uid"
        );
        assert!(s.event["start"].is_string(), "every event has a start");
    }
    assert_eq!(source.read().expect("read").series.len(), data.series.len());
    assert_eq!(
        source.state().expect("state"),
        before,
        "reading changes no state"
    );
}
