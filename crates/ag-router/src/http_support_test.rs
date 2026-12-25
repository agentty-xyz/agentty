//! Shared transport test fixtures.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;

use super::{
    HttpTransport, ProviderRequest, ProviderResponse, RetryCount, TransportError,
    decode_success_body,
};
use crate::stream::StreamStalled;

/// Local HTTP proxy that forwards nothing: it notes the first line of each
/// request and answers `400`.
pub(crate) struct FakeProxy {
    address: SocketAddr,
    request_lines: Arc<Mutex<Vec<String>>>,
}

impl FakeProxy {
    /// Starts the proxy on a thread that serves until the test process ends.
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
        let address = listener
            .local_addr()
            .expect("listener should have an address");
        let request_lines = Arc::new(Mutex::new(Vec::new()));
        let noted_lines = Arc::clone(&request_lines);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                noted_lines
                    .lock()
                    .expect("proxy lines")
                    .push(line.trim_end().to_string());
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });

        Self {
            address,
            request_lines,
        }
    }

    /// Returns a client builder configured to send everything through this
    /// proxy, as the proxy variables of the environment do.
    pub(crate) fn client_builder(&self) -> reqwest::ClientBuilder {
        let proxy = reqwest::Proxy::all(format!("http://{}", self.address)).expect("proxy URL");

        reqwest::Client::builder().proxy(proxy)
    }

    /// Returns the first line of each request the proxy received.
    pub(crate) fn request_lines(&self) -> Vec<String> {
        self.request_lines.lock().expect("proxy lines").clone()
    }
}

/// Serves one chunked body of `content_type` to the first request on a
/// local listener: its head at once, then each of `frames` as one chunk
/// after `gap`, and its end. Once the client gives up, writing fails and
/// the rest is not sent.
pub(crate) fn serve_chunked(
    content_type: &'static str,
    frames: Vec<String>,
    gap: Duration,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    serve_chunked_status("200 OK", content_type, frames, gap)
}

/// Serves `frames` as [`serve_chunked`] does, under the HTTP `status`, such
/// as `400 Bad Request`.
pub(crate) fn serve_chunked_status(
    status: &'static str,
    content_type: &'static str,
    frames: Vec<String>,
    gap: Duration,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let server = tokio::task::spawn_blocking(move || {
        let (mut stream, _) = listener.accept().expect("server should accept a request");
        read_request(&mut stream).expect("server should read request");
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nTransfer-Encoding: \
             chunked\r\nConnection: close\r\n\r\n"
        );
        let mut chunks = frames
            .iter()
            .map(|frame| Some(format!("{:x}\r\n{frame}\r\n", frame.len())))
            .chain([None]);
        let _ = stream.write_all(head.as_bytes()).and_then(|()| {
            chunks.try_for_each(|chunk| {
                std::thread::sleep(gap);
                let chunk = chunk.unwrap_or_else(|| "0\r\n\r\n".to_string());
                stream
                    .write_all(chunk.as_bytes())
                    .and_then(|()| stream.flush())
            })
        });
    });

    (address, server)
}

/// Sends a request through `http` to a local server that streams `frames`
/// of server-sent events as [`serve_chunked`] does, returning its response
/// with the body unread and the server's task.
pub(crate) async fn stream_events(
    http: &HttpTransport,
    frames: Vec<String>,
    gap: Duration,
) -> (ProviderResponse, tokio::task::JoinHandle<()>) {
    let (address, server) = serve_chunked("text/event-stream", frames, gap);
    let request = ProviderRequest::new(
        HeaderMap::new(),
        format!("http://{address}"),
        serde_json::json!({}),
    );
    let response = http
        .send(&request, &mut RetryCount::default())
        .await
        .map_err(|error| error.to_string())
        .expect("the stream should start");

    (response, server)
}

/// Returns whether `error` failed a stream that made no progress for its
/// idle timeout.
pub(crate) fn is_stalled(error: &TransportError) -> bool {
    matches!(error, TransportError::Transport(source) if source.is::<StreamStalled>())
}

/// Sends a request and decodes its successful JSON body, as the backends
/// read a response that does not stream.
pub(super) trait PostJson {
    /// Sends `request` and decodes its successful body.
    async fn post_json<Response: DeserializeOwned>(
        &self,
        request: &ProviderRequest,
    ) -> Result<Response, TransportError>;
}

impl PostJson for HttpTransport {
    async fn post_json<Response: DeserializeOwned>(
        &self,
        request: &ProviderRequest,
    ) -> Result<Response, TransportError> {
        let mut response = self.send(request, &mut RetryCount::default()).await?;

        decode_success_body(&mut response).await
    }
}

/// Reads one HTTP request with a body from `stream`.
pub(crate) fn read_request(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];
    loop {
        let read = stream.read(&mut buffer)?;
        request.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or_default();
        if body.len() >= length {
            return Ok(());
        }
    }
}
