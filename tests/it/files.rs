//! `.ics` files as sources: alone, beside each other and beside a server.

use calc::answer::{Calc, Query};
use calc::config::{self, Work};
use calc::file::IcsFile;
use calc::source::{Calendar, Data, Memory, Series, Source, contract};
use serde_json::{Value, json};
use std::path::PathBuf;

const ME: &str = "one@example.test";

/// A made-up file, removed afterwards.
struct Ics(PathBuf);

impl Drop for Ics {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn ics(name: &str, events: &str) -> Ics {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}.ics", std::process::id()));
    let text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n");
    std::fs::write(&path, text).unwrap();
    Ics(path)
}

fn vevent(uid: &str, start: &str, more: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{uid} in the file\r\nDTSTART{start}\r\nDURATION:PT1H\r\n{more}END:VEVENT\r\n"
    )
}

fn file(ics: &Ics, name: &str, zone: &str) -> IcsFile {
    IcsFile::new(ics.0.clone(), name, zone, None).unwrap()
}

fn server() -> Memory {
    let calendar = |key: &str, name: &str| Calendar {
        account: ME.into(),
        key: key.into(),
        name: name.into(),
        counts_for_busy: true,
    };
    let event = json!({"uid": "both", "title": "both on the server", "start": "2026-03-02T11:00:00",
                       "timeZone": "Europe/Zurich", "duration": "PT2H"});
    Memory {
        data: Data {
            calendars: vec![calendar("a", "Team"), calendar("b", "Work")],
            series: vec![Series {
                account: ME.into(),
                calendars: vec!["a".into(), "b".into()],
                event,
            }],
            file: None,
        },
        version: 0,
    }
}

fn calc(sources: Vec<Box<dyn Source>>) -> Calc {
    Calc::new("Europe/Zurich", Work::default(), sources).unwrap()
}

fn day() -> Query {
    Query {
        after: Some("2026-03-02".into()),
        before: Some("2026-03-02".into()),
        ..Query::default()
    }
}

fn titles(answer: &Value) -> Vec<&str> {
    answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["their_text"]["title"].as_str().unwrap())
        .collect()
}

#[test]
fn a_file_keeps_the_contract_and_reads_floating_times_in_its_zone() {
    let one = ics(
        "floating",
        &(vevent("float", ":20260302T090000", "") + &vevent("day", ";VALUE=DATE:20260302", "")),
    );
    contract(&mut file(&one, "Old", "Europe/London"));
    let got = calc(vec![Box::new(file(&one, "Old", "Europe/London"))])
        .events(&day())
        .unwrap();
    let events = got["events"].as_array().unwrap();
    assert_eq!(events[0]["first_day"], "2026-03-02");
    assert_eq!(events[0]["last_day"], "2026-03-02");
    assert_eq!(events[1]["start"], "2026-03-02T10:00+01:00");
    assert_eq!(events[1]["floating"], true);
}

