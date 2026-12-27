// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! A server the person signs in to at an identity provider (`cmll::signin`), in place of a stored
//! password. Nothing here starts a sign-in: without one the error says which command to run.

use crate::jmap::Jmap;
use crate::source::{Data, Source};
use crate::{Cause, Error, Result};
use cmll::Login;
use cmll::signin::{Session, default_path};
use std::cell::Cell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// `offline_access` is what providers give a refresh token for; `email` and `profile` are what a
/// server commonly finds the person's account by.
pub const SCOPES: [&str; 4] = ["openid", "email", "profile", "offline_access"];

/// The settings of a source that signs in at an identity provider.
#[derive(Debug, Clone)]
pub struct Provider {
    pub issuer: String,
    pub client: String,
    /// The session file; else the one the tools share.
    pub session: Option<PathBuf>,
    pub scopes: Option<Vec<String>>,
    /// The number of the `[[source]]`, counted from 1, where another one has the same `url`.
    pub number: Option<usize>,
    /// The configuration this source is in, as a full path: the advice names it, as without it
    /// the command may read another one.
    pub config: PathBuf,
}

impl Provider {
    /// The command that signs in for this very source.
    pub fn command(&self, url: &str) -> String {
        let server = shell_word(Path::new(url));
        let config = shell_word(&self.config);
        let number = self.number.map(|n| format!(" --source {n}"));
        format!(
            "calc sign-in --server {server} --config {config}{}",
            number.unwrap_or_default()
        )
    }

    pub fn file(&self) -> cmll::Result<PathBuf> {
        match &self.session {
            Some(path) => Ok(path.clone()),
            None => default_path(),
        }
    }
}

/// A path or address as one word of a command to copy into a shell: bare where that is safe, else quoted.
/// Control characters are written as escapes (`$'...'`), so that none reaches a terminal.
fn shell_word(path: &Path) -> String {
    // a backslash separates folders on Windows and escapes elsewhere
    let plain = |c: char| {
        c.is_ascii_alphanumeric() || "/._-+=:@,%".contains(c) || cfg!(windows) && c == '\\'
    };
    match path.to_str() {
        Some(text) if !text.is_empty() && text.chars().all(plain) => text.to_owned(),
        // a Windows path holds neither a double quote nor a control character
        Some(text) if cfg!(windows) => format!("\"{text}\""),
        Some(text) if !text.chars().any(char::is_control) => {
            format!("'{}'", text.replace('\'', r"'\''"))
        }
        _ => {
            let mut word = String::from("$'");
            let escape = |word: &mut String, bytes: &[u8]| {
                for byte in bytes {
                    let _ = write!(word, "\\x{byte:02x}");
                }
            };
            for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
                for c in chunk.valid().chars() {
                    match c {
                        '\\' | '\'' => word.extend(['\\', c]),
                        c if c.is_control() => {
                            escape(&mut word, c.encode_utf8(&mut [0; 4]).as_bytes())
                        }
                        c => word.push(c),
                    }
                }
                escape(&mut word, chunk.invalid());
            }
            word.push('\'');
            word
        }
    }
}

/// An error of a sign-in, with the command that helps where there is one.
pub fn said(e: &cmll::Error, command: &str) -> Error {
    use cmll::Error as E;
    let text = match e {
        E::NotSignedIn | E::SignInAgain => format!("{e}: run `{command}`"),
        E::SessionFile(_) => format!(
            "{e}: run `{command}` (one session file serves the tools that name the same server, issuer and client; others need a `session` of their own)"
        ),
        _ => e.to_string(),
    };
    let cause = match e {
        // those whose text names the command
        E::NotSignedIn | E::SignInAgain | E::SessionFile(_) => Cause::SignIn,
        E::SignIn(_)
        | E::Unauthorized { .. }
        | E::Status {
            status: 401 | 403, ..
        } => Cause::Person,
        _ => Cause::Other,
    };
    Error(text, cause)
}

/// Whether the question at hand has had its one renewal. The sources of one session file hold the
/// same one (a clone): the token one of them renewed is the others' too.
#[derive(Debug, Default, Clone)]
pub struct Renewal(Rc<Cell<bool>>);

/// The JMAP server behind a sign-in. It connects when first asked, so that an MCP server starts
/// without a session, and anew with every question, so that it takes the token of the day.
pub struct SignedJmap {
    url: String,
    provider: Provider,
    accounts: Vec<String>,
    /// Kept while it holds: it refuses a file that another person has signed in since.
    session: Option<Session>,
    /// The login the connection was made with.
    used: Option<Login>,
    /// `begin` starts it anew for each question.
    renewal: Renewal,
    server: Option<Jmap>,
}

impl SignedJmap {
    pub fn new(
        url: &str,
        provider: &Provider,
        accounts: &[String],
        renewal: Renewal,
    ) -> SignedJmap {
        SignedJmap {
            url: url.to_owned(),
            provider: provider.clone(),
            accounts: accounts.to_vec(),
            session: None,
            used: None,
            renewal,
            server: None,
        }
    }

    /// The token of a sign-in: the current one, or, after the server refused the one in use, the
    /// renewed one. A sign-in that has ended is forgotten: the next `sign-in` is taken up as a new one.
    fn login(&mut self, refused: bool) -> Result<Login> {
        let command = self.provider.command(&self.url);
        let session = match self.session.take() {
            Some(session) => session,
            None => self
                .provider
                .file()
                .and_then(|path| Session::open(&path, &self.url))
                .and_then(|s| s.only_for(&self.provider.issuer, &self.provider.client))
                .map_err(|e| said(&e, &command))?,
        };
        let login = match self.used.as_ref().filter(|_| refused) {
            Some(used) => session.login_after_refusal(used),
            None => session.login(),
        };
        if !matches!(
            login,
            Err(cmll::Error::NotSignedIn | cmll::Error::SignInAgain)
        ) {
            self.session = Some(session);
        }
        login.map_err(|e| said(&e, &command))
    }

    fn connect(&mut self, login: Login) -> Result<()> {
        self.server = None;
        let login = self.used.insert(login);
        self.server = Some(Jmap::with_login(login, &self.accounts)?);
        Ok(())
    }

    fn once<T>(&mut self, anew: bool, question: &impl Fn(&mut Jmap) -> Result<T>) -> Result<T> {
        if anew || self.server.is_none() {
            let login = self.login(false)?;
            self.connect(login)?;
        }
        question(self.server.as_mut().expect("just connected"))
    }

    /// One question; where the server refuses the token, it is renewed and the question asked once
    /// more, with the token the renewal gave.
    fn ask<T>(&mut self, anew: bool, question: impl Fn(&mut Jmap) -> Result<T>) -> Result<T> {
        let mut answer = self.once(anew, &question);
        if matches!(&answer, Err(e) if e.1 == Cause::Refused) && !self.renewal.0.replace(true) {
            answer = self.login(true).and_then(|login| {
                self.connect(login)?;
                question(self.server.as_mut().expect("just connected"))
            });
        }
        // Behind a sign-in, a refusal of the server is about the person.
        answer.map_err(|mut e| {
            if matches!(e.1, Cause::Refused | Cause::Account) {
                e.1 = Cause::Person;
            }
            e
        })
    }
}

impl Source for SignedJmap {
    fn begin(&mut self) {
        self.renewal.0.set(false);
    }

    fn state(&mut self) -> Result<String> {
        self.ask(true, Jmap::state)
    }

    fn read(&mut self) -> Result<Data> {
        self.ask(false, Jmap::read)
    }

    fn signs_in(&self) -> bool {
        true
    }
}
