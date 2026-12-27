// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! A server the person signs in to at an identity provider (`cmll::signin`), in place of a stored
//! password. Nothing here starts a sign-in: without one the error says which command to run.

use crate::jmap::Jmap;
use crate::source::{Data, Source};
use crate::{Error, Result};
use cmll::Login;
use cmll::signin::{Session, default_path};
use std::path::PathBuf;

/// `offline_access` is what providers give a refresh token for; `email` and `profile` are what a
/// server commonly finds the person's account by.
pub const SCOPES: [&str; 4] = ["openid", "email", "profile", "offline_access"];

const COMMAND: &str = "run `calc sign-in`";

/// The settings of a source that signs in at an identity provider.
#[derive(Debug, Clone)]
pub struct Provider {
    pub issuer: String,
    pub client: String,
    /// The session file; else the one the tools share.
    pub session: Option<PathBuf>,
    pub scopes: Option<Vec<String>>,
}

impl Provider {
    pub fn file(&self) -> cmll::Result<PathBuf> {
        match &self.session {
            Some(path) => Ok(path.clone()),
            None => default_path(),
        }
    }
}

/// An error of a sign-in, with the command that helps where there is one.
pub fn said(e: &cmll::Error) -> Error {
    use cmll::Error as E;
    Error(match e {
        E::NotSignedIn | E::SignInAgain => format!("{e}: {COMMAND}"),
        E::SessionFile(_) => format!(
            "{e}: {COMMAND} (one session file serves the tools that name the same server, issuer and client; others need a `session` of their own)"
        ),
        _ => e.to_string(),
    })
}

/// Whether only the person can mend this: then nothing read before is answered with either.
pub fn needed(e: &Error) -> bool {
    e.0.contains(COMMAND)
}

/// Whether the server refused the token itself (401). Compared by the sentence, which is all an
/// [`Error`] keeps of the client's.
fn refused(e: &Error) -> bool {
    e.0.contains(&cmll::Error::Unauthorized { status: 401 }.to_string())
}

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
    server: Option<Jmap>,
}

impl SignedJmap {
    pub fn new(url: &str, provider: &Provider, accounts: &[String]) -> SignedJmap {
        SignedJmap {
            url: url.to_owned(),
            provider: provider.clone(),
            accounts: accounts.to_vec(),
            session: None,
            used: None,
            server: None,
        }
    }

    fn connect(&mut self) -> Result<()> {
        self.server = None;
        let session = match self.session.take() {
            Some(session) => session,
            None => self
                .provider
                .file()
                .and_then(|path| Session::open(&path, &self.url))
                .and_then(|s| s.only_for(&self.provider.issuer, &self.provider.client))
                .map_err(|e| said(&e))?,
        };
        let login = session.login();
        // one that has ended is forgotten: the next `sign-in` is taken up as a new one
        if !matches!(
            login,
            Err(cmll::Error::NotSignedIn | cmll::Error::SignInAgain)
        ) {
            self.session = Some(session);
        }
        let login = login.map_err(|e| said(&e))?;
        self.used = Some(login.clone());
        self.server = Some(Jmap::with_login(&login, &self.accounts)?);
        Ok(())
    }

    /// One question; where the server refuses the token, it is renewed and the question asked once
    /// more.
    fn ask<T>(&mut self, anew: bool, question: impl Fn(&mut Jmap) -> Result<T>) -> Result<T> {
        let mut again = false;
        loop {
            let answer = match self.server.as_mut().filter(|_| !anew && !again) {
                Some(server) => question(server),
                None => self
                    .connect()
                    .and_then(|()| question(self.server.as_mut().expect("just connected"))),
            };
            match (answer, &self.session, &self.used) {
                (Err(e), Some(session), Some(used)) if !again && refused(&e) => {
                    session.login_after_refusal(used).map_err(|e| said(&e))?;
                    again = true;
                }
                (answer, ..) => return answer,
            }
        }
    }
}

impl Source for SignedJmap {
    fn state(&mut self) -> Result<String> {
        self.ask(true, Jmap::state)
    }

    fn read(&mut self) -> Result<Data> {
        self.ask(false, Jmap::read)
    }
}
