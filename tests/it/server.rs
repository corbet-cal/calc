//! Against a throwaway Stalwart server with made-up events: loopback only, its own data folder, removed
//! afterwards. Needs `CALC_TEST_STALWART` (server) and `CALC_TEST_STALWART_CLI` (sets it up); without them
//! the tests say that they are skipped. `CALC_TEST_MEASURE=N` also measures with N events.

use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::jmap::Jmap;
use calc::source::{Source, contract};
use cmll::{AccountId, Client, Login, Secret, Set};
use serde_json::{Value, json};
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ADMIN_PASSWORD: &str = "throwaway-admin-pw";
pub(crate) const PASSWORD: &str = "account-pw-0123456";
pub(crate) const OWNER: &str = "one@example.test";

pub(crate) struct Server {
    child: Child,
    dir: PathBuf,
    pub(crate) url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for(child: &mut Child, port: u16, log: &Path) {
    let end = Instant::now() + Duration::from_secs(90);
    while Instant::now() < end && child.try_wait().unwrap().is_none() {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "the server did not come up: {}",
        std::fs::read_to_string(log).unwrap_or_default()
    );
}

impl Server {
    pub(crate) fn start() -> Option<Server> {
        let get = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_file())
        };
        let Some((stalwart, cli)) = get("CALC_TEST_STALWART").zip(get("CALC_TEST_STALWART_CLI"))
        else {
            // written to the stream itself, so that the test harness does not swallow the line
            let _ = writeln!(
                std::io::stderr(),
                "skipped: set CALC_TEST_STALWART and CALC_TEST_STALWART_CLI to run the server test"
            );
            return None;
        };
        let (setup, port) = (free_port(), free_port());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("stalwart-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (log, config) = (dir.join("server.log"), dir.join("config.json"));
        std::fs::write(
            &config,
            json!({"@type": "Sqlite", "path": dir.join("db.sqlite")}).to_string(),
        )
        .unwrap();
        let env = |command: &mut Command| {
            command
                .env("HOME", &dir)
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .env("XDG_CONFIG_HOME", dir.join("config"));
        };
        let url = format!("http://127.0.0.1:{port}");
        let spawn = |extra: &[(&str, String)]| {
            let out = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .unwrap();
            let mut command = Command::new(&stalwart);
            command
                .arg(format!("--config={}", config.display()))
                .env("STALWART_RECOVERY_ADMIN", format!("admin:{ADMIN_PASSWORD}"))
                .stdin(Stdio::null())
                .stdout(out.try_clone().unwrap())
                .stderr(out);
            env(&mut command);
            command.envs(extra.iter().map(|(k, v)| (k, v)));
            command.spawn().unwrap()
        };
        // the guard is made at once, so that a failure ends the child and removes the folder
        let mut server = Server {
            child: spawn(&[
                ("STALWART_RECOVERY_MODE", "true".into()),
                ("STALWART_RECOVERY_MODE_PORT", setup.to_string()),
            ]),
            dir: dir.clone(),
            url: url.clone(),
        };
        wait_for(&mut server.child, setup, &log);
        let object = |object: &str, key: &str, value: Value| {
            json!({"@type": "create", "object": object, "value": {key: value}}).to_string() + "\n"
        };
        let plan = object("Domain", "dom", json!({"name": "example.test"}))
            + &object(
                "NetworkListener",
                "h",
                json!({"name": "http", "protocol": "http",
                      "bind": {format!("127.0.0.1:{port}"): true}, "implicitTls": false}),
            )
            + &object(
                "Account",
                "one",
                json!({"@type": "User", "name": "one", "domainId": "#dom",
                      "credentials": {"0": {"@type": "Password", "secret": PASSWORD}}}),
            )
            + &object(
                "Account",
                "two",
                json!({"@type": "User", "name": "two", "domainId": "#dom",
                      "credentials": {"0": {"@type": "Password", "secret": PASSWORD}}}),
            );
        std::fs::write(dir.join("plan.ndjson"), plan).unwrap();
        let mut command = Command::new(cli);
        command
            .args(["apply", "--file"])
            .arg(dir.join("plan.ndjson"))
            .env("STALWART_URL", format!("http://127.0.0.1:{setup}"))
            .env("STALWART_USER", "admin")
            .env("STALWART_PASSWORD", ADMIN_PASSWORD);
        env(&mut command);
        let out = command.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        server.child.kill().unwrap();
        server.child.wait().unwrap();
        server.child = spawn(&[("STALWART_PUBLIC_URL", url)]);
        wait_for(&mut server.child, port, &log);
        Some(server)
    }

    fn account(&self, user: &str) -> (Client, AccountId) {
        let login = Login::basic(&self.url, user, Secret::new(PASSWORD));
        let client = Client::connect(&login).unwrap();
        let id = client.account(user).unwrap();
        (client, id)
    }

