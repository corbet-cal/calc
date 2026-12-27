//! The principle, by trial: take a made-up calendar, damage its file in one place, and ask for free times.
//! Every time that was taken and is now given as free must come with `certain: false` (or no answer).
//!
//! `CALC_DAMAGE_CASES=N` runs N cases instead of the usual number; the seed is fixed.
//!
//! Files end their lines with CRLF, LF or CR. The damage: a cut, a line removed, a byte changed, put in
//! or taken out.
//!
//! Left out, as no reader can tell them from a file that was written so:
//! - a removed line that leaves a valid event which says less: `DTEND`, `DURATION`, `RRULE`, `RDATE`; the
//!   same when such a line becomes part of the text before it, its line end gone;
//! - a byte changed, put in or taken out that leaves a valid value in a time, length or rule (a digit for
//!   a digit, the unit of a length, a weekday for another, a `;` at the end of a rule, a `Z` gone);
//! - a space or tab at the start of a line: the line then continues the one before.

use calc::answer::{Calc, Query};
use calc::config::Work;
use calc::file::IcsFile;
use std::path::{Path, PathBuf};

const CASES: u64 = 4_000;

/// xorshift64*
struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }
    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.roll(all.len())]
    }
}

fn event(dice: &mut Dice, n: usize, out: &mut Vec<String>) {
    let uid = ["alpha", "bravo", "charlie", "delta", "echo"][n];
    let day = 2 + dice.roll(12);
    let hour = 7 + dice.roll(10);
    let zone = dice.of(&[
        "",
        "Z",
        ";TZID=Europe/Zurich",
        ";TZID=America/New_York",
        ";TZID=Own",
    ]);
    let time = |name: &str, day: usize, hour: usize| match zone {
        "Z" => format!("{name}:202603{day:02}T{hour:02}0000Z"),
        zone => format!("{name}{zone}:202603{day:02}T{hour:02}0000"),
    };
    let mut own = vec![
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{uid}"),
        format!("SUMMARY:{uid}"),
    ];
    let all_day = dice.roll(8) == 0;
    if all_day {
        own.push(format!("DTSTART;VALUE=DATE:202603{day:02}"));
        own.push(format!(
            "DTEND;VALUE=DATE:202603{:02}",
            day + 1 + dice.roll(3)
        ));
    } else {
        own.push(time("DTSTART", day, hour));
        match dice.roll(2) {
            0 => own.push(time("DTEND", day, hour + 1 + dice.roll(5))),
            _ => own.push(format!("DURATION:PT{}H", 1 + dice.roll(5))),
        }
    }
    let series = !all_day && dice.roll(3) == 0;
    if series {
        own.push(
            dice.of(&[
                "RRULE:FREQ=DAILY;COUNT=5",
                "RRULE:FREQ=WEEKLY;COUNT=4;BYDAY=MO,WE",
                "RRULE:FREQ=DAILY;INTERVAL=2;UNTIL=20260320T230000Z",
                "RRULE:FREQ=MONTHLY;BYMONTHDAY=3,17",
            ])
            .to_owned(),
        );
        if dice.roll(2) == 0 {
            own.push(time("EXDATE", day + 2, hour));
        }
        if dice.roll(3) == 0 {
            own.push(time("RDATE", day + 9, hour));
        }
    }
    if dice.roll(4) == 0 {
        own.push("BEGIN:VALARM".into());
        own.push("ACTION:DISPLAY".into());
        own.push("TRIGGER:-PT5M".into());
        own.push("END:VALARM".into());
    }
    own.push("END:VEVENT".into());
    out.append(&mut own);
    if series && dice.roll(2) == 0 {
        out.push("BEGIN:VEVENT".into());
        out.push(format!("UID:{uid}"));
        out.push(time("RECURRENCE-ID", day, hour));
        out.push(time("DTSTART", day, hour + 3));
        out.push(time("DTEND", day, hour + 6));
        out.push("END:VEVENT".into());
    }
}

fn calendar(dice: &mut Dice) -> Vec<u8> {
    let mut lines = vec!["BEGIN:VCALENDAR".to_owned(), "VERSION:2.0".to_owned()];
    lines.extend(
        [
            "BEGIN:VTIMEZONE",
            "TZID:Own",
            "X-LIC-LOCATION:Asia/Tokyo",
            "END:VTIMEZONE",
        ]
        .map(String::from),
    );
    for n in 0..1 + dice.roll(5) {
        event(dice, n, &mut lines);
    }
    lines.push("END:VCALENDAR".into());
    let end = dice.of(&["\r\n", "\n", "\r"]);
    (lines.join(end) + end).into_bytes()
}

