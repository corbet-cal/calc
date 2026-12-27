//! What a model does with the tools, asked of the real MCP server (`calc mcp`) over a made-up file.

use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const ME: &str = "alex@example.org";

struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    dir: PathBuf,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Mcp {
    fn start(name: &str, events: &[String]) -> Mcp {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("query-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
            events.concat()
        );
        std::fs::write(dir.join("made-up.ics"), file).unwrap();
        std::fs::write(
            dir.join("calc.toml"),
            format!(
                "zone = \"Europe/Zurich\"\n[[source]]\nfile = \"made-up.ics\"\nname = \"Work\"\naddress = \"{ME}\"\n"
            ),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_calc"))
            .args(["--config", "calc.toml", "mcp"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Mcp {
            child,
            input,
            output,
            dir,
        }
    }

    fn send(&mut self, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        writeln!(self.input, "{line}").unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        serde_json::from_str::<Value>(&answer).unwrap()["result"].take()
    }

    /// Whether it failed, and the text of the answer.
    fn call(&mut self, tool: &str, arguments: Value) -> (bool, String) {
        let result = self.send("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (result["isError"] == true, text)
    }

    fn ask(&mut self, tool: &str, arguments: Value) -> Value {
        let (failed, text) = self.call(tool, arguments.clone());
        assert!(!failed, "{tool} {arguments}: {text}");
        serde_json::from_str(&text).unwrap()
    }

    fn refused(&mut self, tool: &str, arguments: Value) -> String {
        let (failed, text) = self.call(tool, arguments.clone());
        assert!(failed, "{tool} {arguments} was answered: {text}");
        text
    }
}

/// An event of one hour; `start` as `20260302T100000`.
fn event(uid: &str, start: &str, more: &[&str]) -> String {
    let more: String = more.iter().map(|line| format!("{line}\r\n")).collect();
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{uid}\r\nDTSTART;TZID=Europe/Zurich:{start}\r\nDURATION:PT1H\r\n{more}END:VEVENT\r\n"
    )
}

fn with(name: &str, address: &str, status: &str) -> String {
    format!("ATTENDEE;CN={name};PARTSTAT={status}:mailto:{address}")
}

/// A meeting with the Langs, a weekly round with one moved occurrence, and one not answered.
fn meetings() -> Vec<String> {
    let organizer = format!("ORGANIZER;CN=Alex:mailto:{ME}");
    let me = with("Alex", ME, "ACCEPTED");
    vec![
        event(
            "langs@example.org",
            "20260302T100000",
            &[
                &organizer,
                &me,
                &with("Mara Lang", "mara@lang.example", "ACCEPTED"),
                &with("Jon Lang", "jon@home.example.org", "TENTATIVE"),
            ],
        ),
        event(
            "round@example.org",
            "20260303T090000",
            &[
                "RRULE:FREQ=WEEKLY;COUNT=4",
                &organizer,
                &me,
                &with("Sam Berg", "sam@firm.example.org", "ACCEPTED"),
            ],
        ),
        event(
            "round@example.org",
            "20260312T150000",
            &[
                "RECURRENCE-ID;TZID=Europe/Zurich:20260310T090000",
                &organizer,
                &me,
                &with("Sam Berg", "sam@firm.example.org", "ACCEPTED"),
            ],
        ),
        event(
            "invite@example.org",
            "20260320T140000",
            &[
                "ORGANIZER;CN=Robin:mailto:robin@notfirm.example",
                &with("Alex", ME, "NEEDS-ACTION"),
            ],
        ),
    ]
}

fn march() -> Value {
    json!({"after": "2026-03-01", "before": "2026-03-31"})
}

fn and(mut a: Value, b: Value) -> Value {
    for (k, v) in b.as_object().unwrap() {
        a[k] = v.clone();
    }
    a
}

fn uids(answer: &Value) -> Vec<&str> {
    answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["uid"].as_str().unwrap())
        .collect()
}

#[test]
fn b_one_person_by_all_their_addresses() {
    let mut calc = Mcp::start("b", &meetings());
    for name in ["person", "with"] {
        let got = calc.ask(
            "events",
            and(
                march(),
                json!({name: ["mara@lang.example", "home.example.org"]}),
            ),
        );
        assert_eq!(uids(&got), ["langs@example.org"]);
    }
    // a domain is not any part of another one
    let got = calc.ask(
        "events",
        and(march(), json!({"person": "firm.example.org"})),
    );
    assert_eq!(got["total"], 4, "{got}");
    let got = calc.ask(
        "count",
        and(
            march(),
            json!({"by": "month", "person": ["mara@lang.example", "@notfirm.example"]}),
        ),
    );
    assert_eq!(got["total_hours"], 2.0, "{got}");
}

#[test]
fn c_who_is_in_it_stands_in_the_list() {
    let mut calc = Mcp::start("c", &meetings());
    let got = calc.ask("events", march());
    let first = &got["events"][0];
    assert_eq!(first["my_status"], "accepted", "{got}");
    assert_eq!(first["people_total"], 3);
    let people = first["their_text"]["people"].as_array().unwrap();
    assert_eq!(people[0]["address"], ME);
    assert_eq!(people[0]["organizer"], true);
    assert!(
        people.iter().any(|p| p["name"] == "Jon Lang"
            && p["status"] == "tentative"
            && p["organizer"] == false)
    );
    let open = calc.ask("events", and(march(), json!({"my_status": "needs-action"})));
    assert_eq!(uids(&open), ["invite@example.org"]);
}

#[test]
fn e_an_event_is_opened_by_what_another_tool_names() {
    let mut calc = Mcp::start("e", &meetings());
    let got = calc.ask("events", march());
    let moved = got["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["start"] == "2026-03-12T15:00+01:00")
        .unwrap();
    assert_eq!(moved["uid"], "round@example.org");
    let recurrence_id = moved["recurrence_id"].as_str().unwrap().to_owned();
    // the fields of `open`, as they stand
    for at in [
        recurrence_id.as_str(),
        "2026-03-10T09:00+01:00",
        "2026-03-10T08:00:00Z",
    ] {
        let one = calc.ask(
            "event",
            json!({"family": "cal", "kind": "event", "uid": "round@example.org", "recurrence_id": at}),
        );
        assert_eq!(one["start"], "2026-03-12T15:00+01:00", "{at}: {one}");
        assert_eq!(one["recurrence_id"], recurrence_id.as_str());
    }
    let series = calc.ask("event", json!({"uid": "round@example.org"}));
    assert_eq!(series["recurring"], true, "{series}");
    let single = calc.ask(
        "event",
        json!({"family": "cal", "kind": "event", "uid": "langs@example.org", "recurrence_id": null}),
    );
    assert_eq!(single["uid"], "langs@example.org");
    assert_eq!(single["people_total"], 3);
}

#[test]
fn i_one_form_of_time() {
    let zone = jiff::tz::TimeZone::get("Europe/Zurich").unwrap();
    let today = jiff::Timestamp::now().to_zoned_datetime(zone).date();
    let at = |days: i64| {
        let day = today.checked_add(jiff::Span::new().days(days)).unwrap();
        format!("{}T120000", day.strftime("%Y%m%d"))
    };
    let mut calc = Mcp::start(
        "i",
        &[
            event("long-ago@example.org", &at(-400), &[]),
            event("lately@example.org", &at(-10), &[]),
            event("soon@example.org", &at(3), &[]),
        ],
    );
    for span in ["30d", "8w", "2m", "1y"] {
        let got = calc.ask("events", json!({"after": span}));
        assert_eq!(uids(&got), ["lately@example.org"], "{span}: {got}");
        assert_eq!(got["zone"], "Europe/Zurich");
    }
    let got = calc.ask("events", json!({"after": "2y", "before": "1m"}));
    assert_eq!(uids(&got), ["long-ago@example.org"], "{got}");
    // what is given out is taken back, and the old names still work
    let got = calc.ask("events", json!({"from": "30d", "to": "0d"}));
    let start = got["events"][0]["start"].as_str().unwrap().to_owned();
    let end = got["events"][0]["end"].as_str().unwrap().to_owned();
    let utc: jiff::Timestamp = start.parse().unwrap();
    for after in [
        start.clone(),
        utc.to_string(),
        format!("{start}[Europe/Zurich]"),
    ] {
        let again = calc.ask("events", json!({"after": after, "before": end}));
        assert_eq!(uids(&again), ["lately@example.org"], "{after}: {again}");
        assert_eq!(again["from"], start.as_str(), "{after}");
        assert_eq!(again["until"], end.as_str());
    }
}

#[test]
fn j_descriptions_and_errors_say_what_to_do() {
    let mut calc = Mcp::start("j", &meetings());
    let tools = calc.send("tools/list", json!({}));
    for tool in tools["tools"].as_array().unwrap() {
        let text = tool["description"].as_str().unwrap();
        assert!(
            text.matches(". ").count() <= 2,
            "more than three sentences: {text}"
        );
    }
    let all = tools.to_string();
    assert!(all.contains("groups by person are addresses"), "{all}");
    for (tool, args, says) in [
        ("event", json!({"id": "x"}), "`uid`"),
        (
            "event",
            json!({"family": "cml", "kind": "message", "id": "1"}),
            "cmlc",
        ),
        ("event", json!({"uid": "nobody@example.org"}), "`calendars`"),
        ("events", json!({"after": "last week"}), "30d"),
        ("events", json!({"since": "30d"}), "after"),
        ("events", json!({"calendar": "Nope"}), "`calendars`"),
        ("free", json!({"person": "sam"}), "`events`"),
    ] {
        let said = calc.refused(tool, args);
        assert!(said.contains(says), "{tool}: {said}");
    }
}

#[test]
fn l_no_list_ends_silently() {
    let mut calc = Mcp::start("l", &meetings());
    let all = calc.ask("events", march());
    assert_eq!(all["total"], 6);
    assert!(all.get("next_offset").is_none());
    for (tool, args, list) in [
        ("events", march(), "events"),
        ("free", march(), "free"),
        ("count", and(march(), json!({"by": "person"})), "groups"),
    ] {
        let part = calc.ask(tool, and(args.clone(), json!({"limit": 2})));
        let total = part["total"].as_u64().unwrap();
        assert!(total > 2, "{part}");
        assert_eq!(part["next_offset"], 2, "{part}");
        let rest = calc.ask(tool, and(args, json!({"offset": total - 1, "limit": 2})));
        assert_eq!(rest[list].as_array().unwrap().len(), 1);
        assert!(rest.get("next_offset").is_none(), "{rest}");
    }
    let none = calc.ask("calendars", json!({"offset": 1}));
    assert_eq!(none["total"], 1);
    assert_eq!(none["calendars"], json!([]));
}

/// Questions 13, 30, 32 and 33: who was in the last meeting with the Langs, what has to be opened,
/// what came after it, and what is still unanswered.
#[test]
fn the_questions_in_a_chain() {
    let mut calc = Mcp::start("chain", &meetings());
    let found = calc.ask(
        "events",
        json!({"after": "2026-01-01", "before": "2026-03-31", "person": ["lang.example"]}),
    );
    let meeting = &found["events"][0];
    let others: Vec<Value> = meeting["their_text"]["people"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["address"] != ME)
        .map(|p| p["address"].clone())
        .collect();
    assert_eq!(others.len(), 2);
    let one = calc.ask("event", json!({"uid": meeting["uid"]}));
    assert_eq!(one["start"], meeting["start"]);
    // whom of them have I not met since
    let since = calc.ask(
        "events",
        json!({"after": meeting["end"], "before": "2026-12-31", "person": others}),
    );
    assert_eq!(since["total"], 0, "{since}");
    let waiting = calc.ask(
        "events",
        json!({"after": meeting["end"], "before": "2026-03-31", "my_status": "needs-action"}),
    );
    assert_eq!(uids(&waiting), ["invite@example.org"]);
}
