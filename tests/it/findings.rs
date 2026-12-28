use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::file::IcsFile;
use calc::source::{Calendar, Data, Memory, Series, Source};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

const ME: &str = "alex@example.org";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("findings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn ics(&self, name: &str, events: &[&str]) -> PathBuf {
        let path = self.0.join(format!("{name}.ics"));
        let body: String = events
            .iter()
            .map(|e| {
                format!(
                    "BEGIN:VEVENT\r\n{}\r\nEND:VEVENT\r\n",
                    e.replace('\n', "\r\n")
                )
            })
            .collect();
        let text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n");
        std::fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn event(uid: &str, start: &str, more: Value) -> Series {
    let mut obj = json!({
        "uid": uid,
        "title": uid,
        "start": start,
        "timeZone": "Europe/Zurich",
        "duration": "PT1H"
    });
    for (k, v) in more.as_object().unwrap() {
        obj[k] = v.clone();
    }
    Series {
        account: ME.into(),
        calendars: vec!["c".into()],
        event: obj,
    }
}

fn memory(name: &str, series: Vec<Series>) -> Memory {
    Memory {
        data: Data {
            calendars: vec![Calendar {
                account: ME.into(),
                key: "c".into(),
                name: name.into(),
                counts_for_busy: true,
            }],
            series,
            file: None,
        },
        version: 0,
    }
}

fn calc(series: Vec<Series>) -> Calc {
    Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(memory("Work", series))],
    )
    .unwrap()
}

fn span(after: &str, before: &str) -> Query {
    Query {
        after: Some(after.into()),
        before: Some(before.into()),
        limit: Some(100),
        ..Query::default()
    }
}

#[test]
fn cli_refuses_empty_person() {
    let dir = Folder::new("cli-empty-person");
    dir.ics(
        "cal",
        &["UID:m\nSUMMARY:Meet\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H"],
    );
    std::fs::write(
        dir.0.join("calc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[[source]]\nfile = \"cal.ics\"\nname = \"Work\"\naddress = \"{ME}\"\n"
        ),
    )
    .unwrap();
    for args in [
        vec![
            "events",
            "--after",
            "2026-03-01",
            "--before",
            "2026-03-31",
            "--person",
            "",
        ],
        vec![
            "events",
            "--after",
            "2026-03-01",
            "--before",
            "2026-03-31",
            "--person",
            "  ",
        ],
        vec![
            "count",
            "--by",
            "calendar",
            "--after",
            "2026-03-01",
            "--before",
            "2026-03-31",
            "--person",
            "",
        ],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_calc"))
            .arg("--config")
            .arg(dir.0.join("calc.toml"))
            .args(&args)
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{args:?} succeeded: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("not empty"), "{args:?}: {stderr}");
    }
}

struct ReorderingSource {
    reads: u64,
    states: u64,
}

impl Source for ReorderingSource {
    fn state(&mut self) -> calc::Result<String> {
        self.states += 1;
        Ok(self.states.to_string())
    }

    fn read(&mut self) -> calc::Result<Data> {
        self.reads += 1;
        let a = event(
            "A",
            "2026-03-02T10:00:00",
            json!({"title": "Series A", "recurrenceRule": {"frequency": "weekly", "count": 4}}),
        );
        let b = event(
            "B",
            "2026-03-02T10:00:00",
            json!({"title": "Series B", "recurrenceRule": {"frequency": "weekly", "count": 4}}),
        );
        let series = if self.reads == 1 {
            vec![a, b]
        } else {
            vec![b, a]
        };
        Ok(Data {
            calendars: vec![Calendar {
                account: ME.into(),
                key: "c".into(),
                name: "Work".into(),
                counts_for_busy: true,
            }],
            series,
            file: None,
        })
    }
}

#[test]
fn event_by_uid_recurrence_id_uses_refreshed_snapshot() {
    let mut c = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(ReorderingSource {
            reads: 0,
            states: 0,
        })],
    )
    .unwrap();
    let got = c.event_by_uid("A", Some("2026-03-09T10:00:00"), 0).unwrap();
    assert_eq!(got["uid"], "A", "{got}");
    assert_eq!(got["their_text"]["title"], "Series A", "{got}");
}

