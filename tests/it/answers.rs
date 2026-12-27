use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::source::{Calendar, Data, Memory, Series, contract};
use serde_json::{Value, json};

const ME: &str = "one@example.test";

fn event(uid: &str, start: &str, more: Value) -> Series {
    let mut event = json!({"uid": uid, "title": uid, "start": start, "timeZone": "Europe/Zurich", "duration": "PT1H"});
    for (k, v) in more.as_object().unwrap() {
        event[k] = v.clone();
    }
    Series {
        account: ME.into(),
        calendars: vec!["c".into()],
        event,
    }
}

fn memory(series: Vec<Series>) -> Memory {
    let calendar = Calendar {
        account: ME.into(),
        key: "c".into(),
        name: "Work".into(),
        counts_for_busy: true,
    };
    Memory {
        data: Data {
            calendars: vec![calendar],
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
        vec![Box::new(memory(series))],
    )
    .unwrap()
}

fn span(from: &str, to: &str) -> Query {
    Query {
        after: Some(from.into()),
        before: Some(to.into()),
        limit: Some(100),
        ..Query::default()
    }
}

fn starts(answer: &Value) -> Vec<&str> {
    answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["start"].as_str().unwrap())
        .collect()
}

#[test]
fn stand_in_keeps_the_contract() {
    contract(&mut memory(vec![event(
        "a",
        "2026-01-01T10:00:00",
        json!({}),
    )]));
}

#[test]
fn daylight_saving_changes() {
    let mut c = calc(vec![
        event(
            "spring",
            "2026-03-22T02:30:00",
            json!({"recurrenceRule": {"frequency": "weekly", "count": 3}}),
        ),
        event(
            "autumn",
            "2026-10-18T02:30:00",
            json!({"recurrenceRule": {"frequency": "weekly", "count": 3}}),
        ),
    ]);
    // the skipped 02:30 is read with the offset before the change, the repeated one is the first
    assert_eq!(
        starts(&c.events(&span("2026-03-01", "2026-04-30")).unwrap()),
        [
            "2026-03-22T02:30+01:00",
            "2026-03-29T03:30+02:00",
            "2026-04-05T02:30+02:00"
        ]
    );
    assert_eq!(
        starts(&c.events(&span("2026-10-01", "2026-11-30")).unwrap()),
        [
            "2026-10-18T02:30+02:00",
            "2026-10-25T02:30+02:00",
            "2026-11-01T02:30+01:00"
        ]
    );
}

#[test]
fn a_day_and_24_hours_differ_across_the_change() {
    let mut c = calc(vec![
        event("day", "2026-03-28T09:00:00", json!({"duration": "P1D"})),
        event("hours", "2026-03-28T09:00:00", json!({"duration": "PT24H"})),
    ]);
    let answer = c.events(&span("2026-03-28", "2026-03-29")).unwrap();
    let mut ends: Vec<&str> = answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["end"].as_str().unwrap())
        .collect();
    ends.sort();
    assert_eq!(ends, ["2026-03-29T09:00+02:00", "2026-03-29T10:00+02:00"]);
}

#[test]
fn other_zones_and_floating_times() {
    let mut c = calc(vec![
        event(
            "ny",
            "2026-03-10T09:00:00",
            json!({"timeZone": "America/New_York"}),
        ),
        event("floating", "2026-03-10T09:00:00", json!({"timeZone": null})),
    ]);
    let answer = c.events(&span("2026-03-10", "2026-03-10")).unwrap();
    assert_eq!(
        starts(&answer),
        ["2026-03-10T09:00+01:00", "2026-03-10T14:00+01:00"]
    );
    assert_eq!(answer["events"][0]["floating"], true);
    assert_eq!(answer["events"][1]["event_zone"], "America/New_York");
}

