//! Mock server responses that keep each test's connections to itself.

use wiremock::ResponseTemplate;

/// Returns a response of `status` with `body` of `content_type` that closes
/// its connection.
///
/// The router shares one HTTP client across every test of a binary, while
/// each test runs on its own runtime and `wiremock` hands the same server
/// and port to successive tests. A kept-alive connection stays pooled after
/// the test that opened it ends, while its runtime no longer drives it, and
/// a later test that reuses it has its request fail and be retried by the
/// router: the server records that request twice, and the caller sees an
/// extra connection retry. Closing each connection keeps it out of the
/// pool. Every mock a suite using this module mounts must answer through
/// this function, and a request that matches no mock still gets
/// `wiremock`'s keep-alive `404`.
pub(crate) fn reply(status: u16, body: impl Into<Vec<u8>>, content_type: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("connection", "close")
        .set_body_raw(body, content_type)
}