    fn fill(&self, events: Vec<Value>) {
        self.fill_of(OWNER, events);
    }

    fn fill_of(&self, user: &str, events: Vec<Value>) {
        let (client, id) = self.account(user);
        let calendar = client
            .ids(&id, "Calendar", Value::Null, Value::Null)
            .unwrap()[0]
            .clone();
        for (n, chunk) in events.chunks(500).enumerate() {
            let mut change = Set::default();
            for (i, event) in chunk.iter().enumerate() {
                let mut event = event.clone();
                event["@type"] = json!("Event");
                event["calendarIds"] = json!({calendar.clone(): true});
                change.create.insert(format!("e{n}-{i}"), event);
            }
            let answer = client.set(&id, "CalendarEvent", change).unwrap();
            assert!(
                answer.complete(),
                "{:?}",
                answer.not_created.values().next().map(|r| r.value.clone())
            );
        }
    }

    fn state(&self) -> String {
        let (client, id) = self.account(OWNER);
        client
            .get(&id, "CalendarEvent", &[], &["id"])
            .unwrap()
            .state
    }

    fn configure(&self) {
        std::fs::write(self.dir.join("password"), PASSWORD).unwrap();
        let config = format!(
            "zone = \"Europe/Zurich\"\n[[source]]\nurl = \"{}\"\nuser = \"{OWNER}\"\npassword = \"file:password\"\naccounts = [\"{OWNER}\"]\n",
            self.url
        );
        std::fs::write(self.dir.join("calc.toml"), config).unwrap();
    }

    fn calc(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_calc"))
            .args(["--config", "calc.toml"])
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn mcp(&self, calls: &[(&str, Value)]) -> Vec<(Duration, Value)> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_calc"))
            .args(["--config", "calc.toml", "mcp"])
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        let answers = calls
            .iter()
            .map(|(name, args)| {
                let began = Instant::now();
                let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
                writeln!(input, "{line}").unwrap();
                let mut answer = String::new();
                std::io::BufRead::read_line(&mut output, &mut answer).unwrap();
                let answer: Value = serde_json::from_str(&answer).unwrap();
                assert_eq!(answer["result"]["isError"], false, "{answer}");
                (began.elapsed(), serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap())
            })
            .collect();
        drop(input);
        child.wait().unwrap();
        answers
    }
}

fn event(uid: &str, start: &str, more: Value) -> Value {
    let mut event = json!({"uid": uid, "title": uid, "start": start, "timeZone": "Europe/Zurich", "duration": "PT1H"});
    for (k, v) in more.as_object().unwrap() {
        event[k] = v.clone();
    }
    event
}

#[test]
fn a_declined_occurrence_of_another_account_leaves_the_hour_taken() {
    let Some(server) = Server::start() else {
        return;
    };
    let two = "two@example.test";
    server.fill(vec![event(
        "both@example.test",
        "2026-03-02T10:00:00",
        json!({"recurrenceRule": {"frequency": "weekly", "count": 3}}),
    )]);
    server.fill_of(two, vec![event(
        "both@example.test",
        "2026-03-09T10:00:00",
        json!({"recurrenceId": "2026-03-09T10:00:00", "recurrenceIdTimeZone": "Europe/Zurich",
               "participants": {"t": {"@type": "Participant", "calendarAddress": format!("mailto:{two}"),
                                      "participationStatus": "declined", "roles": {"attendee": true}}},
               "organizerCalendarAddress": format!("mailto:{OWNER}")}),
    )]);
    let source = |user: &str| -> Box<dyn Source> {
        Box::new(Jmap::connect(&server.url, user, PASSWORD.into(), &[user.into()]).unwrap())
    };
    let sources = vec![source(two), source(OWNER)];
    let mut calc = Calc::new("Europe/Zurich", Work::default(), sources).unwrap();
    let query = Query {
        after: Some("2026-03-09".into()),
        before: Some("2026-03-09".into()),
        ..Query::default()
    };
    let got = calc.events(&query).unwrap();
    println!("{got}");
    assert_eq!(got["total"], 2, "{got}");
    let free = calc.free(&query, 30).unwrap();
    assert_eq!(free["free"][0]["end"], "2026-03-09T10:00+01:00", "{free}");
}

