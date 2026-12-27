//! `calc.toml`: one person, their zone, working hours and sources.

use crate::{Error, Result, error};
use jiff::civil::Time;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The person's IANA time zone: spans are read in it and times are written in it.
    pub zone: String,
    #[serde(default)]
    pub work: Work,
    #[serde(default)]
    pub source: Vec<SourceConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Work {
    pub days: Vec<String>,
    pub from: String,
    pub to: String,
}

impl Default for Work {
    fn default() -> Self {
        Work {
            days: ["mo", "tu", "we", "th", "fr"].map(String::from).into(),
            from: "09:00".into(),
            to: "17:00".into(),
        }
    }
}

/// Either a server (`url`, `accounts`, and `user` with `password` or `issuer` with `client`) or a file (`file`, `name`, and possibly
/// `zone` and `address`).
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceConfig {
    pub url: Option<String>,
    pub user: Option<String>,
    /// `env:NAME` or `file:PATH` (a relative path is beside the configuration).
    pub password: Option<String>,
    /// The identity provider to sign in at (`calc sign-in`), with `client`.
    pub issuer: Option<String>,
    /// The id this program has at the provider.
    pub client: Option<String>,
    /// The session file (beside the configuration if relative); else the one the tools share.
    pub session: Option<PathBuf>,
    /// The scopes asked for; else [`crate::signin::SCOPES`].
    pub scopes: Option<Vec<String>>,
    pub accounts: Option<Vec<String>>,
    /// An iCalendar (`.ics`) file; a relative path is beside the configuration.
    pub file: Option<PathBuf>,
    /// What the file's calendar is called.
    pub name: Option<String>,
    /// The zone floating times of the file are read in; without it the person's zone.
    pub zone: Option<String>,
    /// The person's mail address in the file, to know what they declined.
    pub address: Option<String>,
}

pub enum Kind<'a> {
    Server {
        url: &'a str,
        user: &'a str,
        password: &'a str,
        accounts: &'a [String],
    },
    /// A server with a sign-in.
    Provider {
        url: &'a str,
        issuer: &'a str,
        client: &'a str,
        session: Option<&'a Path>,
        scopes: Option<&'a [String]>,
        accounts: &'a [String],
    },
    File {
        path: &'a Path,
        name: &'a str,
        zone: Option<&'a str>,
        address: Option<&'a str>,
    },
}

impl SourceConfig {
    pub fn kind(&self) -> Result<Kind<'_>> {
        let by_password = self.user.is_some() || self.password.is_some();
        let by_provider = self.issuer.is_some()
            || self.client.is_some()
            || self.session.is_some()
            || self.scopes.is_some();
        let server = by_provider
            || self.url.is_some()
            || self.user.is_some()
            || self.password.is_some()
            || self.accounts.is_some();
        let of_file = self.name.is_some() || self.zone.is_some() || self.address.is_some();
        match &self.file {
            Some(path) if !server => match &self.name {
                Some(name) if !name.is_empty() => Ok(Kind::File {
                    path,
                    name,
                    zone: self.zone.as_deref(),
                    address: self.address.as_deref(),
                }),
                _ => error("a source with `file` needs a `name`"),
            },
            None if !of_file && by_password && by_provider => {
                error("a server takes either user and password or issuer and client, not both")
            }
            None if !of_file && by_provider => {
                match (&self.url, &self.issuer, &self.client, &self.accounts) {
                    (Some(url), Some(issuer), Some(client), Some(accounts)) => Ok(Kind::Provider {
                        url,
                        issuer,
                        client,
                        session: self.session.as_deref(),
                        scopes: self.scopes.as_deref(),
                        accounts,
                    }),
                    _ => error("a sign-in needs `url`, `issuer`, `client` and `accounts`"),
                }
            }
            None if !of_file => match (&self.url, &self.user, &self.password, &self.accounts) {
                (Some(url), Some(user), Some(password), Some(accounts)) => Ok(Kind::Server {
                    url,
                    user,
                    password,
                    accounts,
                }),
                _ => error("a source needs `url`, `user`, `password` and `accounts`, or `file`"),
            },
            _ => error("a source is either a server or a file, not both"),
        }
    }
}

/// The file named, else `$CALC_CONFIG`, else `calc/calc.toml` in the user's own configuration folder.
pub fn locate(named: Option<PathBuf>) -> Result<PathBuf> {
    let env = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = named.or_else(|| env("CALC_CONFIG")) {
        return Ok(path);
    }
    let absolute = |name: &str| env(name).filter(|p| p.is_absolute());
    absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".config")))
        .map(|h| h.join("calc/calc.toml"))
        .filter(|p| p.is_file())
        .map_or_else(
            || error("no configuration: give --config or set CALC_CONFIG"),
            Ok,
        )
}

impl Work {
    /// The hours as times; unknown day names and hours that are not before one another are refused.
    pub fn hours(&self) -> Result<(Time, Time)> {
        if let Some(day) = self.days.iter().find(|d| !DAYS.contains(&d.as_str())) {
            return error(format!(
                "work.days: {day:?} is none of mo tu we th fr sa su"
            ));
        }
        if self.days.is_empty() {
            return error("work.days names no day");
        }
        let clock = |key: &str, text: &str| -> Result<Time> {
            text.parse()
                .map_err(|_| Error::new(format!("work.{key}: {text:?} is not a time like 09:00")))
        };
        let (from, to) = (clock("from", &self.from)?, clock("to", &self.to)?);
        if from >= to {
            return error("work.from is not before work.to");
        }
        Ok((from, to))
    }
}

/// The day names, Monday first.
pub const DAYS: [&str; 7] = ["mo", "tu", "we", "th", "fr", "sa", "su"];

pub fn load(path: &Path) -> Result<Config> {
    let text =
        std::fs::read_to_string(path).map_err(|e| Error::new(format!("the configuration: {e}")))?;
    let config: Config = toml::from_str(&text)
        .map_err(|e| Error::new(format!("the configuration: {}", e.message())))?;
    config.work.hours()?;
    let mut names = Vec::new();
    for source in &config.source {
        if let Kind::File { name, .. } = source.kind()? {
            if names.contains(&name) {
                return error("two file sources have the same name");
            }
            names.push(name);
        }
    }
    Ok(config)
}

pub fn secret(spec: &str, beside: &Path) -> Result<String> {
    if let Some(name) = spec.strip_prefix("env:") {
        return std::env::var(name)
            .map_err(|_| Error::new(format!("the variable {name} is not set")));
    }
    if let Some(path) = spec.strip_prefix("file:") {
        let dir = beside.parent().unwrap_or(Path::new("."));
        return std::fs::read_to_string(dir.join(path))
            .map(|t| t.trim_end_matches(['\r', '\n']).to_owned())
            .map_err(|e| Error::new(format!("the password file: {e}")));
    }
    error("a password is given as env:NAME or file:PATH")
}
