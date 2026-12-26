//! A password is in no error, and goes to no other host than the one it was given for.

use crate::server::{OWNER, PASSWORD, Server};
use calc::jmap::Jmap;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::mpsc;

const SECRET: &str = "not-to-be-seen-7f3a";

/// The error of a connection that must not succeed.
fn refused(url: &str) -> String {
    match Jmap::connect(url, OWNER, SECRET.into(), &[OWNER.into()]) {
        Ok(_) => panic!("connected"),
        Err(e) => e.0,
    }
}

/// What a password must not show as: itself, or in the form a request header has it.
fn assert_unseen(text: &str) {
    // base64 of "one@example.test:not-to-be-seen-7f3a", without the last group
    assert!(
        !text.contains(SECRET) && !text.contains("b25lQGV4YW1wbGUu"),
        "{text}"
    );
    assert!(!text.contains(PASSWORD), "{text}");
}

#[test]
fn a_wrong_password_is_not_repeated() {
    let Some(server) = Server::start() else {
        return;
    };
    assert_unseen(&refused(&server.url));
}

/// Answers each request with `answer` and hands on what was asked.
fn listener(answer: String) -> (u16, mpsc::Receiver<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, got) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = [0; 8192];
            let n = stream.read(&mut buffer).unwrap_or(0);
            let _ = send.send(String::from_utf8_lossy(&buffer[..n]).into_owned());
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (port, got)
}

#[test]
fn a_redirect_to_another_host_does_not_take_the_password_along() {
    let end = "Content-Length: 0\r\nConnection: close\r\n\r\n";
    let (other, elsewhere) = listener(format!("HTTP/1.1 401 Unauthorized\r\n{end}"));
    let (port, first) = listener(format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://localhost:{other}/jmap\r\n{end}"
    ));
    let error = refused(&format!("http://127.0.0.1:{port}"));
    assert_unseen(&error);
    let asked = first.try_recv().expect("the server was asked");
    assert!(asked.to_ascii_lowercase().contains("authorization:"));
    for request in elsewhere.try_iter() {
        assert!(
            !request.to_ascii_lowercase().contains("authorization:"),
            "{request}"
        );
    }
}
