//! Several sources and several stored events of one uid: nothing is counted away that takes time.

use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::file::IcsFile;
use calc::source::{Calendar, Data, Memory, Series, Source};
use serde_json::{Value, json};
use std::cell::Cell;
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;

const ME: &str = "one@example.test";

/// A folder of made-up files, removed afterwards.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("joins-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn ics(&self, name: &str, events: &[&str]) -> PathBuf {
        let path = self.0.join(format!("{name}.ics"));
        std::fs::write(&path, calendar(events)).unwrap();
        path
    }

    fn source(&self, name: &str, events: &[&str]) -> Box<dyn Source> {
        let path = self.ics(name, events);
        Box::new(IcsFile::new(path, name, "Europe/Zurich", None).unwrap())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn calendar(events: &[&str]) -> String {
    let events: String = events
        .iter()
        .map(|e| {
            format!(
                "BEGIN:VEVENT\r\n{}\r\nEND:VEVENT\r\n",
                e.replace('\n', "\r\n")
            )
        })
        .collect();
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
}

const WEEKLY: &str =
    "UID:w\nSUMMARY:series\nDTSTART:20260302T100000\nDURATION:PT1H\nRRULE:FREQ=WEEKLY;COUNT=4";
const MOVED: &str =
    "UID:w\nSUMMARY:moved\nRECURRENCE-ID:20260309T100000\nDTSTART:20260309T140000\nDURATION:PT1H";

fn calc(sources: Vec<Box<dyn Source>>) -> Calc {
    Calc::new("Europe/Zurich", Work::default(), sources).unwrap()
}

fn span(from: &str, to: &str) -> Query {
    Query {
        after: Some(from.into()),
        before: Some(to.into()),
        ..Query::default()
    }
}

fn starts(answer: &Value) -> Vec<(&str, &str)> {
    answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                &e["start"].as_str().unwrap()[..16],
                e["their_text"]["title"].as_str().unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_lone_occurrence_claims_only_its_own_occurrence() {
    let dir = Folder::new("lone");
    // one source and account, as a server can store the two: the series stays, but for that one
    let mut held = data("w");
    held.series[0].event = json!({"uid": "w", "title": "series", "start": "2026-03-02T10:00:00",
        "duration": "PT1H", "recurrenceRule": {"frequency": "weekly", "count": 4}});
    held.series.push(Series {
        event: json!({"uid": "w", "title": "moved", "recurrenceId": "2026-03-09T10:00:00",
                      "start": "2026-03-09T14:00:00", "duration": "PT1H"}),
        ..held.series[0].clone()
    });
    let mut c = calc(vec![Box::new(Memory {
        data: held,
        version: 0,
    })]);
    let got = c.events(&span("2026-03-01", "2026-03-31")).unwrap();
    assert_eq!(
        starts(&got),
        [
            ("2026-03-02T10:00", "series"),
            ("2026-03-09T14:00", "moved"),
            ("2026-03-16T10:00", "series"),
            ("2026-03-23T10:00", "series"),
        ]
    );
    assert_eq!(got["occurrences_overridden"]["events"], 1);
    assert_eq!(got["events"][1]["overrides_series_occurrence"], true);
    assert!(got.get("counted_once").is_none());
    let id = got["events"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(c.event(&id, 0).unwrap()["their_text"]["title"], "moved");
    // across sources both count, whichever comes first
    for order in [["A", "B"], ["B", "A"]] {
        let of = |name: &str| dir.source(name, &[if name == "A" { MOVED } else { WEEKLY }]);
        let mut c = calc(order.map(of).into());
        let got = c.events(&span("2026-03-09", "2026-03-09")).unwrap();
        assert_eq!(
            starts(&got),
            [
                ("2026-03-09T10:00", "series"),
                ("2026-03-09T14:00", "moved")
            ]
        );
        assert!(got.get("occurrences_overridden").is_none());
    }
    // an occurrence the series does not have replaces nothing
    let other = MOVED.replace("20260309", "20260310");
    let mut c = calc(vec![dir.source("A", &[WEEKLY, &other])]);
    let got = c.events(&span("2026-03-10", "2026-03-10")).unwrap();
    assert_eq!(starts(&got), [("2026-03-10T14:00", "moved")]);
}

#[test]
fn a_declined_occurrence_of_one_account_does_not_free_the_hour_of_another() {
    let mut data = data("w");
    data.series[0].event = json!({"uid": "w", "start": "2026-03-02T10:00:00", "duration": "PT1H",
                                  "recurrenceRule": {"frequency": "weekly", "count": 3}});
    let other = "two@example.test";
    data.calendars.push(Calendar {
        account: other.into(),
        ..data.calendars[0].clone()
    });
    data.series.push(Series {
        account: other.into(),
        calendars: vec!["k".into()],
        event: json!({"uid": "w", "recurrenceId": "2026-03-09T10:00:00", "start": "2026-03-09T10:00:00",
                      "duration": "PT1H", "participants": {"1": {"participationStatus": "declined",
                      "calendarAddress": format!("mailto:{other}")}}}),
    });
    let mut c = calc(vec![Box::new(Memory { data, version: 0 })]);
    let free = c.free(&span("2026-03-09", "2026-03-09"), 30).unwrap();
    assert_eq!(free["free"][0]["end"], "2026-03-09T10:00+01:00");
}

#[test]
fn filters_look_at_every_copy_before_one_is_dropped() {
    let dir = Folder::new("filters");
    let one = "UID:m\nSUMMARY:meet\nDTSTART:20260302T100000\nDURATION:PT2H";
    let two = "UID:m\nSUMMARY:picnic\nDTSTART:20260302T100000\nDURATION:PT2H\nATTENDEE;CN=Sam:mailto:sam@example.test";
    let mut c = calc(vec![dir.source("A", &[one]), dir.source("Club", &[two])]);
    let club = Query {
        calendar: Some("Club".into()),
        ..span("2026-03-02", "2026-03-02")
    };
    assert_eq!(c.events(&club).unwrap()["total"], 1);
    let free = c.free(&club, 30).unwrap();
    assert_eq!(free["free"][0]["end"], "2026-03-02T10:00+01:00");
    let count = c.count(&club, "calendar").unwrap();
    assert_eq!(
        (
            count["total_hours"].clone(),
            count["groups"][0]["calendar"].clone()
        ),
        (json!(2.0), json!("Club"))
    );
    for query in [
        Query {
            text: Some("picnic".into()),
            ..span("2026-03-02", "2026-03-02")
        },
        Query {
            person: vec!["sam".into()],
            ..span("2026-03-02", "2026-03-02")
        },
    ] {
        assert_eq!(c.events(&query).unwrap()["total"], 1, "{query:?}");
    }
}

#[test]
fn twins_of_one_uid_and_start_have_ids_of_their_own_whatever_the_order() {
    let dir = Folder::new("twins");
    let one = "UID:s\nSUMMARY:one\nDTSTART:20260302T100000\nDURATION:PT1H";
    let two = "UID:s\nSUMMARY:two\nDTSTART:20260302T100000\nDURATION:PT3H";
    let ids = |events: &[&str]| {
        let mut c = calc(vec![dir.source("A", events)]);
        let got = c.events(&span("2026-03-02", "2026-03-02")).unwrap();
        let mut all: Vec<(String, String)> = got["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let id = e["id"].as_str().unwrap();
                let title = e["their_text"]["title"].as_str().unwrap();
                assert_eq!(c.event(id, 0).unwrap()["their_text"]["title"], title);
                (title.to_owned(), id.to_owned())
            })
            .collect();
        all.sort();
        all
    };
    let first = ids(&[one, two]);
    assert_ne!(first[0].1, first[1].1);
    assert_eq!(first, ids(&[two, one]));
    // the same in two accounts of one name carries one id: all of them are given
    let server = || -> Box<dyn Source> {
        Box::new(Memory {
            data: data("a"),
            version: 0,
        })
    };
    let mut c = calc(vec![server(), server()]);
    let id = c.events(&span("2026-03-02", "2026-03-02")).unwrap()["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(c.event(&id, 0).unwrap()["total"], 2);
}

fn data(uid: &str) -> Data {
    Data {
        calendars: vec![Calendar {
            account: ME.into(),
            key: "k".into(),
            name: "Work".into(),
            counts_for_busy: true,
        }],
        series: vec![Series {
            account: ME.into(),
            calendars: vec!["k".into()],
            event: json!({"uid": uid, "start": "2026-03-02T10:00:00", "duration": "PT1H"}),
        }],
        file: None,
    }
}

/// A source that can be told to fail, and whose state changes on each look.
struct Flaky {
    fails: Rc<Cell<bool>>,
    looks: u64,
    uid: &'static str,
}

impl Source for Flaky {
    fn state(&mut self) -> calc::Result<String> {
        if self.fails.get() {
            return calc::error("not reachable");
        }
        self.looks += 1;
        Ok(self.looks.to_string())
    }
    fn read(&mut self) -> calc::Result<Data> {
        Ok(data(self.uid))
    }
}

#[test]
fn a_later_source_that_fails_leaves_what_was_read_and_says_so() {
    let fails = Rc::new(Cell::new(false));
    let flaky = |fails: &Rc<Cell<bool>>, uid| -> Box<dyn Source> {
        Box::new(Flaky {
            fails: fails.clone(),
            looks: 0,
            uid,
        })
    };
    let never = Rc::new(Cell::new(false));
    let mut c = calc(vec![flaky(&never, "a"), flaky(&fails, "b")]);
    let day = span("2026-03-02", "2026-03-02");
    assert_eq!(c.events(&day).unwrap()["total"], 2);
    fails.set(true);
    for _ in 0..2 {
        let got = c.events(&day).unwrap();
        assert_eq!(got["total"], 2);
        assert!(got["stale"]["as_of"].is_string(), "{got}");
        assert_eq!(c.free(&day, 30).unwrap()["certain"], false);
        assert_eq!(c.count(&day, "month").unwrap()["certain"], false);
        assert!(c.calendars(&Query::default()).unwrap()["stale"].is_object());
    }
    fails.set(false);
    assert!(c.events(&day).unwrap().get("stale").is_none());
}

#[cfg(unix)]
#[test]
fn a_linked_file_and_one_replaced_under_a_running_server_are_read() {
    let dir = Folder::new("link");
    let one = "UID:a\nSUMMARY:a\nDTSTART:20260302T100000\nDURATION:PT1H";
    let two = "UID:b\nSUMMARY:b\nDTSTART:20260302T130000\nDURATION:PT1H";
    dir.ics("first", &[one]);
    dir.ics("second", &[one, two]);
    let link = dir.0.join("now.ics");
    std::os::unix::fs::symlink("first.ics", &link).unwrap();
    let config = "zone = \"Europe/Zurich\"\n[[source]]\nfile = \"now.ics\"\nname = \"Now\"\n";
    std::fs::write(dir.0.join("calc.toml"), config).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_calc"))
        .args(["--config", "calc.toml", "mcp"])
        .current_dir(&dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut ask = || {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "events", "arguments": {"from": "2026-03-02", "to": "2026-03-02"}}});
        writeln!(input, "{line}").unwrap();
        let mut answer = String::new();
        output.read_line(&mut answer).unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    };
    assert_eq!(ask()["total"], 1);
    // the link now names another file
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("second.ics", &link).unwrap();
    assert_eq!(ask()["total"], 2);
    // the file is replaced by another, moved over it
    let new = dir.ics("new", &[two]);
    std::fs::rename(new, dir.0.join("second.ics")).unwrap();
    assert_eq!(ask()["total"], 1);
    // and then is gone: what was read is kept, and said
    std::fs::remove_file(dir.0.join("second.ics")).unwrap();
    let got = ask();
    assert_eq!(got["total"], 1);
    assert!(got["stale"].is_object());
    drop(input);
    child.wait().unwrap();
}
