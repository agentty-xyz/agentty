//! Requests of the fixture service.

/// What opening a session needs.
pub struct OpenRequest {
    /// Session to open.
    pub id: u32,
    /// Note kept with it.
    pub note: Option<String>,
}
