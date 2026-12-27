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
pub struct Error(pub String, pub Cause);

/// What an [`Error`] is about, taken from the type of the error it was made of, never from its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Other,
    /// The server refused the login or token itself (401).
    Refused,
    /// The server does not let this login at what was asked for.
    Account,
    /// The sign-in no longer says who is asking: nothing read before is answered with.
    Person,
    /// As `Person`, and the person has to sign in: the text names the command.
    SignIn,
}

impl Error {
    pub fn new(text: impl Into<String>) -> Error {
        Error(text.into(), Cause::Other)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn error<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::new(text))
}
