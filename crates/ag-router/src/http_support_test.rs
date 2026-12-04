//! Shared transport test fixtures.

use std::io::Read as _;
use std::net::TcpStream;

use serde::de::DeserializeOwned;

use super::{HttpTransport, ProviderRequest, RetryCount, TransportError, decode_success_body};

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
pub(super) fn read_request(stream: &mut TcpStream) -> std::io::Result<()> {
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
