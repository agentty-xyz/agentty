use ag_telemetry::otlp::{OtlpExport, Service};

use super::ExportRouteNotice;

const SERVICE: Service = Service {
    name: "agentty-test",
    user_id: None,
    version: "0.0.0",
};

/// Returns the notice of an export started for `endpoint`, without sending
/// anything to it.
async fn notice(endpoint: &str) -> Option<ExportRouteNotice> {
    let export = OtlpExport::start_with_events(Some(endpoint), SERVICE)
        .await
        .expect("valid endpoint")
        .expect("enabled export");
    let notice = ExportRouteNotice::new(export.routes());
    export.shutdown().await;

    notice
}

#[tokio::test]
async fn a_standard_traces_url_needs_no_notice() {
    // Arrange / Act
    let notice = notice("http://127.0.0.1:9/v1/traces").await;

    // Assert
    assert_eq!(notice, None);
}

#[tokio::test]
async fn another_traces_path_warns_that_logs_and_metrics_are_not_exported() {
    // Arrange / Act
    let notice = notice("http://127.0.0.1:9/private/traces?key=secret")
        .await
        .expect("notice for unexported signals");

    // Assert
    assert_eq!(
        notice.text(),
        "Telemetry: logs and metrics are not being exported (endpoint must end in /v1/traces)"
    );
    assert_eq!(notice.short_text(), "Telemetry: traces only");
}
