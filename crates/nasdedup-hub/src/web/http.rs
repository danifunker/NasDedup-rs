//! HTTP and nothing more: requests come off the wire as [`Ask`], and an [`Answer`] goes back.
//! On Linux this half runs in a process that can do nothing else (`crate::front`),
//! so it decides nothing and knows no secret.

use std::io::Read;
use std::net::{IpAddr, TcpListener};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server};

/// Requests answered at the same time.
pub const WORKERS: usize = 4;

/// A form with every box of a long page ticked is no longer.
const BODY_LIMIT: u64 = 512 << 10;

/// The headers anything is decided by; no other is passed on.
const HEADERS: [&str; 6] = [
    "Host",
    "Cookie",
    "Origin",
    "Sec-Fetch-Site",
    "X-Forwarded-Host",
    "Range",
];

/// One request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ask {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Of a form; empty when there was none, or it was no text.
    pub body: String,
    pub from: Option<IpAddr>,
}

impl Ask {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut all = self.headers.iter();
        all.find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The value of a cookie.
    pub fn cookie(&self, wanted: &str) -> Option<&str> {
        self.header("Cookie")?.split(';').find_map(|c| {
            let (name, value) = c.trim().split_once('=')?;
            (name == wanted).then_some(value)
        })
    }
}

/// What goes back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// In place of the body, for what is no text. It travels beside the rest.
    #[serde(skip)]
    pub raw: Vec<u8>,
}

impl Answer {
    pub fn bytes(status: u16, kind: &str, raw: Vec<u8>) -> Self {
        Answer {
            raw,
            ..Self::new(status, kind, String::new())
        }
    }

    pub fn new(status: u16, kind: &str, body: String) -> Self {
        let headers = vec![("Content-Type".to_string(), kind.to_string())];
        Answer {
            status,
            headers,
            body,
            raw: Vec::new(),
        }
    }

    pub fn page(status: u16, body: String) -> Self {
        Self::new(status, "text/html; charset=utf-8", body)
    }

    pub fn go_to(place: &str) -> Self {
        Self::page(303, String::new()).with("Location", place.to_string())
    }

    pub fn with(mut self, name: &str, value: String) -> Self {
        self.headers.push((name.to_string(), value));
        self
    }
}

fn read(request: &mut Request) -> Ask {
    let named = |name: &&'static str| {
        let mut all = request.headers().iter();
        let found = all.find(|h| h.field.equiv(name))?;
        Some((name.to_string(), found.value.to_string()))
    };
    let headers = HEADERS.iter().filter_map(named).collect();
    let mut body = String::new();
    if *request.method() == Method::Post {
        let read = request
            .as_reader()
            .take(BODY_LIMIT)
            .read_to_string(&mut body);
        if read.is_err() {
            body.clear();
        }
    }
    Ask {
        method: request.method().to_string(),
        url: request.url().to_string(),
        headers,
        body,
        from: request.remote_addr().map(|a| a.ip()),
    }
}

/// Take requests until the process ends, each worker with a way of its own to an answer. A
/// worker without one any more ends.
pub fn run<F>(listener: TcpListener, workers: Vec<F>) -> Result<()>
where
    F: FnMut(Ask) -> Option<Answer> + Send,
{
    let server = Server::from_listener(listener, None).map_err(|e| anyhow!("listening: {e}"))?;
    std::thread::scope(|s| {
        for mut answer in workers {
            let server = &server;
            s.spawn(move || loop {
                let Ok(mut request) = server.recv() else {
                    continue;
                };
                let Some(answer) = answer(read(&mut request)) else {
                    return;
                };
                let body = match answer.raw.is_empty() {
                    true => answer.body.into_bytes(),
                    false => answer.raw,
                };
                let mut response = Response::from_data(body)
                    .with_status_code(answer.status)
                    // A player wants to know how much comes.
                    .with_chunked_threshold(usize::MAX);
                for (name, value) in answer.headers {
                    if let Ok(h) = Header::from_bytes(name, value) {
                        response.add_header(h);
                    }
                }
                // The browser may have left.
                let _ = request.respond(response);
            });
        }
    });
    Ok(())
}