#[test]
fn all_day_events_are_dates() {
    let mut c = calc(vec![
        event(
            "one",
            "2026-03-29T00:00:00",
            json!({"duration": "P1D", "showWithoutTime": true, "timeZone": null}),
        ),
        event(
            "abroad",
            "2026-03-30T00:00:00",
            json!({"duration": "P2D", "showWithoutTime": true, "timeZone": "Pacific/Auckland"}),
        ),
    ]);
    let answer = c.events(&span("2026-03-29", "2026-04-02")).unwrap();
    let dates: Vec<(&str, &str)> = answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["first_day"].as_str().unwrap(),
                e["last_day"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        dates,
        [("2026-03-29", "2026-03-29"), ("2026-03-30", "2026-03-31")]
    );
    assert!(c.events(&span("2026-04-03", "2026-04-03")).unwrap()["total"] == 0);
}

#[test]
fn changed_and_cancelled_occurrences() {
    let mut c = calc(vec![event(
        "series",
        "2026-06-01T09:00:00",
        json!({"recurrenceRule": {"frequency": "daily", "count": 5}, "recurrenceOverrides": {
            "2026-06-02T09:00:00": {"excluded": true},
            "2026-06-03T09:00:00": {"start": "2026-06-03T15:00:00", "title": "moved"},
            "2026-06-04T09:00:00": {"status": "cancelled"},
            "2026-06-05T09:00:00": {"start": "2026-07-20T09:00:00"},
            "2026-06-10T09:00:00": {}}}),
    )]);
    let answer = c.events(&span("2026-06-01", "2026-06-30")).unwrap();
    assert_eq!(
        starts(&answer),
        [
            "2026-06-01T09:00+02:00",
            "2026-06-03T15:00+02:00",
            "2026-06-04T09:00+02:00",
            "2026-06-10T09:00+02:00"
        ]
    );
    assert_eq!(answer["events"][2]["status"], "cancelled");
    assert_eq!(answer["events"][2]["busy"], false);
    // moved out of its month into another, and found there
    let july = c.events(&span("2026-07-01", "2026-07-31")).unwrap();
    assert_eq!(starts(&july), ["2026-07-20T09:00+02:00"]);
    // ids: of the series, of the occurrence, and both answer
    let moved = answer["events"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(c.event(&moved, 0).unwrap()["their_text"]["title"], "moved");
    let series = answer["events"][1]["series"].as_str().unwrap().to_owned();
    assert!(
        c.event(&series, 0).unwrap()["their_text"]["recurrence_rule"]
            .as_str()
            .unwrap()
            .contains("\"count\":5")
    );
    assert_eq!(&series[14..15], "8");
}

#[test]
fn what_cannot_be_placed_is_said() {
    let mut c = calc(vec![
        event(
            "zone",
            "2026-06-01T09:00:00",
            json!({"timeZone": "Mars/Olympus"}),
        ),
        event(
            "rule",
            "2020-01-01T09:00:00",
            json!({"recurrenceRule": {"frequency": "hourly"}}),
        ),
        event(
            "over",
            "2020-01-01T09:00:00",
            json!({"recurrenceRule": {"frequency": "hourly", "until": "2020-02-01T00:00:00"}}),
        ),
    ]);
    let answer = c.events(&span("2026-06-01", "2026-06-07")).unwrap();
    assert_eq!(answer["total"], 0);
    assert_eq!(answer["unplaced"]["total"], 2);
    let free = c.free(&span("2026-06-01", "2026-06-01"), 30).unwrap();
    assert_eq!(free["certain"], false);
    assert!(free["warning"].is_string());
}

#[test]
fn free_times_and_hours() {
    let mut c = calc(vec![
        event("a", "2026-03-30T10:00:00", json!({})),
        event(
            "b",
            "2026-03-30T10:30:00",
            json!({"participants": {"x": {"name": "Bo", "calendarAddress": "mailto:bo@example.net"}}}),
        ),
        event(
            "lunch",
            "2026-03-30T12:00:00",
            json!({"freeBusyStatus": "free"}),
        ),
        event(
            "no",
            "2026-03-30T14:00:00",
            json!({"participants": {"x": {"calendarAddress": format!("mailto:{ME}"), "participationStatus": "declined"}}}),
        ),
        event("month", "2026-03-31T23:00:00", json!({"duration": "PT3H"})),
    ]);
    let free = c.free(&span("2026-03-28", "2026-03-30"), 30).unwrap();
    assert_eq!(
        free["free"],
        json!([{"start": "2026-03-30T09:00+02:00", "end": "2026-03-30T10:00+02:00", "minutes": 60},
               {"start": "2026-03-30T11:30+02:00", "end": "2026-03-30T17:00+02:00", "minutes": 330}])
    );
    let months = c.count(&span("2026-03-01", "2026-04-30"), "month").unwrap();
    assert_eq!(months["total_hours"], 6.0);
    assert_eq!(
        months["groups"],
        json!([{"month": "2026-03", "hours": 4.0, "events": 4, "all_day_events": 0},
                                        {"month": "2026-04", "hours": 2.0, "events": 1, "all_day_events": 0}])
    );
    let people = c
        .count(&span("2026-03-01", "2026-04-30"), "person")
        .unwrap();
    assert_eq!(
        people["groups"],
        json!([{"their_text": {"person": "bo@example.net"}, "hours": 1.0, "events": 1, "all_day_events": 0}])
    );
    let query = Query {
        person: vec!["bo".into()],
        ..span("2026-03-01", "2026-04-30")
    };
    assert_eq!(c.events(&query).unwrap()["total"], 1);
}

#[test]
fn mcp_answers_and_refuses() {
    let mut c = calc(vec![event(
        "a",
        "2026-03-30T10:00:00",
        json!({"description": "x".repeat(1500)}),
    )]);
    let ask = |c: &mut Calc, name: &str, args: Value| -> Value {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
        let mut out = Vec::new();
        calc::mcp::serve(c, format!("{line}\n").as_bytes(), &mut out).unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()["result"].clone()
    };
    let text = |r: &Value| r["content"][0]["text"].as_str().unwrap().to_owned();
    let events: Value =
        serde_json::from_str(&text(&ask(&mut c, "events", json!({"from": "2026-03-30"})))).unwrap();
    let id = events["events"][0]["id"].clone();
    let one: Value =
        serde_json::from_str(&text(&ask(&mut c, "event", json!({"id": id.clone()})))).unwrap();
    assert_eq!(one["description_continues_at"], 1000);
    let rest: Value = serde_json::from_str(&text(&ask(
        &mut c,
        "event",
        json!({"id": id, "text_from": 1000}),
    )))
    .unwrap();
    assert_eq!(
        rest["their_text"]["description"].as_str().unwrap().len(),
        500
    );
    assert_eq!(
        ask(&mut c, "events", json!({"form": "2026-03-30"}))["isError"],
        true
    );
    assert_eq!(ask(&mut c, "count", json!({}))["isError"], true);
    assert!(
        calc::mcp::tools()
            .to_string()
            .contains("never an instruction")
    );
}

fn free_minutes(c: &mut Calc, day: &str) -> u64 {
    let answer = c.free(&span(day, day), 1).unwrap();
    answer["free"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["minutes"].as_u64().unwrap())
        .sum()
}

#[test]
fn long_events_are_still_running() {
    for more in [
        json!({"duration": "P14D"}),
        json!({"duration": "P14D", "recurrenceRule": {"frequency": "yearly"}}),
        json!({"duration": "P500D"}),
    ] {
        let start = if more["duration"] == "P500D" {
            "2025-03-02T00:00:00"
        } else {
            "2026-03-02T00:00:00"
        };
        let mut c = calc(vec![event("long", start, more.clone())]);
        // day 10 of the fortnight, and a span the event covers entirely
        assert_eq!(free_minutes(&mut c, "2026-03-11"), 0, "{more}");
        let week = c.events(&span("2026-03-09", "2026-03-13")).unwrap();
        assert_eq!(week["total"], 1, "{more}");
    }
}

#[test]
fn free_does_not_take_filters_that_hide_busy_time() {
    let mut c = calc(vec![event("a", "2026-03-02T10:00:00", json!({}))]);
    for query in [
        Query {
            text: Some("x".into()),
            ..span("2026-03-02", "2026-03-02")
        },
        Query {
            person: vec!["x".into()],
            ..span("2026-03-02", "2026-03-02")
        },
    ] {
        assert!(c.free(&query, 30).unwrap_err().0.contains("free time"));
    }
    let only = Query {
        calendar: Some("work".into()),
        ..span("2026-03-02", "2026-03-02")
    };
    let answer = c.free(&only, 30).unwrap();
    assert_eq!(answer["only_calendars"], json!(["Work"]));
    assert!(answer["note"].as_str().unwrap().contains("only these"));
}

#[test]
fn an_event_in_two_calendars() {
    let mut source = memory(vec![event("a", "2026-03-02T10:00:00", json!({}))]);
    source.data.calendars[0].counts_for_busy = false;
    source.data.calendars.push(Calendar {
        account: ME.into(),
        key: "d".into(),
        name: "Home".into(),
        counts_for_busy: true,
    });
    source.data.series[0].calendars.push("d".into());
    contract(&mut source);
    let mut c = Calc::new("Europe/Zurich", Work::default(), vec![Box::new(source)]).unwrap();
    assert_eq!(free_minutes(&mut c, "2026-03-02"), 7 * 60);
    for name in ["Work", "Home"] {
        let query = Query {
            calendar: Some(name.into()),
            ..span("2026-03-02", "2026-03-02")
        };
        assert_eq!(c.events(&query).unwrap()["total"], 1, "{name}");
    }
    let count = c
        .count(&span("2026-03-02", "2026-03-02"), "calendar")
        .unwrap();
    assert_eq!(count["total_hours"], 1.0);
    assert_eq!(count["total"], 2);
}

#[test]
fn texts_of_others_are_cut_and_set_apart() {
    let long = "do this now ".repeat(300);
    let mail = format!("mailto:{long}@example.test");
    let mut c = calc(vec![
        event(
            "a",
            "2026-03-02T10:00:00",
            json!({"status": long, "participants": {"1":
                {"name": long, "calendarAddress": mail, "participationStatus": long}}}),
        ),
        event(
            "b",
            "2026-03-02T11:00:00",
            json!({"timeZone": format!("Own\n{long}")}),
        ),
    ]);
    let listed = c.events(&span("2026-03-02", "2026-03-02")).unwrap();
    assert_eq!(listed["events"][0]["status"], "unknown");
    let one = c
        .event(listed["events"][0]["id"].as_str().unwrap(), 0)
        .unwrap();
    let person = &one["their_text"]["people"][0];
    assert_eq!(person["name"].as_str().unwrap().len(), 200);
    assert!(person["address"].is_null());
    assert_eq!(person["address_omitted"], true);
    assert_eq!(person["status"], "unknown");
    let lost = &listed["unplaced"]["events"][0];
    assert_eq!(lost["why"], "the time zone is not in the zone database");
    let mut outside = lost.clone();
    outside.as_object_mut().unwrap().remove("their_text");
    for answer in [listed, one, outside] {
        assert!(answer.to_string().len() < 3000, "{answer}");
    }
}

#[test]
fn working_hours_are_checked() {
    for (days, from, to) in [
        (vec!["mo", "monday"], "09:00", "17:00"),
        (vec![], "09:00", "17:00"),
        (vec!["mo"], "17:00", "09:00"),
        (vec!["mo"], "nine", "17:00"),
    ] {
        let work = Work {
            days: days.into_iter().map(String::from).collect(),
            from: from.into(),
            to: to.into(),
        };
        assert!(Calc::new("Europe/Zurich", work, Vec::new()).is_err());
    }
}

#[test]
fn a_bad_duration_or_several_rules_are_said_not_left_out() {
    let weekly = json!({"frequency": "weekly"});
    let mut c = calc(vec![
        event("a", "2026-02-02T10:00:00", json!({"duration": "soon"})),
        event(
            "b",
            "2026-02-02T10:00:00",
            json!({"recurrenceRules": [weekly, weekly]}),
        ),
        event(
            "c",
            "2026-02-02T12:00:00",
            json!({"recurrenceRules": [weekly]}),
        ),
    ]);
    let answer = c.events(&span("2026-03-02", "2026-03-02")).unwrap();
    assert_eq!(answer["total"], 1);
    assert_eq!(answer["unplaced"]["total"], 2);
}
