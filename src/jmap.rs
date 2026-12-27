//! The adapter: a server speaking JMAP for Calendars, opened in the client's read-only mode.
//!
//! All stored events are read and recurrence is expanded here: a server expands only a limited number of
//! occurrences from the start of a series and leaves longer ones out without saying so.

use crate::source::{Calendar, Data, Series, Source};
use crate::{Cause, Error, Result, error};
use cmll::{AccountId, Client, Login, Secret, Value, capability};

const PROPERTIES: [&str; 19] = [
    "id",
    "uid",
    "calendarIds",
    "title",
    "description",
    "locations",
    "start",
    "timeZone",
    "duration",
    "showWithoutTime",
    "status",
    "freeBusyStatus",
    "participants",
    "organizerCalendarAddress",
    "recurrenceRule",
    "recurrenceRules",
    "recurrenceOverrides",
    "recurrenceId",
    "recurrenceIdTimeZone",
];

pub struct Jmap {
    client: Client,
    accounts: Vec<(String, AccountId)>,
}

fn failed(e: cmll::Error) -> Error {
    use cmll::Error as E;
    let cause = match &e {
        E::Unauthorized { status: 401 } => Cause::Refused,
        E::Unauthorized { .. } | E::NoSuchAccount { .. } => Cause::Account,
        E::Method(m) if matches!(m.kind.as_str(), "forbidden" | "accountNotFound") => {
            Cause::Account
        }
        _ => Cause::Other,
    };
    Error(format!("the calendar server: {e}"), cause)
}

impl Jmap {
    pub fn connect(url: &str, user: &str, password: String, accounts: &[String]) -> Result<Jmap> {
        Jmap::with_login(&Login::basic(url, user, Secret::new(password)), accounts)
    }

    pub fn with_login(login: &Login, accounts: &[String]) -> Result<Jmap> {
        let client = Client::connect(login).map_err(failed)?.read_only();
        if !client
            .capabilities()
            .iter()
            .any(|c| c == capability::CALENDARS)
        {
            return error("the server offers no JMAP for Calendars");
        }
        let accounts = accounts
            .iter()
            .map(|name| Ok((name.clone(), client.account(name).map_err(failed)?)))
            .collect::<Result<_>>()?;
        Ok(Jmap { client, accounts })
    }
}

/// A server that is connected to at the first question, and again at the next one while that fails:
/// its failure is then one of a question, beside those of the other sources, and does not end the
/// program before they were asked.
pub struct Later<F> {
    connect: F,
    server: Option<Jmap>,
}

impl<F: FnMut() -> Result<Jmap>> Later<F> {
    pub fn new(connect: F) -> Later<F> {
        Later {
            connect,
            server: None,
        }
    }

    fn server(&mut self) -> Result<&mut Jmap> {
        Ok(match &mut self.server {
            Some(server) => server,
            none => none.insert((self.connect)()?),
        })
    }
}

impl<F: FnMut() -> Result<Jmap>> Source for Later<F> {
    fn state(&mut self) -> Result<String> {
        self.server()?.state()
    }

    fn read(&mut self) -> Result<Data> {
        self.server()?.read()
    }
}

impl Source for Jmap {
    fn state(&mut self) -> Result<String> {
        let mut out = String::new();
        for (_, id) in &self.accounts {
            for object in ["Calendar", "CalendarEvent"] {
                out += &self
                    .client
                    .get(id, object, &[], &["id"])
                    .map_err(failed)?
                    .state;
                out.push(' ');
            }
        }
        Ok(out)
    }

    fn read(&mut self) -> Result<Data> {
        let mut data = Data::default();
        for (account, id) in &self.accounts {
            let calendars = self
                .client
                .get_all(id, "Calendar", &["id", "name", "includeInAvailability"])
                .map_err(failed)?;
            for c in &calendars.list {
                let Some(key) = c["id"].as_str() else {
                    return error("a calendar came without an id");
                };
                data.calendars.push(Calendar {
                    account: account.clone(),
                    key: key.to_owned(),
                    name: c["name"].as_str().unwrap_or(key).to_owned(),
                    counts_for_busy: c["includeInAvailability"] != "none",
                });
            }
            let ids = self
                .client
                .ids(id, "CalendarEvent", Value::Null, Value::Null)
                .map_err(failed)?;
            let got = self
                .client
                .get(id, "CalendarEvent", &ids, &PROPERTIES)
                .map_err(failed)?;
            for event in got.list {
                let calendars: Vec<String> = event["calendarIds"]
                    .as_object()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                if calendars.is_empty() {
                    return error("an event came without a calendar");
                }
                data.series.push(Series {
                    account: account.clone(),
                    calendars,
                    event,
                });
            }
        }
        Ok(data)
    }
}
