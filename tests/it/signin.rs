// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The sign-in in place of a password, against a made-up identity provider and mail server, both
//! one listener on the loopback address. What `cmll` itself guards is tested there.

use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::source::{Data, Source};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
    /// Counts the tokens given: the newest access and refresh token carry this number.
    serial: u32,
    /// The access token the mail server takes; empty when it has ended it.
    accepted: String,
    /// The provider no longer renews.
    ended: bool,
    /// How often the token endpoint was asked.
    asked: u32,
    /// The person the provider names, as `eyJ...` claims of an ID token; none when empty.
    person: &'static str,
    /// How long a token holds, in seconds; an hour when 0.
    lifetime: u32,
    /// The mail server refuses every token.
    refuses: bool,
    /// The mail server no longer lists the configured account.
    unlisted: bool,
    /// How often a token was taken back.
    revoked: u32,
    /// How often a sign-in was started (the device endpoint).
    started: u32,
    /// The person the newest access token was given for, whose calendar the server shows.
    served: &'static str,
    /// Methods whose next request ends the token, in this order: a request that begins with the
    /// first one is refused.
    refuse_at: Vec<&'static str>,
}

/// ID tokens of two made-up people: `{"sub":"a"}` and `{"sub":"b"}`.
const ONE: &str = "x.eyJzdWIiOiJhIn0.x";
const OTHER: &str = "x.eyJzdWIiOiJiIn0.x";

struct Fake {
    url: String,
    state: Arc<Mutex<State>>,
}