/// Whether the byte at `at`, now `new`, leaves a time, length or rule that is as valid as before.
fn still_a_value(file: &[u8], at: usize, new: u8) -> bool {
    let start = file[..at]
        .iter()
        .rposition(|b| is_end(*b))
        .map_or(0, |p| p + 1);
    let line = &file[start..at];
    let Some(colon) = line.iter().position(|b| *b == b':') else {
        return false;
    };
    if !TIMED.iter().any(|name| line.starts_with(name.as_bytes())) {
        return false;
    }
    let old = file[at];
    let digits = old.is_ascii_digit() && new.is_ascii_digit();
    let unit = line.starts_with(b"DURATION") && b"HMS".contains(&old) && b"HMS".contains(&new);
    let day = line[colon..].windows(6).any(|w| w == b"BYDAY=") && {
        let mut changed = file.to_vec();
        changed[at] = new;
        ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().any(|d| {
            let d = d.as_bytes();
            [at.checked_sub(1), Some(at)]
                .into_iter()
                .flatten()
                .any(|from| changed[from..].starts_with(d) && b"=,".contains(&changed[from - 1]))
        })
    };
    // another day of the month, counted from its end: `3,17` to `3,-7`
    let signed = line.windows(5).any(|w| w == b"RRULE")
        && old.is_ascii_digit()
        && b"+-".contains(&new)
        && b"=,".contains(&file[at - 1])
        && file.get(at + 1).is_some_and(u8::is_ascii_digit);
    digits || unit || day || signed
}

const TIMED: [&str; 7] = [
    "DTSTART",
    "DTEND",
    "DURATION",
    "RECURRENCE-ID",
    "RRULE",
    "EXDATE",
    "RDATE",
];

/// Properties a removal of which leaves a valid event that says less.
const SAYS_LESS: [&str; 4] = ["DTEND", "DURATION", "RRULE", "RDATE"];

fn is_end(b: u8) -> bool {
    matches!(b, b'\r' | b'\n')
}

/// Whether the line is one of a time, length or rule, with a value that is valid as it stands.
fn valid_timed(line: &str) -> bool {
    let Some((head, value)) = line.split_once(':') else {
        return false;
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let time = |t: &str| {
        let t = t.strip_suffix('Z').unwrap_or(t);
        let (date, clock) = t.split_once('T').map_or((t, None), |(d, c)| (d, Some(c)));
        date.len() == 8 && digits(date) && clock.is_none_or(|c| c.len() == 6 && digits(c))
    };
    let mut parts = head.split(';');
    let name = parts.next().unwrap();
    // a damaged parameter can be noticed, unless it names another zone
    let known = |p: &str| {
        p == "VALUE=DATE"
            || p.strip_prefix("TZID=")
                .is_some_and(|z| calz::zone(z).is_some() || calz::windows_zone(z).is_some())
    };
    if !parts.all(known) {
        return false;
    }
    match name {
        "DURATION" => value.starts_with('P') && value.parse::<jiff::Span>().is_ok(),
        "RRULE" => value
            .strip_suffix(';')
            .unwrap_or(value)
            .split(';')
            .all(|part| match part.split_once('=') {
                Some(("FREQ", v)) => ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"].contains(&v),
                Some(("COUNT" | "INTERVAL", v)) => digits(v),
                Some(("UNTIL", v)) => time(v),
                Some(("BYDAY", v)) => v
                    .split(',')
                    .all(|d| ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].contains(&d)),
                Some(("BYMONTHDAY", v)) => v.split(',').all(|d| d.parse::<i8>().is_ok()),
                _ => false,
            }),
        name => TIMED.contains(&name) && value.split(',').all(time),
    }
}

fn line_at(file: &[u8], at: usize) -> &[u8] {
    let start = file[..at]
        .iter()
        .rposition(|b| is_end(*b))
        .map_or(0, |p| p + 1);
    let end = file[at..]
        .iter()
        .position(|b| is_end(*b))
        .map_or(file.len(), |p| at + p);
    &file[start..end]
}

/// Whether taking the line end at `at` away only makes a line that says more into text.
fn swallowed(file: &[u8], at: usize) -> bool {
    let before = line_at(file, at);
    let next = &file[at + 1..];
    let text = ["SUMMARY:", "UID:", "ACTION:", "TZID:", "X-LIC-LOCATION:"]
        .iter()
        .any(|name| before.starts_with(name.as_bytes()));
    // with CRLF the other of the two bytes stays, and shows
    let single = !file.windows(2).any(|w| w == b"\r\n");
    single
        && is_end(file[at])
        && text
        && SAYS_LESS
            .iter()
            .any(|name| next.starts_with(name.as_bytes()))
}

