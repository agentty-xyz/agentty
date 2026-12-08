//! More methods of the fixture service, in a second file.

impl crate::service::Service {
    /// Builds a service.
    pub fn new() -> Self {
        Self
    }

    /// Closes the session `id`.
    pub fn close(&mut self, id: u32) {
        let _ = id;
    }
}