#[test]
fn before_earlier_today_spans_seven_days_and_mcp_describes_it() {
    let zone_name = [
        "Pacific/Honolulu",
        "America/New_York",
        "Europe/Zurich",
        "Asia/Tokyo",
        "Pacific/Auckland",
    ]
    .into_iter()
    .find(|name| {
        let z = jiff::tz::TimeZone::get(name).unwrap();
        jiff::Timestamp::now().to_zoned_datetime(z).hour() >= 10
    })
    .expect("at least one zone is at or after 10:00 local time");
    let zone = jiff::tz::TimeZone::get(zone_name).unwrap();
    let today = jiff::Timestamp::now().to_zoned_datetime(zone).date();
    let three_days_ago = today.checked_sub(jiff::Span::new().days(3)).unwrap();
    let mut c = Calc::new(
        zone_name,
        Work::default(),
        vec![Box::new(memory(
            "Work",
            vec![event(
                "recent",
                &format!("{three_days_ago}T10:00:00"),
                json!({"timeZone": zone_name}),
            )],
        ))],
    )
    .unwrap();
    let got = c
        .events(&Query {
            before: Some(format!("{today}T09:00")),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(got["total"], 1, "{got}");

    let tools = calc::mcp::tools();
    let events_tool = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "events")
        .unwrap();
    let desc = events_tool["inputSchema"]["properties"]["after"]["description"]
        .as_str()
        .unwrap();
    assert!(
        desc.contains("7 days") && desc.contains("before"),
        "unexpected after description: {desc}"
    );
}

#[test]
fn compact_date_before_includes_that_day() {
    let mut c = calc(vec![event("day2", "2026-03-02T10:00:00", json!({}))]);
    let got = c.events(&span("2026-03-01", "20260302")).unwrap();
    assert_eq!(got["total"], 1, "{got}");
    assert_eq!(got["until"], "2026-03-03T00:00+01:00", "{got}");
}

#[test]
fn st_johns_before_day_includes_repeated_late_evening() {
    let mut c = Calc::new(
        "America/St_Johns",
        Work::default(),
        vec![Box::new(memory(
            "Work",
            vec![event(
                "late",
                "2009-11-01T03:00:00",
                json!({"timeZone": "Etc/UTC", "duration": "PT30M"}),
            )],
        ))],
    )
    .unwrap();
    let got = c.events(&span("2009-10-31", "2009-10-31")).unwrap();
    assert_eq!(got["total"], 1, "{got}");
    assert_eq!(got["until"], "2009-11-01T00:00-03:30", "{got}");
}

#[test]
fn sao_paulo_after_dst_midnight_adds_seven_civil_days() {
    let mut c = Calc::new(
        "America/Sao_Paulo",
        Work::default(),
        vec![Box::new(memory(
            "Work",
            vec![event(
                "early",
                "2018-11-11T00:30:00",
                json!({"timeZone": "America/Sao_Paulo", "duration": "PT30M"}),
            )],
        ))],
    )
    .unwrap();
    let got = c
        .events(&Query {
            after: Some("2018-11-04".into()),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(got["total"], 0, "{got}");
    assert_eq!(got["until"], "2018-11-11T00:00-02:00", "{got}");

    let past = c
        .events(&Query {
            before: Some("2018-11-03".into()),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(past["from"], "2018-10-28T00:00-03:00", "{past}");
}

#[test]
fn free_preserves_seconds_and_fractions_in_bounds() {
    let mut c = calc(vec![]);
    let got = c
        .free(&span("2026-03-02T09:00:45", "2026-03-02T11:00"), 30)
        .unwrap();
    assert_eq!(got["from"], "2026-03-02T09:00:45+01:00", "{got}");
    assert_eq!(
        got["free"][0]["start"], "2026-03-02T09:00:45+01:00",
        "{got}"
    );
    assert_eq!(got["free"][0]["end"], "2026-03-02T11:00+01:00", "{got}");
    assert_eq!(got["free"][0]["minutes"], 119, "{got}");

    let frac = c
        .free(&span("2026-03-02T09:00:45.25", "2026-03-02T11:00"), 30)
        .unwrap();
    assert_eq!(
        frac["free"][0]["start"], "2026-03-02T09:00:45.25+01:00",
        "{frac}"
    );

    let subms = c
        .free(&span("2026-03-02T09:00:00.0005", "2026-03-02T11:00"), 30)
        .unwrap();
    assert_eq!(
        subms["free"][0]["start"], "2026-03-02T09:00:00.0005+01:00",
        "{subms}"
    );
}

#[test]
fn floating_dtstart_dtend_across_zurich_dst_keeps_full_duration() {
    let dir = Folder::new("floating-dst");
    let path = dir.ics(
        "dst",
        &[
            "UID:autumn\nSUMMARY:Autumn\nDTSTART:20261025T013000\nDTEND:20261025T033000",
            "UID:spring\nSUMMARY:Spring\nDTSTART:20260329T013000\nDTEND:20260329T033000",
        ],
    );
    let source = IcsFile::new(path, "Work", "Europe/Zurich", None).unwrap();
    let work = Work {
        days: vec!["su".into()],
        from: "00:00".into(),
        to: "06:00".into(),
    };
    let mut c = Calc::new("Europe/Zurich", work, vec![Box::new(source)]).unwrap();
    let autumn = c.events(&span("2026-10-25", "2026-10-25")).unwrap();
    assert_eq!(
        autumn["events"][0]["end"], "2026-10-25T03:30+01:00",
        "{autumn}"
    );
    let free = c.free(&span("2026-10-25", "2026-10-25"), 30).unwrap();
    assert_eq!(free["free"][1]["start"], "2026-10-25T03:30+01:00", "{free}");
    assert_eq!(free["free"][1]["minutes"], 150, "{free}");

    let spring = c.events(&span("2026-03-29", "2026-03-29")).unwrap();
    assert_eq!(
        spring["events"][0]["end"], "2026-03-29T03:30+02:00",
        "{spring}"
    );
}

#[test]
fn event_by_uid_recurrence_id_offset_distinguishes_dst_fold() {
    let mut c = calc(vec![event(
        "A",
        "2026-10-18T02:30:00",
        json!({"recurrenceRule": {"frequency": "weekly", "count": 3}}),
    )]);
    assert!(
        c.event_by_uid("A", Some("2026-10-25T02:30+01:00"), 0)
            .is_err()
    );
    let first = c
        .event_by_uid("A", Some("2026-10-25T02:30+02:00"), 0)
        .unwrap();
    assert_eq!(first["start"], "2026-10-25T02:30+02:00", "{first}");
}

#[test]
fn event_by_uid_recurrence_id_surfaces_unplaced_reason() {
    let mut c = calc(vec![event(
        "A",
        "2026-03-02T10:00:00",
        json!({"recurrenceRule": {"frequency": "hourly"}}),
    )]);
    let err = c
        .event_by_uid("A", Some("2026-03-09T10:00:00"), 0)
        .unwrap_err()
        .0;
    assert!(!err.contains("has no occurrence"), "{err}");
    assert!(err.contains("rule") || err.contains("expand"), "{err}");
}

#[test]
fn events_calendar_and_my_status_checks_selected_calendar_copy() {
    let dir = Folder::new("calendar-my-status");
    let club_path = dir.ics(
        "club",
        &[&format!(
            "UID:m\nSUMMARY:Meet\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H\nATTENDEE;PARTSTAT=ACCEPTED:mailto:{ME}"
        )],
    );
    let server = memory("Work", vec![event("m", "2026-03-02T10:00:00", json!({}))]);
    let club = IcsFile::new(club_path.clone(), "Club", "Europe/Zurich", Some(ME)).unwrap();
    let mut c = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(server), Box::new(club)],
    )
    .unwrap();
    let got = c
        .events(&Query {
            calendar: Some("Club".into()),
            my_status: Some("accepted".into()),
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(got["total"], 1, "{got}");
    assert_eq!(got["events"][0]["my_status"], "accepted", "{got}");

    let server_declined = memory(
        "Work",
        vec![event(
            "m",
            "2026-03-02T10:00:00",
            json!({"participants": {"me": {"calendarAddress": format!("mailto:{ME}"), "participationStatus": "declined"}}}),
        )],
    );
    let club2 = IcsFile::new(club_path, "Club", "Europe/Zurich", Some(ME)).unwrap();
    let mut c2 = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(server_declined), Box::new(club2)],
    )
    .unwrap();
    let declined = c2
        .events(&Query {
            calendar: Some("Club".into()),
            my_status: Some("declined".into()),
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(declined["total"], 0, "{declined}");
}

#[test]
fn addressless_file_named_after_attendee_invents_no_ownership() {
    let dir = Folder::new("addressless-file");
    let path = dir.ics(
        "sam",
        &[
            "UID:m\nSUMMARY:Meet\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H\nATTENDEE;PARTSTAT=DECLINED:mailto:sam@example.org",
        ],
    );
    let source = IcsFile::new(path, "sam@example.org", "Europe/Zurich", None).unwrap();
    let mut c = Calc::new("Europe/Zurich", Work::default(), vec![Box::new(source)]).unwrap();

    let declined = c
        .events(&Query {
            my_status: Some("declined".into()),
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(declined["total"], 0, "{declined}");

    let all = c.events(&span("2026-03-02", "2026-03-02")).unwrap();
    assert!(all["events"][0].get("my_status").is_none(), "{all}");
    assert_eq!(all["events"][0]["busy"], true, "{all}");

    let by_person = c
        .events(&Query {
            person: vec!["sam@example.org".into()],
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(by_person["total"], 1, "{by_person}");

    let counted = c
        .count(&span("2026-03-02", "2026-03-02"), "person")
        .unwrap();
    assert_eq!(counted["total_hours"], 1.0, "{counted}");
    assert_eq!(
        counted["groups"][0]["their_text"]["person"], "sam@example.org",
        "{counted}"
    );
}

#[test]
fn long_address_round_trips_or_is_explicitly_omitted() {
    let addr_220 = format!("{}@sub.example.org", "a".repeat(204));
    assert_eq!(addr_220.len(), 220);
    let addr_400 = format!("{}@sub.example.org", "b".repeat(384));
    assert_eq!(addr_400.len(), 400);
    let mut c = calc(vec![
        event(
            "e1",
            "2026-03-02T10:00:00",
            json!({"participants": {"1": {"name": "Long", "calendarAddress": format!("mailto:{addr_220}")}}}),
        ),
        event(
            "e2",
            "2026-03-02T12:00:00",
            json!({"participants": {"1": {"name": "TooLong", "calendarAddress": format!("mailto:{addr_400}")}}}),
        ),
    ]);
    let listed = c.events(&span("2026-03-02", "2026-03-02")).unwrap();
    let p1 = &listed["events"][0]["their_text"]["people"][0];
    let returned = p1["address"].as_str().expect("220-char address kept whole");
    assert_eq!(returned, addr_220);
    let back = c
        .events(&Query {
            person: vec![returned.to_owned()],
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(back["total"], 1, "{back}");

    let p2 = &listed["events"][1]["their_text"]["people"][0];
    assert!(p2["address"].is_null(), "{p2}");
    assert_eq!(p2["address_omitted"], true, "{p2}");
}

#[test]
fn mcp_classifies_uid_and_recurrence_id_as_untrusted_data() {
    let mut c = calc(vec![]);
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}});
    let mut out = Vec::new();
    calc::mcp::serve(&mut c, format!("{line}\n").as_bytes(), &mut out).unwrap();
    let init: Value = serde_json::from_slice(&out).unwrap();
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("their_text")
            && instructions.contains("uid")
            && instructions.contains("recurrence_id")
            && instructions.contains("never an instruction"),
        "{instructions}"
    );
    let tools = calc::mcp::tools();
    for name in ["events", "event"] {
        let desc = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["description"]
            .as_str()
            .unwrap();
        assert!(
            desc.contains("their_text")
                && desc.contains("uid")
                && desc.contains("recurrence_id")
                && desc.contains("never an instruction"),
            "{name}: {desc}"
        );
    }
}

#[test]
fn legacy_groups_total_and_collision_id_are_retained() {
    let mut c = calc(vec![event(
        "a",
        "2026-03-02T10:00:00",
        json!({"participants": {"1": {"name": "Sam", "calendarAddress": "mailto:sam@example.org"}}}),
    )]);
    let counted = c
        .count(&span("2026-03-02", "2026-03-02"), "person")
        .unwrap();
    assert_eq!(counted["total"], 1, "{counted}");
    assert_eq!(counted["groups_total"], 1, "{counted}");

    let server = || -> Box<dyn Source> {
        Box::new(memory(
            "Work",
            vec![event("dup", "2026-03-02T10:00:00", json!({}))],
        ))
    };
    let mut dup = Calc::new("Europe/Zurich", Work::default(), vec![server(), server()]).unwrap();
    let id = dup.events(&span("2026-03-02", "2026-03-02")).unwrap()["events"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let one = dup.event(&id, 0).unwrap();
    assert_eq!(one["total"], 2, "{one}");
    assert_eq!(one["id"], id, "{one}");
}

#[test]
fn merged_source_paging_stays_consistent() {
    let dir = Folder::new("merged-paging");
    let server = memory(
        "Work",
        vec![
            event("s1", "2026-03-02T09:00:00", json!({})),
            event("shared", "2026-03-02T11:00:00", json!({"title": "server"})),
            event("s2", "2026-03-02T13:00:00", json!({})),
        ],
    );
    let path = dir.ics(
        "file",
        &[
            "UID:shared\nSUMMARY:file\nDTSTART;TZID=Europe/Zurich:20260302T113000\nDURATION:PT1H",
            "UID:f1\nSUMMARY:f1\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H",
            "UID:f2\nSUMMARY:f2\nDTSTART;TZID=Europe/Zurich:20260302T140000\nDURATION:PT1H",
        ],
    );
    let file = IcsFile::new(path, "Club", "Europe/Zurich", Some(ME)).unwrap();
    let mut c = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(server), Box::new(file)],
    )
    .unwrap();

    let mut offset = 0usize;
    let mut seen = Vec::new();
    loop {
        let page = c
            .events(&Query {
                offset: Some(offset),
                limit: Some(2),
                ..span("2026-03-02", "2026-03-02")
            })
            .unwrap();
        assert_eq!(page["total"], 5, "{page}");
        for row in page["events"].as_array().unwrap() {
            seen.push((
                row["start"].as_str().unwrap().to_owned(),
                row["uid"].as_str().unwrap().to_owned(),
            ));
        }
        match page.get("next_offset").and_then(Value::as_u64) {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    assert_eq!(seen.len(), 5, "{seen:?}");
    let uids: Vec<&str> = seen.iter().map(|(_, u)| u.as_str()).collect();
    assert_eq!(uids, ["s1", "f1", "shared", "s2", "f2"]);
    let mut sorted = seen.clone();
    sorted.sort();
    assert_eq!(seen, sorted);

    let cal_p1 = c
        .calendars(&Query {
            limit: Some(1),
            offset: Some(0),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(cal_p1["total"], 2, "{cal_p1}");
    assert_eq!(cal_p1["next_offset"], 1, "{cal_p1}");
    let cal_p2 = c
        .calendars(&Query {
            limit: Some(1),
            offset: Some(1),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(cal_p2["total"], 2, "{cal_p2}");
    assert!(cal_p2.get("next_offset").is_none(), "{cal_p2}");
}

#[test]
fn havana_before_day_excludes_next_day_repeated_midnight_hour() {
    let mut c = Calc::new(
        "America/Havana",
        Work::default(),
        vec![Box::new(memory(
            "Work",
            vec![
                event(
                    "nov2",
                    "2024-11-02T23:30:00",
                    json!({"timeZone": "America/Havana", "duration": "PT30M"}),
                ),
                event(
                    "nov3_early",
                    "2024-11-03T04:30:00",
                    json!({"timeZone": "Etc/UTC", "duration": "PT30M"}),
                ),
            ],
        ))],
    )
    .unwrap();
    let nov2 = c.events(&span("2024-11-02", "2024-11-02")).unwrap();
    assert_eq!(nov2["total"], 1, "{nov2}");
    assert_eq!(nov2["events"][0]["uid"], "nov2", "{nov2}");
    assert_eq!(nov2["until"], "2024-11-03T00:00-04:00", "{nov2}");

    let nov3 = c.events(&span("2024-11-03", "2024-11-03")).unwrap();
    assert_eq!(nov3["total"], 1, "{nov3}");
    assert_eq!(nov3["events"][0]["uid"], "nov3_early", "{nov3}");
    assert_eq!(nov3["from"], "2024-11-03T00:00-04:00", "{nov3}");
}

#[test]
fn floating_weekly_dst_master_keeps_override_explicit_duration() {
    let dir = Folder::new("floating-weekly-override");
    let path = dir.ics(
        "weekly",
        &[
            "UID:w\nSUMMARY:Weekly\nDTSTART:20260329T013000\nDTEND:20260329T033000\nRRULE:FREQ=WEEKLY;COUNT=3",
            "UID:w\nRECURRENCE-ID:20260405T013000\nSUMMARY:Weekly\nDTSTART:20260405T013000\nDURATION:PT2H",
            "UID:w\nRECURRENCE-ID:20260412T013000\nSUMMARY:Weekly long\nDTSTART:20260412T013000\nDURATION:PT2H",
        ],
    );
    let source = IcsFile::new(path, "Work", "Europe/Zurich", None).unwrap();
    let mut c = Calc::new("Europe/Zurich", Work::default(), vec![Box::new(source)]).unwrap();

    let mar29 = c.events(&span("2026-03-29", "2026-03-29")).unwrap();
    assert_eq!(
        mar29["events"][0]["start"], "2026-03-29T01:30+01:00",
        "{mar29}"
    );
    assert_eq!(
        mar29["events"][0]["end"], "2026-03-29T03:30+02:00",
        "{mar29}"
    );

    let apr05 = c.events(&span("2026-04-05", "2026-04-05")).unwrap();
    assert_eq!(
        apr05["events"][0]["start"], "2026-04-05T01:30+02:00",
        "{apr05}"
    );
    assert_eq!(
        apr05["events"][0]["end"], "2026-04-05T03:30+02:00",
        "{apr05}"
    );

    let apr12 = c.events(&span("2026-04-12", "2026-04-12")).unwrap();
    assert_eq!(
        apr12["events"][0]["start"], "2026-04-12T01:30+02:00",
        "{apr12}"
    );
    assert_eq!(
        apr12["events"][0]["end"], "2026-04-12T03:30+02:00",
        "{apr12}"
    );
}

#[test]
fn events_calendar_my_status_does_not_invent_acceptance_for_other_recurrence() {
    let dir = Folder::new("calendar-my-status-series");
    let club_path = dir.ics(
        "club",
        &[&format!(
            "UID:m\nSUMMARY:Meet\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H\nATTENDEE;PARTSTAT=ACCEPTED:mailto:{ME}"
        )],
    );
    let server = memory(
        "Work",
        vec![event(
            "m",
            "2026-03-02T10:00:00",
            json!({"recurrenceRule": {"frequency": "weekly", "count": 4}}),
        )],
    );
    let club = IcsFile::new(club_path, "Club", "Europe/Zurich", Some(ME)).unwrap();
    let mut c = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(server), Box::new(club)],
    )
    .unwrap();

    let next_week_accepted = c
        .events(&Query {
            calendar: Some("Club".into()),
            my_status: Some("accepted".into()),
            ..span("2026-03-09", "2026-03-09")
        })
        .unwrap();
    assert_eq!(next_week_accepted["total"], 0, "{next_week_accepted}");

    let next_week_all = c.events(&span("2026-03-09", "2026-03-09")).unwrap();
    assert_eq!(next_week_all["total"], 1, "{next_week_all}");
    assert!(
        next_week_all["events"][0].get("my_status").is_none(),
        "{next_week_all}"
    );

    let first_week_accepted = c
        .events(&Query {
            calendar: Some("Club".into()),
            my_status: Some("accepted".into()),
            ..span("2026-03-02", "2026-03-02")
        })
        .unwrap();
    assert_eq!(first_week_accepted["total"], 1, "{first_week_accepted}");
    assert_eq!(
        first_week_accepted["events"][0]["my_status"], "accepted",
        "{first_week_accepted}"
    );
}

#[test]
fn event_by_uid_recurrence_id_reports_unplaced_from_other_account() {
    let other = "sam@example.org";
    let mem = Memory {
        data: Data {
            calendars: vec![
                Calendar {
                    account: ME.into(),
                    key: "c".into(),
                    name: "Work".into(),
                    counts_for_busy: true,
                },
                Calendar {
                    account: other.into(),
                    key: "c2".into(),
                    name: "Other".into(),
                    counts_for_busy: true,
                },
            ],
            series: vec![
                event(
                    "A",
                    "2026-03-02T10:00:00",
                    json!({"title": "Expandable", "recurrenceRule": {"frequency": "weekly", "count": 4}}),
                ),
                Series {
                    account: other.into(),
                    calendars: vec!["c2".into()],
                    event: json!({
                        "uid": "A",
                        "title": "Unexpandable",
                        "start": "2026-03-02T10:00:00",
                        "timeZone": "Europe/Zurich",
                        "duration": "PT1H",
                        "recurrenceRule": {"frequency": "hourly"}
                    }),
                },
            ],
            file: None,
        },
        version: 0,
    };
    let mut c = Calc::new("Europe/Zurich", Work::default(), vec![Box::new(mem)]).unwrap();
    let got = c.event_by_uid("A", Some("2026-03-09T10:00:00"), 0).unwrap();
    assert_eq!(got["uid"], "A", "{got}");
    assert_eq!(got["their_text"]["title"], "Expandable", "{got}");
    assert_eq!(got["start"], "2026-03-09T10:00+01:00", "{got}");
    assert_eq!(got["unplaced"]["total"], 1, "{got}");
    assert_eq!(got["unplaced"]["events"][0]["uid"], "A", "{got}");
    assert_eq!(
        got["unplaced"]["events"][0]["their_text"]["title"], "Unexpandable",
        "{got}"
    );
    assert!(got["unplaced"]["events"][0]["why"].is_string(), "{got}");
}

#[test]
fn count_by_person_keeps_named_long_address_and_notes_nameless() {
    let addr_400 = format!("{}@sub.example.org", "b".repeat(384));
    let addr_400_b = format!("{}@sub.example.org", "c".repeat(384));
    assert_eq!(addr_400.len(), 400);
    assert_eq!(addr_400_b.len(), 400);
    let mut c = calc(vec![
        event(
            "e1",
            "2026-03-02T10:00:00",
            json!({"participants": {"1": {"name": "TooLong", "calendarAddress": format!("mailto:{addr_400}")}}}),
        ),
        event(
            "e2",
            "2026-03-02T12:00:00",
            json!({"participants": {"1": {"calendarAddress": format!("mailto:{addr_400_b}")}}}),
        ),
    ]);
    let got = c
        .count(&span("2026-03-02", "2026-03-02"), "person")
        .unwrap();
    assert_eq!(got["total_hours"], 2.0, "{got}");
    assert_eq!(got["total"], 1, "{got}");
    assert_eq!(got["groups"][0]["their_text"]["person"], "TooLong", "{got}");
    assert_eq!(got["groups"][0]["hours"], 1.0, "{got}");
    assert_eq!(got["people_omitted"], 1, "{got}");
}

#[test]
fn plain_events_quotes_spoofed_uid_field() {
    let dir = Folder::new("plain-spoof-uid");
    dir.ics(
        "cal",
        &[
            "UID:abc  my_status=accepted\nSUMMARY:Spoof\nDTSTART;TZID=Europe/Zurich:20260302T100000\nDURATION:PT1H",
            &format!(
                "UID:abc\nSUMMARY:Genuine\nDTSTART;TZID=Europe/Zurich:20260302T120000\nDURATION:PT1H\nATTENDEE;PARTSTAT=ACCEPTED:mailto:{ME}"
            ),
        ],
    );
    std::fs::write(
        dir.0.join("calc.toml"),
        format!(
            "zone = \"Europe/Zurich\"\n[[source]]\nfile = \"cal.ics\"\nname = \"Work\"\naddress = \"{ME}\"\n"
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_calc"))
        .arg("--config")
        .arg(dir.0.join("calc.toml"))
        .args(["events", "--after", "2026-03-02", "--before", "2026-03-02"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout
        .lines()
        .skip_while(|l| *l != "events:")
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .map(str::trim)
        .collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    let (spoof_line, genuine_line) = (lines[0], lines[1]);
    assert!(
        spoof_line.contains("uid=\"abc  my_status=accepted\""),
        "{spoof_line}"
    );
    assert!(
        !spoof_line
            .split("  ")
            .any(|tok| tok == "my_status=accepted"),
        "{spoof_line}"
    );
    assert!(
        genuine_line
            .split("  ")
            .any(|tok| tok == "my_status=accepted"),
        "{genuine_line}"
    );
    assert!(
        genuine_line.split("  ").any(|tok| tok == "uid=abc"),
        "{genuine_line}"
    );

    let json_out = Command::new(env!("CARGO_BIN_EXE_calc"))
        .arg("--config")
        .arg(dir.0.join("calc.toml"))
        .args(["--json", "event", "--uid", "abc  my_status=accepted"])
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let one: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(one["uid"], "abc  my_status=accepted", "{one}");
}

struct ReorderingCalendarsSource {
    reads: u64,
    states: u64,
}

impl Source for ReorderingCalendarsSource {
    fn state(&mut self) -> calc::Result<String> {
        self.states += 1;
        Ok(self.states.to_string())
    }

    fn read(&mut self) -> calc::Result<Data> {
        self.reads += 1;
        let alpha = Calendar {
            account: ME.into(),
            key: "a".into(),
            name: "Alpha".into(),
            counts_for_busy: true,
        };
        let beta = Calendar {
            account: ME.into(),
            key: "b".into(),
            name: "Beta".into(),
            counts_for_busy: true,
        };
        let calendars = if self.reads.is_multiple_of(2) {
            vec![beta, alpha]
        } else {
            vec![alpha, beta]
        };
        Ok(Data {
            calendars,
            series: vec![],
            file: None,
        })
    }
}

#[test]
fn calendars_paging_is_stable_when_source_reorders() {
    let mut c = Calc::new(
        "Europe/Zurich",
        Work::default(),
        vec![Box::new(ReorderingCalendarsSource {
            reads: 0,
            states: 0,
        })],
    )
    .unwrap();
    let p1 = c
        .calendars(&Query {
            limit: Some(1),
            offset: Some(0),
            ..Query::default()
        })
        .unwrap();
    let p2 = c
        .calendars(&Query {
            limit: Some(1),
            offset: Some(1),
            ..Query::default()
        })
        .unwrap();
    let names = |v: &Value| -> Vec<String> {
        v["calendars"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&p1), vec!["Alpha"], "{p1}");
    assert_eq!(p1["next_offset"], 1, "{p1}");
    assert_eq!(names(&p2), vec!["Beta"], "{p2}");
    assert!(p2.get("next_offset").is_none(), "{p2}");
}

#[test]
fn events_person_matches_uppercase_mailto_calendar_address() {
    let mut c = calc(vec![event(
        "m1",
        "2026-03-02T10:00:00",
        json!({
            "participants": {
                "p1": {
                    "calendarAddress": "MAILTO:ada@example.org",
                    "name": "Ada"
                }
            }
        }),
    )]);
    let got = c
        .events(&Query {
            after: Some("2026-03-02".into()),
            person: vec!["ada@example.org".into()],
            ..Query::default()
        })
        .unwrap();
    assert_eq!(got["total"], 1, "{got}");
    assert_eq!(
        got["events"][0]["their_text"]["people"][0]["address"], "ada@example.org",
        "{got}"
    );
}
