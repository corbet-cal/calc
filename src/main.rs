use calc::answer::{Calc, Query, STATUSES};
use calc::config::Kind;
use calc::file::IcsFile;
use calc::jmap::{Jmap, Later};
use calc::signin::{self, Provider, Renewal, SignedJmap};
use calc::source::Source;
use calc::{Result, config, mcp};
use clap::{Args, Parser, Subcommand};
use cmll::signin::{Revocation, Session, SignIn};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

/// Calendars, events, free times and hours. Reads only.
#[derive(Parser)]
#[command(name = "calc")]
struct Cli {
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// The whole answer as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Page {
    /// Entries at most; `next_offset` says where to go on.
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long)]
    offset: Option<usize>,
}

#[derive(Args)]
struct Filter {
    /// A day, an instant, or a span back from now (30d, 8w, 12m, 2y); default today.
    #[arg(long, alias = "from")]
    after: Option<String>,
    /// The same forms; a day includes that day.
    #[arg(long, alias = "to")]
    before: Option<String>,
    #[arg(long)]
    calendar: Option<String>,
    #[arg(long)]
    text: Option<String>,
    /// An address, a domain or part of a name; give it again for any of several.
    #[arg(long, alias = "with")]
    person: Vec<String>,
    #[command(flatten)]
    page: Page,
}

impl From<Filter> for Query {
    fn from(f: Filter) -> Query {
        Query {
            after: f.after,
            before: f.before,
            calendar: f.calendar,
            text: f.text,
            person: f.person,
            my_status: None,
            limit: f.page.limit,
            offset: f.page.offset,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    Calendars(Page),
    /// Events in time order, with people and your own answer.
    Events {
        #[command(flatten)]
        filter: Filter,
        /// needs-action, accepted, declined or tentative
        #[arg(long)]
        my_status: Option<String>,
    },
    /// One event, by its id or by its uid.
    Event {
        #[arg(required_unless_present = "uid", conflicts_with_all = ["uid", "recurrence_id"])]
        id: Option<String>,
        /// As another tool names the event.
        #[arg(long)]
        uid: Option<String>,
        /// With `uid`: one occurrence of a recurring event.
        #[arg(long)]
        recurrence_id: Option<String>,
        /// Part of another tool's `open`; only `cal`.
        #[arg(long, value_parser = ["cal"])]
        family: Option<String>,
        /// Part of another tool's `open`; only `event`.
        #[arg(long, value_parser = ["event"])]
        kind: Option<String>,
        #[arg(long, default_value_t = 0)]
        text_from: usize,
    },
    Free {
        #[command(flatten)]
        filter: Filter,
        #[arg(long, default_value_t = 30)]
        minutes: u32,
    },
    Count {
        #[command(flatten)]
        filter: Filter,
        /// calendar, person or month
        #[arg(long, default_value = "calendar")]
        by: String,
    },
    /// Serve the same as MCP tools on standard input and output.
    Mcp,
    /// Sign in at the identity provider of a server: shows an address and a code, and waits.
    SignIn {
        /// The `url` of the source; else the first that has a provider.
        #[arg(long)]
        server: Option<String>,
        /// The number of the `[[source]]`, from 1: where two have the same `url`.
        #[arg(long)]
        source: Option<usize>,
    },
    /// End that sign-in, at the provider and on this machine.
    SignOut {
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        source: Option<usize>,
    },
}

/// One line for each entry of a list, `name: value` for the rest.
fn plain(value: &Value) {
    let quote = |s: &str| {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    };
    let safe_json = |v: &Value| {
        let mut out = String::new();
        for c in v.to_string().chars() {
            if c.is_control() {
                out.push_str(&format!("\\u{:04x}", c as u32));
            } else {
                out.push(c);
            }
        }
        out
    };
    let top_word = |v: &Value| match v {
        Value::String(s) if s.chars().any(char::is_control) => quote(s),
        Value::String(s) => s.to_owned(),
        other => safe_json(other),
    };
    let row_word = |v: &Value| match v {
        Value::String(s)
            if s.is_empty()
                || s.chars().any(|c| {
                    c.is_whitespace() || c.is_control() || matches!(c, '=' | '"' | '\\')
                }) =>
        {
            quote(s)
        }
        Value::String(s) => s.to_owned(),
        other => safe_json(other),
    };
    let row = |v: &Value| match v.as_object() {
        Some(map) => map
            .iter()
            .map(|(k, v)| format!("{k}={}", row_word(v)))
            .collect::<Vec<_>>()
            .join("  "),
        None => row_word(v),
    };
    for (key, v) in value.as_object().into_iter().flatten() {
        match v.as_array() {
            Some(list) => {
                println!("{key}:");
                for entry in list {
                    println!("  {}", row(entry));
                }
            }
            None => println!("{key}: {}", top_word(v)),
        }
    }
}

/// The sign-in settings of one source, its session file beside the configuration.
fn signed_in(
    config: &std::path::Path,
    issuer: &str,
    client: &str,
    session: Option<&std::path::Path>,
    scopes: Option<&[String]>,
) -> Provider {
    let beside = config.parent().unwrap_or(std::path::Path::new("."));
    Provider {
        config: config.to_owned(),
        issuer: issuer.to_owned(),
        client: client.to_owned(),
        session: session.map(|file| beside.join(file)),
        scopes: scopes.map(<[String]>::to_vec),
        number: None,
    }
}

/// The number of the source, only where its `url` does not name it alone.
fn number_of(settings: &config::Config, index: usize) -> Option<usize> {
    let url = |i: usize| match settings.source[i].kind() {
        Ok(Kind::Provider { url, .. }) => Some(url),
        _ => None,
    };
    let shared = (0..settings.source.len()).any(|i| i != index && url(i) == url(index));
    shared.then_some(index + 1)
}

/// The first server with a provider, of those with this `url` and number.
fn provider<'a>(
    settings: &'a config::Config,
    config: &std::path::Path,
    url: Option<&str>,
    number: Option<usize>,
) -> Result<(&'a str, Provider)> {
    for (i, source) in settings.source.iter().enumerate() {
        if let Kind::Provider {
            url: found,
            issuer,
            client,
            session,
            scopes,
            ..
        } = source.kind()?
            && url.is_none_or(|u| u == found)
            && number.is_none_or(|n| n == i + 1)
        {
            let mut provider = signed_in(config, issuer, client, session, scopes);
            provider.number = number_of(settings, i);
            return Ok((found, provider));
        }
    }
    calc::error("no such source with an issuer and a client")
}

/// Text of the provider as it may reach a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii)
        .filter(|c| !c.is_ascii_control())
        .collect()
}