#[test]
fn a_server_is_read_and_nothing_changes() {
    let Some(server) = Server::start() else {
        return;
    };
    server.fill(vec![
        event("standup@example.test", "2026-03-23T09:00:00", json!({"title": "Standup",
              "recurrenceRule": {"frequency": "daily", "count": 10}, "recurrenceOverrides": {
              "2026-03-25T09:00:00": {"excluded": true},
              "2026-03-30T09:00:00": {"start": "2026-03-30T11:00:00", "title": "Standup, later"},
              "2026-03-31T09:00:00": {"status": "cancelled"}}})),
        // 13,000 occurrences back: the server's own expansion leaves such a series out
        event("old@example.test", "1990-01-01T07:00:00", json!({"title": "Walk", "recurrenceRule": {"frequency": "daily"}})),
        event("review@example.test", "2026-03-30T14:00:00", json!({"title": "Review", "description": "Numbers of the month.",
              "participants": {"g": {"@type": "Participant", "name": "Bo Berg", "calendarAddress": "mailto:bo@example.net",
                                     "participationStatus": "accepted", "roles": {"attendee": true}}},
              "organizerCalendarAddress": format!("mailto:{OWNER}")})),
        event("holiday@example.test", "2026-04-02T00:00:00", json!({"title": "Holiday", "duration": "P2D", "showWithoutTime": true, "timeZone": null})),
    ]);
    server.configure();
    let before = server.state();

    let mut jmap = Jmap::connect(&server.url, OWNER, PASSWORD.into(), &[OWNER.into()]).unwrap();
    contract(&mut jmap);

    let week = ["--from", "2026-03-27", "--to", "2026-04-02"];
    let run = |command: &[&str]| {
        let args: Vec<&str> = command.iter().chain(&week).copied().collect();
        let out = server.calc(&args);
        println!("$ calc {}\n{out}", args.join(" "));
        out
    };
    println!("$ calc calendars\n{}", server.calc(&["calendars"]));
    let events: Value = serde_json::from_str(&run(&["--json", "events", "--limit", "50"])).unwrap();
    let starts: Vec<(&str, &str)> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["their_text"]["title"]
                .as_str()
                .unwrap()
                .starts_with("Standup")
        })
        .map(|e| (e["start"].as_str().unwrap(), e["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        starts,
        [
            ("2026-03-27T09:00+01:00", "confirmed"),
            ("2026-03-28T09:00+01:00", "confirmed"),
            ("2026-03-29T09:00+02:00", "confirmed"),
            ("2026-03-30T11:00+02:00", "confirmed"),
            ("2026-03-31T09:00+02:00", "cancelled"),
            ("2026-04-01T09:00+02:00", "confirmed")
        ]
    );
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["their_text"]["title"] == "Walk")
            .count(),
        7
    );
    assert!(events.get("unplaced").is_none());
    let review = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["their_text"]["title"] == "Review")
        .unwrap();
    server
        .calc(&["event", review["id"].as_str().unwrap()])
        .lines()
        .for_each(|l| println!("{l}"));
    run(&["free", "--minutes", "60"]);
    run(&["count", "--by", "calendar"]);

    let answers = server.mcp(&[
        ("events", json!({"from": "2026-03-30", "to": "2026-03-30"})),
        (
            "count",
            json!({"by": "month", "from": "2026-03-01", "to": "2026-04-30"}),
        ),
    ]);
    assert_eq!(answers[0].1["total"], 3);
    println!("mcp count: {}", answers[1].1);
    assert_eq!(server.state(), before, "reading changed the state");
}

#[test]
fn measure() {
    let Some(n) = std::env::var("CALC_TEST_MEASURE")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
    else {
        let _ = writeln!(
            std::io::stderr(),
            "skipped: set CALC_TEST_MEASURE to a number of events"
        );
        return;
    };
    let Some(server) = Server::start() else {
        return;
    };
    let began = Instant::now();
    // nine in ten single over five years, one in ten weekly
    server.fill(
        (0..n)
            .map(|i| {
                let day = jiff::civil::date(2022, 1, 1)
                    .checked_add(jiff::Span::new().days((i * 7919 % 1826) as i64))
                    .unwrap();
                let more = if i % 10 == 0 {
                    json!({"recurrenceRule": {"frequency": "weekly", "count": 20}})
                } else {
                    json!({})
                };
                event(
                    &format!("m{i}@example.test"),
                    &format!("{day}T{:02}:00:00", 7 + i % 12),
                    more,
                )
            })
            .collect(),
    );
    println!("filled {n} events in {:?}", began.elapsed());
    server.configure();
    let before = server.state();
    let began = Instant::now();
    server.calc(&[
        "--json",
        "events",
        "--from",
        "2026-03-02",
        "--to",
        "2026-03-08",
    ]);
    println!(
        "command line, one week of events (reads everything): {:?}",
        began.elapsed()
    );
    let week = json!({"from": "2026-03-02", "to": "2026-03-08"});
    let calls = [
        ("events", week.clone()),
        ("events", week.clone()),
        ("free", week),
        (
            "count",
            json!({"by": "month", "from": "2022-01-01", "to": "2026-12-31"}),
        ),
    ];
    for ((name, _), (time, answer)) in calls.iter().zip(server.mcp(&calls)) {
        println!(
            "mcp {name}: {time:?}, total {}",
            answer["total"]
                .as_u64()
                .map_or(answer["total_hours"].to_string(), |t| t.to_string())
        );
    }
    assert_eq!(server.state(), before);
}
