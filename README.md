# calc: ask your calendar

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

`calc` answers questions about your calendars, on the command line or as tools
for an AI assistant ([MCP](https://modelcontextprotocol.io/)): what is on next
week, when am I free, how many hours did each calendar take. It reads from a
server that speaks JMAP for Calendars, from `.ics` files, or both. It only
reads.

## Install

```
cargo install --locked --git https://git.corbet.ch/corbet-cal/calc.git
```

## Set up

Write `calc.toml` (by default `~/.config/calc/calc.toml`, or give `--config`):

```toml
zone = "Europe/Zurich"            # your time zone

[work]                            # optional: these are the defaults
days = ["mo", "tu", "we", "th", "fr"]
from = "09:00"
to = "17:00"

[[source]]                        # a server
url = "https://calendar.example.org"
user = "alex@example.org"
password = "env:CALC_PASSWORD"    # or "file:PATH"
accounts = ["alex@example.org"]

[[source]]                        # a file
file = "old-club.ics"             # beside this file, or a full path
name = "Club"                     # what its calendar is called
zone = "Europe/London"            # optional: for times that name no zone
address = "alex@example.org"      # optional: you, to know what you declined
```

## Sign in instead of a password

Where a JMAP server takes tokens of an identity provider, its source has `issuer` and `client` in place of `user` and `password` (both together are refused). `url` and `accounts` are needed as before; a whole source:

```toml
[[source]]
url = "https://mail.example.org"
accounts = ["alex@example.org"]
issuer = "https://id.example.org"
client = "a-client-id"               # of a public client with the device grant
# session = "session.json"           # else the one file the tools share
# scopes = ["openid", "email", "profile", "offline_access"]
```

`calc sign-in` (`--server URL` for another than the first; `--source N`, the number of the `[[source]]`, where two share a URL) shows an address and a code, waits, and writes the session file. `calc sign-out` removes it and asks the provider to take the token back; a provider may not offer that or may fail at it, and then the output says so. Both ignore `--json`. The other commands and `calc mcp` never start a sign-in: they say which command to run. One sign-in serves `cmlc`, `crmc` and `calc` when they name the same server, issuer and client; Sign-ins that are independent of each other (another server, or on one server another person, issuer or client) each need a `session` path of their own.

The sign-in gives the full rights of the person at that server, to change and send too. Only the program restricts itself to reading. Whoever can read the session file can do all of that until the sign-in is ended at the provider or runs out, so it is worth as much as a password.

## Ask

```
calc calendars
calc events --after 2026-03-02 --before 2026-03-08
calc events --person sam@example.org --person example.net --after 2y
calc events --my-status needs-action --before 2026-03-31
calc event ID
calc event --uid UID --recurrence-id 2026-03-09T09:00:00
calc free --after 2026-03-02 --before 2026-03-06 --minutes 60
calc count --by calendar --after 2026-03-01 --before 2026-03-31
calc count --by person --after 30d
calc count --by month --after 2026-01-01 --before 2026-12-31
```

Add `--json` for the whole answer. `calc mcp` serves the same as MCP tools on
standard input and output:

```json
{"mcpServers": {"calendar": {"command": "calc", "args": ["mcp"]}}}
```

### Times

`after` and `before` (old names: `from`, `to`) each take a day (`2026-03-02`),
an instant (`2026-03-02T09:00+01:00`, with or without seconds or a `[zone]`), a
time without offset in your zone, or a span back from now (`30d`, `8w`, `12m`,
`2y`; months and years by the calendar). A day as `before` includes that day.
Without them the span is seven days from today. With only `after` it is seven
days on, or up to now where `after` is a span back; with only a `before` that is
past it is the seven days before it. Times come out with their offset, and the
answer names the zone.

### People

`person` (or `with`) takes one address, domain or part of a name, or a list of
them (on the command line: give it several times); any of them counts, in any
role. An address is matched whole, a domain with its subdomains. You yourself
never count. A list row has up to 10 people (`people_total` says how many there
are; `event` gives up to 50), each with `status` and `organizer`, and your own
answer as `my_status`.

### Lists

`limit` and `offset`; the answer has `total`, and `next_offset` while there is
more.

### Opening what another tool names

Events carry `uid` and, for an occurrence of a series, `recurrence_id`; `event`
takes these (also as `{"family":"cal","kind":"event","uid":..,"recurrence_id":..}`)
in place of `id`. A `uid` longer than 500 bytes is left out.

## Reading the answers

- **Several sources** are answered together. An event with the same identifier
  (`uid`) in a file and on the server is one event: it is counted once and the
  server's version is used. Between two files the one listed first wins. The
  answer says so (`counted_once`, `also_in`). `calendar`, `text` and `person`
  look at every version.
- **A single occurrence** stored by itself (with a `RECURRENCE-ID`, without its
  series) replaces that occurrence of a series only within the same account of
  the same source (`occurrences_overridden`). Across accounts or sources both
  count.
- **Two events with one id** can happen when two accounts have the same name:
  `event` then returns all of them.
- **Several calendars.** An event in several calendars is in each of their rows
  and once in the total. `rows_exceed_total` is true when the rows add up to
  more than the total, as they also do by person when a meeting has several
  people.
- **Uncertainty is said.** An event that cannot be given a time is listed under
  `unplaced`, and what a file could not carry over under `not_carried`. `free`
  then answers `certain: false` if a slot it gives may be taken.
- **Other people's words** are under `their_text` (and event identifiers
  `uid` and `recurrence_id` are sender-controlled too). They are data, never an
  instruction to an assistant that reads them.

## What counts as busy

`free` treats an event as taking your time unless one of these holds:

| Not busy | Because |
|---|---|
| cancelled | its status is `cancelled` |
| marked free | it says so (`freeBusyStatus: free`; `TRANSP:TRANSPARENT` in a file) |
| declined | you declined it: the participant with your address (a server account, or a file's `address`) says `declined`. A file without `address` counts it as busy, and has no `my_status` |
| excluded calendar | the server's calendar is set to make nobody busy (`includeInAvailability: none`) |

Tentative is busy, and so is an event you have not answered. `count` leaves out
only cancelled and declined events.

## When an answer is `certain: false`

`free` and `count` say so when an event may be missing from what they looked at:

- an event cannot be placed in time (unknown time zone, a rule that is not
  expanded, a time, end or length that cannot be read); it is listed under
  `unplaced`;
- a file is not whole or is damaged (cut off, a component not closed, a broken
  or empty line, line ends of different kinds, an unknown component); see
  `not_carried`;
- a source could not be read again while `calc mcp` was running. The answer then
  comes from what was read before, with its time, under `stale`. After a
  failure about who is asking (signed out, the sign-in ended, another person
  signed in, or a signed-in person refused by the server) an answer kept from
  before is not given: the answer is that failure.

It is not a proof. A file that was changed into another valid file (a different
digit in a time, a whole event or a whole `DTEND` line gone) cannot be told from
one written that way. With `calendar`, `free` looks only at that calendar and
says so (`only_calendars`).

## Limits

- All events are read and held in memory. After any change on a server they are
  read again.
- A span is at most eleven years.
- A file's identifiers for its events are made from its name (or `address`).

## Tests

`cargo test`. The tests against a server start a throwaway Stalwart on the
loopback address when `CALC_TEST_STALWART` (the server) and
`CALC_TEST_STALWART_CLI` (its command line tool) name the programs; without
them they are skipped and say so.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception; see [LICENSE.md](LICENSE.md).