fn sign_in(url: &str, provider: &Provider) -> Result<()> {
    let scopes: Vec<&str> = match &provider.scopes {
        Some(own) => own.iter().map(String::as_str).collect(),
        None => signin::SCOPES.to_vec(),
    };
    let path = provider
        .file()
        .map_err(|e| signin::said(&e, &provider.command(url)))?;
    let pending = SignIn::new(&provider.issuer, &provider.client, &scopes, url)
        .start(&path)
        .map_err(|e| signin::said(&e, &provider.command(url)))?;
    println!(
        "Open {} and enter the code {}",
        printable(pending.address()),
        printable(pending.code())
    );
    pending
        .wait()
        .map_err(|e| signin::said(&e, &provider.command(url)))?;
    println!("Signed in.");
    Ok(())
}

fn sign_out(url: &str, provider: &Provider) -> Result<()> {
    let open = provider.file().and_then(|path| Session::open(&path, url));
    let session = match open {
        Err(cmll::Error::NotSignedIn) => {
            println!("Not signed in.");
            return Ok(());
        }
        other => other.map_err(|e| signin::said(&e, &provider.command(url)))?,
    };
    // The file may be shared: the session of another program is not this one's to end.
    let Ok(session) = session.only_for(&provider.issuer, &provider.client) else {
        return calc::error(
            "that session file is signed in for another issuer or client than this source's, so it is left as it is",
        );
    };
    let outcome = session
        .sign_out()
        .map_err(|e| signin::said(&e, &provider.command(url)))?;
    match outcome {
        Revocation::Revoked => println!("Signed out."),
        Revocation::NotOffered => println!(
            "Signed out here. The provider takes no token back: end the session there too, or it holds until it runs out."
        ),
        Revocation::Failed(e) => println!(
            "Signed out here, but the provider did not take the token back ({}): end the session there.",
            printable(&e.to_string())
        ),
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    let path = config::locate(cli.config)?;
    let settings = config::load(&path)?;
    let beside = path.parent().unwrap_or(std::path::Path::new("."));
    // for the advice, which may be followed from another folder than this one
    let full = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
    match &cli.command {
        Command::SignIn { server, source } => {
            let (url, provider) = provider(&settings, &full, server.as_deref(), *source)?;
            return sign_in(url, &provider);
        }
        Command::SignOut { server, source } => {
            let (url, provider) = provider(&settings, &full, server.as_deref(), *source)?;
            return sign_out(url, &provider);
        }
        _ => {}
    }
    // Where a source has a sign-in, a password source that fails must not end the program before
    // that one was asked whether its person is still there. Without one it fails at the start.
    let at_first_question = settings
        .source
        .iter()
        .any(|s| matches!(s.kind(), Ok(Kind::Provider { .. })));
    let mut sources: Vec<Box<dyn Source>> = Vec::new();
    // one for each session file
    let mut renewals = HashMap::<PathBuf, Renewal>::new();
    for (i, s) in settings.source.iter().enumerate() {
        sources.push(match s.kind()? {
            Kind::Server {
                url,
                user,
                password,
                accounts,
            } => {
                let (url, user) = (url.to_owned(), user.to_owned());
                let (password, accounts) = (password.to_owned(), accounts.to_vec());
                let path = path.clone();
                let connect = move || {
                    let password = config::secret(&password, &path)?;
                    Jmap::connect(&url, &user, password, &accounts)
                };
                if at_first_question {
                    Box::new(Later::new(connect))
                } else {
                    Box::new(connect()?)
                }
            }
            Kind::Provider {
                url,
                issuer,
                client,
                session,
                scopes,
                accounts,
            } => {
                // of this very source: two on one server may sign in differently
                let mut provider = signed_in(&full, issuer, client, session, scopes);
                provider.number = number_of(&settings, i);
                let renewal = match provider.file() {
                    Ok(file) => {
                        let file = std::path::absolute(&file).unwrap_or(file);
                        renewals.entry(file).or_default().clone()
                    }
                    // the source says so when it is asked
                    Err(_) => Renewal::default(),
                };
                Box::new(SignedJmap::new(url, &provider, accounts, renewal))
            }
            Kind::File {
                path: file,
                name,
                zone,
                address,
            } => {
                let zone = zone.unwrap_or(&settings.zone);
                Box::new(IcsFile::new(beside.join(file), name, zone, address)?)
            }
        });
    }
    let mut calc = Calc::new(&settings.zone, settings.work, sources)?;
    let answer = match cli.command {
        Command::Calendars(page) => calc.calendars(&Query {
            limit: page.limit,
            offset: page.offset,
            ..Query::default()
        })?,
        Command::Events { filter, my_status } => {
            if let Some(status) = &my_status
                && !STATUSES.contains(&status.as_str())
            {
                return calc::error(
                    "`--my-status` is needs-action, accepted, declined or tentative.",
                );
            }
            calc.events(&Query {
                my_status,
                ..filter.into()
            })?
        }
        Command::Event {
            id,
            uid,
            recurrence_id,
            text_from,
            ..
        } => match uid {
            Some(uid) => calc.event_by_uid(&uid, recurrence_id.as_deref(), text_from)?,
            None => calc.event(id.as_deref().unwrap_or(""), text_from)?,
        },
        Command::Free { filter, minutes } => calc.free(&filter.into(), minutes)?,
        Command::Count { filter, by } => calc.count(&filter.into(), &by)?,
        Command::SignIn { .. } | Command::SignOut { .. } => unreachable!("handled above"),
        Command::Mcp => {
            return mcp::serve(&mut calc, std::io::stdin().lock(), std::io::stdout().lock())
                .map_err(|e| calc::Error::new(e.to_string()));
        }
    };
    if cli.json {
        println!("{answer}");
    } else {
        plain(&answer);
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run(Cli::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("calc: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
