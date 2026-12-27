//! Calendars made queryable, read only: the interface ([`source::Source`]), its stand-in and contract
//! suite, the JMAP for Calendars adapter, and the answers behind the command line and the MCP server.
//! Recurrence and zones are `calz`. Events are JSCalendar objects, as the standard gives them.

#![forbid(unsafe_code)]

pub mod answer;
pub mod config;
pub mod expand;
pub mod file;
pub mod id;
pub mod jmap;
pub mod mcp;
pub mod signin;
pub mod source;

/// A refusal or failure, as text a person can act on.
#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn error<T>(text: impl Into<String>) -> Result<T> {
    Err(Error(text.into()))
}
