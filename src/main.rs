use calc::answer::{Calc, Query};
use calc::config::Kind;
use calc::file::IcsFile;
use calc::jmap::Jmap;
use calc::signin::{self, Provider, SignedJmap};
use calc::source::Source;
use calc::{Result, config, mcp};
use clap::{Args, Parser, Subcommand};
use cmll::signin::{Revocation, Session, SignIn};
use serde_json::Value;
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
struct Filter {
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long)]
    calendar: Option<String>,
    #[arg(long)]
    text: Option<String>,
    #[arg(long)]
    person: Option<String>,
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long)]
    offset: Option<usize>,
}

impl From<Filter> for Query {
    fn from(f: Filter) -> Query {
        Query {
            from: f.from,
            to: f.to,
            calendar: f.calendar,
            text: f.text,
            person: f.person,
            limit: f.limit,
            offset: f.offset,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    Calendars,
    Events(Filter),
    Event {
        id: String,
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
    },
    /// End that sign-in, at the provider and on this machine.
    SignOut {
        #[arg(long)]
        server: Option<String>,
    },
}

/// One line for each entry of a list, `name: value` for the rest.
fn plain(value: &Value) {
    let word = |v: &Value| match v {
        Value::String(s) => s.replace(|c: char| c.is_control(), " "),
        other => other.to_string(),
    };
    let row = |v: &Value| match v.as_object() {
        Some(map) => map
            .iter()
            .map(|(k, v)| format!("{k}={}", word(v)))
            .collect::<Vec<_>>()
            .join("  "),
        None => word(v),
    };
    for (key, v) in value.as_object().into_iter().flatten() {
        match v.as_array() {
            Some(list) => {
                println!("{key}:");
                for entry in list {
                    println!("  {}", row(entry));
                }
            }
            None => println!("{key}: {}", word(v)),
        }
    }
}

/// The first server with a provider, of those with this `url`.
fn provider<'a>(
    settings: &'a config::Config,
    beside: &std::path::Path,
    url: Option<&str>,
) -> Result<(&'a str, Provider)> {
    for source in &settings.source {
        if let Kind::Provider {
            url: found,
            issuer,
            client,
            session,
            scopes,
            ..
        } = source.kind()?
            && url.is_none_or(|u| u == found)
        {
            let provider = Provider {
                issuer: issuer.to_owned(),
                client: client.to_owned(),
                session: session.map(|file| beside.join(file)),
                scopes: scopes.map(<[String]>::to_vec),
            };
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
    let path = provider.file().map_err(|e| signin::said(&e))?;
    let pending = SignIn::new(&provider.issuer, &provider.client, &scopes, url)
        .start(&path)
        .map_err(|e| signin::said(&e))?;
    println!(
        "Open {} and enter the code {}",
        printable(pending.address()),
        printable(pending.code())
    );
    pending.wait().map_err(|e| signin::said(&e))?;
    println!("Signed in.");
    Ok(())
}

fn sign_out(url: &str, provider: &Provider) -> Result<()> {
    let open = provider.file().and_then(|path| Session::open(&path, url));
    let outcome = match open {
        Err(cmll::Error::NotSignedIn) => {
            println!("Not signed in.");
            return Ok(());
        }
        other => other
            .and_then(Session::sign_out)
            .map_err(|e| signin::said(&e))?,
    };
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
    match &cli.command {
        Command::SignIn { server } => {
            let (url, provider) = provider(&settings, beside, server.as_deref())?;
            return sign_in(url, &provider);
        }
        Command::SignOut { server } => {
            let (url, provider) = provider(&settings, beside, server.as_deref())?;
            return sign_out(url, &provider);
        }
        _ => {}
    }
    let mut sources: Vec<Box<dyn Source>> = Vec::new();
    for s in &settings.source {
        sources.push(match s.kind()? {
            Kind::Server {
                url,
                user,
                password,
                accounts,
            } => {
                let password = config::secret(password, &path)?;
                Box::new(Jmap::connect(url, user, password, accounts)?)
            }
            Kind::Provider { url, accounts, .. } => {
                let (_, provider) = provider(&settings, beside, Some(url))?;
                Box::new(SignedJmap::new(url, &provider, accounts))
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
        Command::Calendars => calc.calendars()?,
        Command::Events(f) => calc.events(&f.into())?,
        Command::Event { id, text_from } => calc.event(&id, text_from)?,
        Command::Free { filter, minutes } => calc.free(&filter.into(), minutes)?,
        Command::Count { filter, by } => calc.count(&filter.into(), &by)?,
        Command::SignIn { .. } | Command::SignOut { .. } => unreachable!("handled above"),
        Command::Mcp => {
            return mcp::serve(&mut calc, std::io::stdin().lock(), std::io::stdout().lock())
                .map_err(|e| calc::Error(e.to_string()));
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
