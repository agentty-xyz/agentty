//! A service whose methods the fixture page documents.

/// A session service.
pub struct Service;

impl Service {
    /// Opens a session, see [`crate::request::OpenRequest`]. Waits for it.
    ///
    /// # Errors
    /// Rejects an unknown `session_id` or a <closed> one.
    pub async fn open(&self, request: crate::request::OpenRequest) -> Result<Option<u32>, Error> {
        Ok(Some(request.id))
    }

    /// Reports whether `name` is served.
    pub fn supports(&self, name: &str) -> bool {
        !name.is_empty()
    }
}
