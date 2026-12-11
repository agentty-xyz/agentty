//! The HTTP surface: the liveness probe and the MCP endpoint agents call.

mod error;
mod mcp_endpoint;
mod router;

pub use error::ApiError;
pub(crate) use router::{AppState, bearer};
pub use router::{HEALTH_PATH, MCP_KEYLESS_ROUTE, MCP_ROUTE, SignIn, SignInAddress, router};

#[cfg(test)]
#[path = "http/access_test.rs"]
mod access_tests;

#[cfg(test)]
#[path = "http_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "http_test.rs"]
mod tests;