/// One damaged copy, or none when the damage is one of those left out.
fn damage(dice: &mut Dice, file: &[u8]) -> Option<(String, Vec<u8>)> {
    let mut out = file.to_vec();
    let others = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabz:;=,/-+. \t\r\n\"\\_\xff";
    let starts_line = |at: usize| at == 0 || is_end(file[at - 1]);
    let kind = dice.roll(5);
    let at = dice.roll(file.len());
    match kind {
        0 => {
            out.truncate(at);
            Some((format!("cut at {at}"), out))
        }
        1 => {
            let mut lines: Vec<&[u8]> = Vec::new();
            let mut from = 0;
            for i in 0..file.len() {
                let pair = file[i] == b'\r' && file.get(i + 1) == Some(&b'\n');
                if is_end(file[i]) && !pair {
                    lines.push(&file[from..=i]);
                    from = i + 1;
                }
            }
            let at = dice.roll(lines.len());
            let gone = lines.remove(at);
            let says_less = SAYS_LESS
                .iter()
                .any(|name| gone.starts_with(name.as_bytes()));
            (!says_less).then(|| {
                let gone = String::from_utf8_lossy(gone);
                (format!("removed line {at} {gone:?}"), lines.concat())
            })
        }
        2 => {
            let new = others[dice.roll(others.len())];
            let old = file[at];
            out[at] = new;
            let left_out = new == old
                || (starts_line(at) && matches!(new, b' ' | b'\t'))
                || still_a_value(file, at, new)
                || (new == b';' && valid_timed(&String::from_utf8_lossy(line_at(&out, at))))
                || (!is_end(new) && swallowed(file, at));
            (!left_out).then(|| {
                (
                    format!("byte {at} {:?} -> {:?}", old as char, new as char),
                    out,
                )
            })
        }
        3 => {
            let new = others[dice.roll(others.len())];
            out.insert(at, new);
            let left_out = (starts_line(at) && matches!(new, b' ' | b'\t'))
                || (!is_end(new) && valid_timed(&String::from_utf8_lossy(line_at(&out, at))));
            (!left_out).then(|| (format!("{:?} put in at {at}", new as char), out))
        }
        _ => {
            let old = out.remove(at);
            let left_out = swallowed(file, at)
                || (!is_end(old) && valid_timed(&String::from_utf8_lossy(line_at(&out, at))));
            (!left_out).then(|| (format!("{:?} taken out at {at}", old as char), out))
        }
    }
}

/// The free times as ranges of text (all in one zone and form), and whether they are certain.
fn free(path: &Path) -> Option<(bool, Vec<(String, String)>)> {
    let source = IcsFile::new(path.to_owned(), "A", "Europe/Zurich", None).unwrap();
    let work = Work {
        days: ["mo", "tu", "we", "th", "fr", "sa", "su"]
            .map(String::from)
            .into(),
        from: "00:00".into(),
        to: "23:59".into(),
    };
    let mut calc = Calc::new("Europe/Zurich", work, vec![Box::new(source)]).unwrap();
    let query = Query {
        after: Some("2026-03-01".into()),
        before: Some("2026-03-28".into()),
        limit: Some(500),
        ..Query::default()
    };
    let got = calc.free(&query, 1).ok()?;
    let slots = got["free"].as_array().unwrap();
    assert_eq!(got["total"], slots.len());
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    Some((
        got["certain"] == true,
        slots
            .iter()
            .map(|s| (text(&s["start"]), text(&s["end"])))
            .collect(),
    ))
}

#[test]
fn damage_never_frees_a_taken_time_with_certainty() {
    let cases = std::env::var("CALC_DAMAGE_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(CASES);
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("damage-{}.ics", std::process::id()));
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let (mut tried, mut left_out, mut unsure) = (0u64, 0u64, 0u64);
    let mut wrong = Vec::new();
    while tried < cases {
        let file = calendar(&mut dice);
        std::fs::write(&path, &file).unwrap();
        let (certain, whole) = free(&path).expect("the undamaged file is read");
        assert!(certain, "{}", String::from_utf8_lossy(&file));
        for _ in 0..8 {
            let Some((what, damaged)) = damage(&mut dice, &file) else {
                left_out += 1;
                continue;
            };
            tried += 1;
            std::fs::write(&path, &damaged).unwrap();
            let Some((certain, slots)) = free(&path) else {
                unsure += 1;
                continue;
            };
            if !certain {
                unsure += 1;
                continue;
            }
            // each slot given lies inside one that was free before
            let taken = slots
                .iter()
                .find(|(a, b)| !whole.iter().any(|(from, to)| from <= a && b <= to));
            if let Some(slot) = taken {
                wrong.push((
                    what,
                    slot.clone(),
                    String::from_utf8_lossy(&file).into_owned(),
                ));
            }
        }
    }
    std::fs::remove_file(&path).unwrap();
    println!(
        "damage: {tried} cases, {left_out} left out, {unsure} uncertain or refused, {} wrong",
        wrong.len()
    );
    wrong.sort_by_key(|w| w.2.len());
    let mut kinds: Vec<&str> = wrong.iter().map(|w| w.0.as_str()).collect();
    kinds.truncate(40);
    assert!(wrong.is_empty(), "{kinds:#?}\nfirst: {:?}", wrong.first());
}