fn answer(state: &mut State, base: &str, path: &str, auth: &str, sent: &[u8]) -> (u16, Value) {
    match path {
        "/.well-known/openid-configuration" => (
            200,
            json!({"issuer": base, "device_authorization_endpoint": format!("{base}/device"),
                   "token_endpoint": format!("{base}/token"),
                   "revocation_endpoint": format!("{base}/revoke")}),
        ),
        "/device" => {
            state.started += 1;
            (
                200,
                json!({"device_code": "d", "user_code": "ABCD-EFGH",
                       "verification_uri": format!("{base}/verify"), "expires_in": 60, "interval": 1}),
            )
        }
        "/token" => {
            state.asked += 1;
            if state.ended {
                return (400, json!({"error": "invalid_grant"}));
            }
            state.serial += 1;
            state.accepted = format!("access-{}", state.serial);
            state.served = state.person;
            let mut tokens = json!({"access_token": state.accepted, "token_type": "Bearer",
                "expires_in": if state.lifetime == 0 { 3600 } else { state.lifetime },
                "refresh_token": format!("refresh-{}", state.serial)});
            if !state.person.is_empty() {
                tokens["id_token"] = json!(state.person);
            }
            (200, tokens)
        }
        "/revoke" => {
            state.revoked += 1;
            (200, json!({}))
        }
        _ => {
            let bearer = !state.accepted.is_empty() && auth == format!("Bearer {}", state.accepted);
            if (state.refuses || !bearer) && !auth.starts_with("Basic ") {
                return (401, json!({}));
            }
            if path == "/.well-known/jmap" {
                let session = json!({
                    "capabilities": {"urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:calendars": {}},
                    "accounts": {"a": {"name": if state.unlisted { "another@example.org" } else { "someone@example.org" }, "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {"urn:ietf:params:jmap:calendars": {}}}},
                    "apiUrl": format!("{base}/api/"), "downloadUrl": format!("{base}/dl/"),
                    "uploadUrl": format!("{base}/up/"), "state": "s"});
                return (200, session);
            }
            let mut calls = serde_json::from_slice::<Value>(sent).unwrap();
            let first = calls["methodCalls"][0][0].as_str();
            if first.is_some() && first == state.refuse_at.first().copied() {
                state.refuse_at.remove(0);
                state.accepted.clear();
                return (401, json!({}));
            }
            // one calendar with one event, both named after the person; `state` says "s" for all
            let who = match state.served {
                ONE => "a",
                OTHER => "b",
                _ => "nobody",
            };
            let answers: Vec<Value> = calls["methodCalls"]
                .take()
                .as_array()
                .unwrap()
                .iter()
                .map(|call| {
                    let name = call[0].as_str().unwrap();
                    // asked for the state alone, a `get` names no ids and is given nothing
                    let none = call[1]["ids"].as_array().is_some_and(Vec::is_empty);
                    let (mut list, mut ids) = (json!([]), json!([]));
                    match name {
                        "Calendar/get" if !none => {
                            list = json!([{"id": "c", "name": format!("Calendar of {who}")}]);
                        }
                        // asked for what follows the only event, there is nothing
                        "CalendarEvent/query" if call[1]["anchor"].is_null() => ids = json!(["e"]),
                        "CalendarEvent/get" if !none => {
                            list = json!([{"id": "e", "uid": "e", "calendarIds": {"c": true},
                                "title": format!("Meeting of {who}"), "start": "2026-03-03T10:00:00",
                                "timeZone": "Etc/UTC", "duration": "PT1H"}]);
                        }
                        _ => {}
                    }
                    let total = ids.as_array().unwrap().len();
                    json!([name, {"accountId": "a", "state": "s", "queryState": "s", "oldState": "s",
                        "newState": "s", "list": list, "ids": ids, "notFound": [], "created": [],
                        "updated": [], "destroyed": [], "position": 0, "total": total,
                        "hasMoreChanges": false, "canCalculateChanges": false}, call[2]])
                })
                .collect();
            (
                200,
                json!({"methodResponses": answers, "sessionState": "s"}),
            )
        }
    }
}

impl Fake {
    fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let (shared, base) = (state.clone(), url.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut read = BufReader::new(&stream);
                let (mut path, mut auth, mut length) = (String::new(), String::new(), 0);
                loop {
                    let mut line = String::new();
                    if read.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if path.is_empty() {
                        path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    } else if let Some((name, value)) = line.split_once(':') {
                        match name.to_ascii_lowercase().as_str() {
                            "authorization" => auth = value.trim().to_owned(),
                            "content-length" => length = value.trim().parse().unwrap(),
                            _ => {}
                        }
                    }
                }
                let mut sent = vec![0; length];
                let _ = read.read_exact(&mut sent);
                let (status, body) =
                    answer(&mut shared.lock().unwrap(), &base, &path, &auth, &sent);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Fake { url, state }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

/// A folder of test data, gone at the end unless the test failed.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// The head of the configuration and its one source.
fn configure(dir: &Path, url: &str, how: &str) {
    let config = format!(
        "zone = \"UTC\"\n[[source]]\nurl = \"{url}\"\naccounts = [\"someone@example.org\"]\n{how}\n"
    );
    std::fs::write(dir.join("calc.toml"), config).unwrap();
}

fn provider(url: &str) -> String {
    format!("issuer = \"{url}\"\nclient = \"a-client\"\nsession = \"state/session.json\"")
}

fn calc(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_calc"));
    command.arg("--config").arg(dir.join("calc.toml"));
    command
}

fn run(dir: &Path, command: &str) -> (bool, String) {
    let out = calc(dir).arg(command).output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(said).unwrap())
}

struct Mcp(Child, ChildStdin, BufReader<ChildStdout>);

impl Mcp {
    fn start(dir: &Path) -> Mcp {
        let mut child = calc(dir)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        Mcp(child, stdin, BufReader::new(stdout))
    }

    /// Whether the question failed, and what was said.
    fn ask(&mut self, tool: &str) -> (bool, String) {
        let arguments = match tool {
            "events" => json!({"from": "2026-03-02", "to": "2026-03-08"}),
            _ => json!({}),
        };
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": arguments}});
        writeln!(self.1, "{call}").unwrap();
        let mut line = String::new();
        self.2.read_line(&mut line).unwrap();
        let result = serde_json::from_str::<Value>(&line).unwrap()["result"].take();
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (result["isError"] == true, text)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_person_signs_in_and_a_running_server_keeps_up() {
    let fake = Fake::start();
    let dir = Dir::new("signin");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    let mut server = Mcp::start(&dir.0);

    for tool in ["calendars", "events"] {
        let (failed, said) = server.ask(tool);
        assert!(
            failed && said.contains("run `calc sign-in --server http://"),
            "{said}"
        );
    }
    assert_eq!(fake.state().asked, 0, "nothing starts a sign-in by itself");
    assert_eq!(
        fake.state().started,
        0,
        "nothing starts a sign-in by itself"
    );

    let (ok, said) = run(&dir.0, "sign-in");
    assert!(
        ok && said.contains("ABCD-EFGH") && said.contains("/verify"),
        "{said}"
    );
    let (ok, said) = run(&dir.0, "calendars");
    assert!(ok, "{said}");

    // Two questions, the second served from what the first read.
    for tool in ["calendars", "events"] {
        assert!(!server.ask(tool).0);
        // The token ends while the server runs: renewed once, and the question answered.
        let before = fake.state().asked;
        fake.state().accepted.clear();
        let (failed, said) = server.ask(tool);
        assert!(!failed, "{said}");
        assert_eq!(fake.state().asked, before + 1, "{tool}");
    }

    // The sign-in itself ends.
    fake.state().accepted.clear();
    fake.state().ended = true;
    let (failed, said) = server.ask("events");
    assert!(
        failed && said.contains("run `calc sign-in --server http://"),
        "{said}"
    );
    assert!(
        !said.contains("refresh-") && !said.contains("access-"),
        "{said}"
    );

    // A new one is taken up by the same server; `sign-out` stops it at once.
    fake.state().ended = false;
    assert!(run(&dir.0, "sign-in").0);
    assert!(!server.ask("events").0);
    assert!(!server.ask("calendars").0);
    assert!(run(&dir.0, "sign-out").0);
    for tool in ["calendars", "events"] {
        let (failed, said) = server.ask(tool);
        assert!(
            failed && said.contains("run `calc sign-in --server http://"),
            "{said}"
        );
    }
    // the two `sign-in` commands above, and nothing the server did
    assert_eq!(fake.state().started, 2);
}

#[test]
fn a_session_serves_only_its_own_server_and_passwords_stay() {
    let (fake, other) = (Fake::start(), Fake::start());
    let dir = Dir::new("signin-server");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    configure(&dir.0, &other.url, &provider(&fake.url));
    let (ok, said) = run(&dir.0, "calendars");
    assert!(!ok && said.contains("another server"), "{said}");

    std::fs::write(dir.0.join("password"), "pw\n").unwrap();
    let password = "user = \"someone@example.org\"\npassword = \"file:password\"";
    configure(&dir.0, &other.url, password);
    let (ok, said) = run(&dir.0, "calendars");
    assert!(ok, "{said}");
    configure(
        &dir.0,
        &other.url,
        &format!("{password}\n{}", provider(&fake.url)),
    );
    let (ok, said) = run(&dir.0, "calendars");
    assert!(!ok && said.contains("not both"), "{said}");
}

/// A signed-in MCP server that has answered once, so that it holds what it read.
fn holding(name: &str) -> (Fake, Dir, Mcp) {
    let fake = Fake::start();
    fake.state().person = ONE;
    let dir = Dir::new(name);
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let mut server = Mcp::start(&dir.0);
    let (failed, said) = server.ask("events");
    assert!(!failed && said.contains("Meeting of a"), "{said}");
    (fake, dir, server)
}

/// The answer is an error, not what was read before.
fn refused(server: &mut Mcp) -> String {
    let (failed, said) = server.ask("events");
    assert!(failed && !said.contains("read before"), "{said}");
    assert!(!said.contains(" of a"), "{said}");
    said
}

#[test]
fn nothing_held_is_answered_once_another_person_has_signed_in() {
    // the provider renews, but for someone else
    let (fake, _dir, mut server) = holding("other-renewal");
    fake.state().person = OTHER;
    fake.state().accepted.clear();
    let said = refused(&mut server);
    assert!(said.contains("another person"), "{said}");

    // someone else signs in at this machine
    let (fake, dir, mut server) = holding("other-sign-in");
    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    refused(&mut server);
    refused(&mut server);
}

#[test]
fn nothing_held_is_answered_when_the_server_refuses_the_person() {
    let (fake, _dir, mut server) = holding("still-refused");
    fake.state().refuses = true;
    refused(&mut server);

    let (fake, _dir, mut server) = holding("unlisted");
    fake.state().unlisted = true;
    refused(&mut server);
}

#[test]
fn a_refused_token_is_renewed_once_and_an_ended_sign_in_forgotten() {
    let (fake, dir, mut server) = holding("renewed-once");
    // tokens this short are renewed for every use; a refusal adds one renewal, not two
    fake.state().lifetime = 30;
    fake.state().accepted.clear();
    assert!(!server.ask("events").0);
    fake.state().refuses = true;
    let before = fake.state().asked;
    refused(&mut server);
    assert_eq!(fake.state().asked, before + 2);

    // The sign-in ends at the renewal after a refusal; then another person signs in.
    fake.state().refuses = false;
    fake.state().lifetime = 0;
    assert!(!server.ask("events").0);
    fake.state().accepted.clear();
    fake.state().ended = true;
    refused(&mut server);
    fake.state().ended = false;
    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    shows(&mut server, "b", "a");
}

/// Each tool answers with this person's calendar and no other.
fn shows(server: &mut Mcp, who: &str, not: &str) {
    for (tool, what) in [("events", "Meeting"), ("calendars", "Calendar")] {
        let (failed, said) = server.ask(tool);
        assert!(
            !failed && said.contains(&format!("{what} of {who}")),
            "{said}"
        );
        assert!(!said.contains(&format!(" of {not}")), "{said}");
    }
}

#[test]
fn after_sign_out_the_next_person_gets_their_own_calendar() {
    let (fake, dir, mut server) = holding("next-person");
    assert!(run(&dir.0, "sign-out").0);
    refused(&mut server);
    let (failed, said) = server.ask("calendars");
    assert!(failed && !said.contains(" of a"), "{said}");

    // the other person's server states the same `state`, so only forgetting tells them apart
    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    shows(&mut server, "b", "a");
}

#[test]
fn a_later_source_is_asked_when_an_earlier_one_fails() {
    let fake = Fake::start();
    fake.state().person = ONE;
    let dir = Dir::new("later-source");
    let file = dir.0.join("own.ics");
    let own = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:own\r\nSUMMARY:From the file\r\nDTSTART:20260304T100000Z\r\nDTEND:20260304T110000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    std::fs::write(&file, own).unwrap();
    let config = format!(
        "zone = \"UTC\"\n[[source]]\nfile = \"own.ics\"\nname = \"own\"\n[[source]]\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\n{}\n",
        fake.url,
        provider(&fake.url)
    );
    std::fs::write(dir.0.join("calc.toml"), config).unwrap();
    assert!(run(&dir.0, "sign-in").0);
    let mut server = Mcp::start(&dir.0);
    let (failed, said) = server.ask("events");
    assert!(
        !failed && said.contains("Meeting of a") && said.contains("From the file"),
        "{said}"
    );
    std::fs::remove_file(&file).unwrap();
    assert!(run(&dir.0, "sign-out").0);
    let said = refused(&mut server);
    assert!(
        said.contains("run `calc sign-in --server http://"),
        "{said}"
    );
    assert!(!said.contains("From the file"), "{said}");

    fake.state().person = OTHER;
    assert!(run(&dir.0, "sign-in").0);
    let (failed, said) = server.ask("events");
    assert!(failed && !said.contains(" of a"), "{said}");
    std::fs::write(&file, own).unwrap();
    shows(&mut server, "b", "a");
}

#[test]
fn a_failing_password_source_does_not_hide_a_sign_out() {
    let fake = Fake::start();
    let dir = Dir::new("password-first");
    // one whose password cannot be had, one whose server cannot be reached
    for password in [
        format!("url = \"{}\"\npassword = \"file:absent\"", fake.url),
        "url = \"http://127.0.0.1:1\"\npassword = \"file:password\"".to_owned(),
    ] {
        std::fs::write(dir.0.join("password"), "pw\n").unwrap();
        let config = format!(
            "zone = \"UTC\"\n[[source]]\n{password}\nuser = \"someone@example.org\"\naccounts = [\"someone@example.org\"]\n[[source]]\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\n{}\n",
            fake.url,
            provider(&fake.url)
        );
        std::fs::write(dir.0.join("calc.toml"), config).unwrap();
        let (ok, said) = run(&dir.0, "calendars");
        assert!(!ok && said.contains("run `calc sign-in --server"), "{said}");
        let mut server = Mcp::start(&dir.0);
        let said = refused(&mut server);
        assert!(said.contains("run `calc sign-in --server"), "{said}");
    }
}

/// The command the advice names.
#[cfg(unix)]
fn advised(said: &str) -> &str {
    let after = said.split("run `").nth(1).expect(said);
    after.split('`').next().unwrap()
}

#[cfg(unix)]
#[test]
fn the_advice_leads_to_the_configuration_in_use() {
    let fake = Fake::start();
    let dir = Dir::new("advice");
    for (folder, shell) in [
        ("it's a $HOME; folder", "sh"),
        ("two\nlines\x1b '\\", "bash"),
    ] {
        let folder = dir.0.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        configure(&folder, &fake.url, &provider(&fake.url));
        // named relative to the folder the program runs in, followed from another
        let out = Command::new(env!("CARGO_BIN_EXE_calc"))
            .args(["--config", "calc.toml", "calendars"])
            .current_dir(&folder)
            .output()
            .unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        let command = advised(&said);
        assert!(!command.contains(char::is_control), "{command:?}");
        let binary = format!("'{}'", env!("CARGO_BIN_EXE_calc"));
        let out = Command::new(shell)
            .arg("-c")
            .arg(command.replacen("calc", &binary, 1))
            .current_dir(&dir.0)
            .output()
            .unwrap();
        assert!(out.status.success(), "{command}: {out:?}");
        assert!(folder.join("state/session.json").exists(), "{command}");
    }
}

#[test]
fn one_question_renews_once_however_often_it_is_refused() {
    let fake = Fake::start();
    let dir = Dir::new("one-renewal");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let mut server = Mcp::start(&dir.0);
    // refused while asking for the state, and again while reading
    fake.state().refuse_at = vec!["Calendar/get", "CalendarEvent/query"];
    let before = fake.state().asked;
    let (failed, said) = server.ask("events");
    assert!(fake.state().refuse_at.is_empty(), "both were refused");
    assert_eq!(fake.state().asked, before + 1);
    assert!(failed, "{said}");
}

/// A source that counts how often it is asked.
struct Counted {
    asked: std::rc::Rc<std::cell::Cell<u32>>,
    fails: bool,
    signs_in: bool,
}

impl Source for Counted {
    fn state(&mut self) -> calc::Result<String> {
        self.asked.set(self.asked.get() + 1);
        if self.fails {
            return calc::error("down");
        }
        Ok("s".into())
    }

    fn read(&mut self) -> calc::Result<Data> {
        Ok(Data::default())
    }

    fn signs_in(&self) -> bool {
        self.signs_in
    }
}

#[test]
fn only_a_sign_in_has_the_later_sources_asked_after_a_failure() {
    for (signs_in, times) in [(false, 0), (true, 1)] {
        let asked = std::rc::Rc::default();
        let first = Counted {
            asked: Default::default(),
            fails: true,
            signs_in: false,
        };
        let later = Counted {
            asked: std::rc::Rc::clone(&asked),
            fails: false,
            signs_in,
        };
        let sources: Vec<Box<dyn Source>> = vec![Box::new(first), Box::new(later)];
        let mut calc = Calc::new("UTC", Work::default(), sources).unwrap();
        assert!(calc.calendars(&Query::default()).is_err());
        assert_eq!(asked.get(), times, "signs in: {signs_in}");
    }
}

#[test]
fn passwords_alone_fail_at_the_start() {
    let dir = Dir::new("password-start");
    configure(
        &dir.0,
        "http://127.0.0.1:1",
        "user = \"someone@example.org\"\npassword = \"file:absent\"",
    );
    let out = calc(&dir.0)
        .arg("mcp")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
}

#[test]
fn a_second_source_on_one_server_uses_its_own_sign_in() {
    let fake = Fake::start();
    let dir = Dir::new("two-sources");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let second = format!(
        "[[source]]\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\nissuer = \"{}\"\nclient = \"a-client\"\nsession = \"second/session.json\"",
        fake.url, fake.url
    );
    configure(
        &dir.0,
        &fake.url,
        &format!("{}\n{second}", provider(&fake.url)),
    );
    let (ok, said) = run(&dir.0, "calendars");
    assert!(!ok && said.contains("--source 2`"), "{said}");
    // the advice, followed, leads to that source and no other
    let out = calc(&dir.0)
        .args(["sign-in", "--server", &fake.url, "--source", "2"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(dir.0.join("second/session.json").exists());
    let (ok, said) = run(&dir.0, "calendars");
    assert!(ok, "{said}");
}

#[test]
fn two_sources_of_one_session_renew_once_in_a_question() {
    let fake = Fake::start();
    let dir = Dir::new("one-session");
    let second = format!(
        "[[source]]\nurl = \"{}\"\naccounts = [\"someone@example.org\"]\n{}",
        fake.url,
        provider(&fake.url)
    );
    configure(
        &dir.0,
        &fake.url,
        &format!("{}\n{second}", provider(&fake.url)),
    );
    assert!(run(&dir.0, "sign-in").0);
    let mut server = Mcp::start(&dir.0);
    assert!(!server.ask("events").0);

    // once ended, the token is renewed by the first source and taken over by the second
    for refuses in [false, true, true] {
        fake.state().refuses = refuses;
        fake.state().accepted.clear();
        let before = fake.state().asked;
        let (failed, said) = server.ask("events");
        assert_eq!(failed, refuses, "{said}");
        assert_eq!(fake.state().asked, before + 1);
    }
}

#[test]
fn the_advice_to_sign_in_wins_and_names_every_source() {
    let fake = Fake::start();
    let dir = Dir::new("advice-wins");
    let source = |account: &str, session: &str| {
        format!(
            "[[source]]\nurl = \"{}\"\naccounts = [\"{account}\"]\nissuer = \"{}\"\nclient = \"a-client\"\nsession = \"{session}\"\n",
            fake.url, fake.url
        )
    };
    let write = |sources: [String; 3]| {
        let config = format!("zone = \"UTC\"\n{}", sources.concat());
        std::fs::write(dir.0.join("calc.toml"), config).unwrap();
    };
    let someone = "someone@example.org";
    write([
        source(someone, "state/one.json"),
        source(someone, "state/two.json"),
        source("nobody@example.org", "state/three.json"),
    ]);
    let out = calc(&dir.0)
        .args(["sign-in", "--server", &fake.url, "--source", "3"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let (ok, said) = run(&dir.0, "calendars");
    assert!(
        !ok && said.contains("--source 1`") && said.contains("--source 2`"),
        "{said}"
    );
    assert!(!said.contains("--source 3"), "{said}");
}

#[cfg(unix)]
#[test]
fn a_shell_takes_the_advice_apart_into_the_words_meant() {
    let dir = Dir::new("advice words");
    let url = "http://[::1]:1/it's [a] server; $HOME";
    configure(&dir.0, url, &provider("http://127.0.0.1:1"));
    let (ok, said) = run(&dir.0, "calendars");
    assert!(!ok, "{said}");
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("printf '%s\\n' {}", advised(&said)))
        .output()
        .unwrap();
    assert!(out.status.success(), "{said}: {out:?}");
    let config = dir.0.join("calc.toml");
    let words = ["calc", "sign-in", "--server", url, "--config"];
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{}\n{}\n", words.join("\n"), config.display())
    );
}

#[test]
fn sign_out_leaves_the_session_of_another_client() {
    let fake = Fake::start();
    let dir = Dir::new("not-mine");
    configure(&dir.0, &fake.url, &provider(&fake.url));
    assert!(run(&dir.0, "sign-in").0);
    let other = provider(&fake.url).replace("a-client", "another-client");
    configure(&dir.0, &fake.url, &other);
    let (ok, said) = run(&dir.0, "sign-out");
    assert!(!ok && said.contains("left as it is"), "{said}");
    assert!(dir.0.join("state/session.json").exists());
    assert_eq!(fake.state().revoked, 0);
}
