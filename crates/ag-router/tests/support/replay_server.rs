//! A server that replays the provider exchanges of a fixture under
//! `crates/ag-router/tests/fixtures/replay/`, shared by the router's replay
//! suite and the harness's replay case.
//!
//! Each connection is answered with the next exchange: its recorded status
//! and content type, and its body byte for byte, written in the pieces a
//! [`Split`] cuts so that a response is read across the boundaries a
//! network can put anywhere. An exchange recorded without a response is
//! answered by closing the connection.

use std::error::Error;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{fs, thread};

use serde_json::Value;

/// Pause after each written piece, so the client reads most pieces apart.
const PIECE_PAUSE: Duration = Duration::from_micros(200);

/// Where a response body is cut into the pieces written apart.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Split {
    /// One piece.
    Whole,
    /// Inside every blank line that ends an event and inside every
    /// multi-byte character.
    Awkward,
    /// Every this many bytes.
    Every(usize),
}

impl Split {
    /// Returns every split a replay runs under.
    pub(crate) fn all() -> [Self; 3] {
        [Self::Whole, Self::Awkward, Self::Every(7)]
    }

    /// Returns `body` cut into pieces.
    fn pieces(self, body: &[u8]) -> Vec<&[u8]> {
        let cuts: Vec<usize> = match self {
            Self::Whole => Vec::new(),
            Self::Awkward => (1..body.len())
                .filter(|&at| {
                    let (before, after) = (body[at - 1], body[at]);
                    let inside_blank_line = before == b'\n' && matches!(after, b'\n' | b'\r');
                    let inside_character = before >= 0xC0;

                    inside_blank_line || inside_character
                })
                .collect(),
            Self::Every(size) => (size..body.len()).step_by(size.max(1)).collect(),
        };
        let mut pieces = Vec::with_capacity(cuts.len() + 1);
        let mut start = 0;
        for cut in cuts {
            pieces.push(&body[start..cut]);
            start = cut;
        }
        pieces.push(&body[start..]);

        pieces
    }
}

/// A local server answering each connection with the next exchange of one
/// fixture, then refusing every later one.
pub(crate) struct ReplayServer {
    address: String,
    /// The path of each request, in order.
    paths: Arc<Mutex<Vec<String>>>,
    /// The route of each exchange, in order.
    routes: Vec<String>,
    /// Set once the test is done, so the server stops at its next accept.
    stopped: Arc<AtomicBool>,
}

impl ReplayServer {
    /// Starts a server replaying the fixture `case`, such as
    /// `responses/encrypted-reasoning-tool-turn`, with each body cut by
    /// `split`.
    pub(crate) fn start(case: &str, split: Split) -> Result<Self, Box<dyn Error>> {
        let exchanges = Exchange::load(&fixture(case))?;
        let routes = exchanges
            .iter()
            .map(|exchange| exchange.route.clone())
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let (received, stopping) = (Arc::clone(&paths), Arc::clone(&stopped));
        thread::spawn(move || {
            for exchange in exchanges {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                let Ok((path, stream)) = read_request(stream) else {
                    return;
                };
                received
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(path);
                let _ = exchange.answer(stream, split);
            }
        });

        Ok(Self {
            address,
            paths,
            routes,
            stopped,
        })
    }

    /// Returns the base URL a provider specification of this server names.
    pub(crate) fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    /// Fails unless every exchange was requested, each at the route it was
    /// recorded for.
    pub(crate) fn finished(&self) -> Result<(), String> {
        let paths = self
            .paths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let expected: Vec<String> = self
            .routes
            .iter()
            .map(|route| format!("/v1/{route}"))
            .collect();
        if paths == expected {
            Ok(())
        } else {
            Err(format!("requested {paths:?}, recorded {expected:?}"))
        }
    }
}

impl Drop for ReplayServer {
    /// Wakes a server still waiting for a connection, so its thread ends.
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
    }
}

/// One recorded exchange of a fixture.
struct Exchange {
    body: Vec<u8>,
    content_type: String,
    /// The route the request was sent to, below the base URL.
    route: String,
    /// The response status, or `None` for a request left unanswered.
    status: Option<u16>,
}

impl Exchange {
    /// Loads the exchanges of the fixture directory `case`, numbered from
    /// `0001` without a gap.
    fn load(case: &Path) -> Result<Vec<Self>, Box<dyn Error>> {
        let mut exchanges = Vec::new();
        for number in 1.. {
            let prefix = format!("{number:04}");
            let request_head = case.join(format!("{prefix}-request-head.json"));
            if !request_head.exists() {
                break;
            }
            let request: Value = serde_json::from_str(&fs::read_to_string(request_head)?)?;
            let response: Value = serde_json::from_str(&fs::read_to_string(
                case.join(format!("{prefix}-response-head.json")),
            )?)?;
            let route = request["route"]
                .as_str()
                .ok_or(format!("{prefix}: the request head names no route"))?
                .to_string();
            let status = response["status"].as_u64().map(u16::try_from).transpose()?;
            let content_type = response["headers"]["content-type"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let body = ["sse", "json", "txt"]
                .iter()
                .map(|extension| case.join(format!("{prefix}-response.{extension}")))
                .find(|path| path.exists())
                .map(fs::read)
                .transpose()?
                .unwrap_or_default();
            exchanges.push(Self {
                body,
                content_type,
                route,
                status,
            });
        }
        if exchanges.is_empty() {
            return Err(format!("{} holds no exchange", case.display()).into());
        }

        Ok(exchanges)
    }

    /// Writes this exchange's response to `stream` in the pieces `split`
    /// cuts, or closes `stream` for an exchange left unanswered.
    fn answer(&self, mut stream: TcpStream, split: Split) -> io::Result<()> {
        let Some(status) = self.status else {
            return Ok(());
        };
        stream.set_nodelay(true)?;
        write!(
            stream,
            "HTTP/1.1 {status} Replay\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: \
             close\r\n\r\n",
            self.content_type,
            self.body.len()
        )?;
        stream.flush()?;
        for piece in split.pieces(&self.body) {
            stream.write_all(piece)?;
            stream.flush()?;
            thread::sleep(PIECE_PAUSE);
        }

        Ok(())
    }
}

/// Returns the fixture directory of `case`, from either crate that replays
/// it.
fn fixture(case: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ag-router/tests/fixtures/replay")
        .join(case)
}

/// Reads one request from `stream` and returns its path with the stream.
fn read_request(stream: TcpStream) -> io::Result<(String, TcpStream)> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or_default();
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;

    Ok((path, reader.into_inner()))
}
