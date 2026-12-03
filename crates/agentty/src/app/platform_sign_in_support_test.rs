//! Sign-in fixtures shared by the sign-in service, the Platform tab, and
//! `agentty auth login` suites.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use crate::infra::platform::{
    AccessToken, DeviceAuthorization, DeviceCode, MockPlatformClient, PlatformError, SignIn,
};

/// Platform origin the tests sign in to.
pub(crate) const PLATFORM_URL: &str = "https://platform.example";
/// Token the scripted platform issues.
pub(crate) const TOKEN: &str = "agp_test-token";

/// Builds a sign-in that the platform says to poll every `interval`
/// seconds for `expires_in` seconds.
pub(crate) fn authorization(interval: u64, expires_in: u64) -> DeviceAuthorization {
    DeviceAuthorization {
        device_code: DeviceCode::new("device-code".to_string()),
        expires_in: Duration::from_secs(expires_in),
        interval: Duration::from_secs(interval),
        user_code: "BCDF-GHJK".to_string(),
        verification_uri: "https://platform.example/device".to_string(),
        verification_uri_complete: Some(
            "https://platform.example/device?user_code=BCDF-GHJK".to_string(),
        ),
    }
}

/// Returns the token the scripted platform issues.
pub(crate) fn token() -> AccessToken {
    AccessToken::new(TOKEN.to_string())
}

/// Returns an approved sign-in.
pub(crate) fn signed_in() -> SignIn {
    SignIn {
        access_token: token(),
        login: "octocat".to_string(),
    }
}

/// Builds a client whose token polls answer `answers` in order.
pub(crate) fn polling_client(answers: Vec<Result<SignIn, PlatformError>>) -> MockPlatformClient {
    let answers = Mutex::new(VecDeque::from(answers));
    let mut client = MockPlatformClient::new();
    client.expect_poll_device_token().returning(move |_| {
        answers
            .lock()
            .expect("answers lock")
            .pop_front()
            .expect("an answer for every poll")
    });

    client
}
