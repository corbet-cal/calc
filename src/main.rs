use calc::answer::{Calc, Query};
use calc::config::Kind;
use calc::file::IcsFile;
use calc::jmap::Jmap;
use calc::source::Source;
use calc::{Result, config, mcp};
use clap::{Args, Parser, Subcommand};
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

fn run(cli: Cli) -> Result<()> {
    let path = config::locate(cli.config)?;
    let settings = config::load(&path)?;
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
            Kind::File {
                path: file,
                name,
                zone,
                address,
            } => {
                let beside = path.parent().unwrap_or(std::path::Path::new("."));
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