#[test]
fn the_same_uid_counts_once_and_the_server_wins() {
    let zone = ";TZID=Europe/Zurich:20260302T";
    let one = ics(
        "first",
        &(vevent("both", &format!("{zone}090000"), "")
            + &vevent("files", &format!("{zone}140000"), "")),
    );
    let two = ics("second", &vevent("files", &format!("{zone}160000"), ""));
    // the files come first in the configuration: the server still wins
    let mut c = calc(vec![
        Box::new(file(&one, "First", "Europe/Zurich")),
        Box::new(file(&two, "Second", "Europe/Zurich")),
        Box::new(server()),
    ]);
    let got = c.events(&day()).unwrap();
    assert_eq!(titles(&got), ["both on the server", "files in the file"]);
    assert_eq!(got["events"][0]["also_in"], json!(["First"]));
    assert_eq!(got["events"][1]["also_in"], json!(["Second"]));
    assert_eq!(got["events"][1]["calendar"], "First");
    assert_eq!(got["counted_once"]["events"], 2);

    let count = c.count(&day(), "calendar").unwrap();
    assert_eq!(count["total_hours"], 3.0);
    // the event of two calendars is in both rows
    assert_eq!(count["rows_exceed_total"], true);
    assert_eq!(count["counted_once"]["events"], 2);
    assert_eq!(
        c.count(&day(), "month").unwrap()["rows_exceed_total"],
        false
    );

    let calendars = c.calendars(&Query::default()).unwrap();
    let left: Vec<&Value> = calendars["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["file"] == true)
        .map(|c| &c["left_out_as_in_another_source"])
        .collect();
    assert_eq!(left, [1, 1]);
}

#[test]
fn what_was_not_carried_over_is_named_without_content() {
    let one = ics(
        "lost",
        &(vevent(
            "kept",
            ":20260302T090000",
            "X-MADE-UP-SECRET:hidden words\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nEND:VALARM\r\n",
        ) + "BEGIN:VEVENT\r\nUID:nowhen\r\nSUMMARY:hidden words\r\nEND:VEVENT\r\n"),
    );
    let mut c = calc(vec![Box::new(file(&one, "Old", "Europe/Zurich"))]);
    for answer in [
        c.calendars(&Query::default()).unwrap(),
        c.events(&day()).unwrap(),
        c.free(&day(), 30).unwrap(),
        c.count(&day(), "month").unwrap(),
    ] {
        let said = answer["not_carried"].to_string();
        assert!(said.contains("component VALARM"), "{said}");
        assert!(said.contains("property (an extension)"), "{said}");
        assert!(said.contains("event without a start"), "{said}");
        assert!(
            !said.contains("SECRET") && !said.contains("hidden"),
            "{said}"
        );
    }
    assert_eq!(c.free(&day(), 30).unwrap()["certain"], false);
}

#[test]
fn a_changed_file_is_read_again_and_another_kind_of_file_is_refused() {
    let one = ics("change", &vevent("a", ":20260302T090000", ""));
    let mut c = calc(vec![Box::new(file(&one, "Old", "Europe/Zurich"))]);
    assert_eq!(c.events(&day()).unwrap()["total"], 1);
    let two = vevent("a", ":20260302T090000", "") + &vevent("b", ":20260302T110000", "");
    std::fs::write(&one.0, format!("BEGIN:VCALENDAR\r\n{two}END:VCALENDAR\r\n")).unwrap();
    assert_eq!(c.events(&day()).unwrap()["total"], 2);
    std::fs::write(&one.0, "name,start\nsomething else\n").unwrap();
    // what was read before is kept and the answer says so
    let got = c.events(&day()).unwrap();
    assert_eq!(got["total"], 2);
    assert!(
        got["stale"]["why"]
            .as_str()
            .unwrap()
            .contains("not an iCalendar")
    );
    let free = c.free(&day(), 30).unwrap();
    assert_eq!(free["certain"], false);
    // with nothing read before there is nothing to answer from
    let mut new = calc(vec![Box::new(file(&one, "Old", "Europe/Zurich"))]);
    assert!(
        new.events(&day())
            .unwrap_err()
            .0
            .contains("not an iCalendar")
    );
}

#[test]
fn a_source_is_a_server_or_a_file() {
    let load = |source: &str| {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("sources-{}.toml", std::process::id()));
        std::fs::write(&path, format!("zone = \"Europe/Zurich\"\n{source}")).unwrap();
        let got = config::load(&path);
        std::fs::remove_file(&path).unwrap();
        got.map(|_| ()).map_err(|e| e.0)
    };
    assert_eq!(load("[[source]]\nfile = \"a.ics\"\nname = \"A\"\n"), Ok(()));
    for wrong in [
        "[[source]]\nfile = \"a.ics\"\n",
        "[[source]]\nfile = \"a.ics\"\nname = \"A\"\nurl = \"https://example.test\"\n",
        "[[source]]\nurl = \"https://example.test\"\n",
        "[[source]]\nfile = \"a.ics\"\nname = \"A\"\n[[source]]\nfile = \"b.ics\"\nname = \"A\"\n",
    ] {
        assert!(load(wrong).is_err(), "{wrong}");
    }
}
