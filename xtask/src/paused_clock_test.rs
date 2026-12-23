//! Paused test clock detection unit tests.

use crate::paused_clock::is_used;

#[test]
fn every_way_to_reach_the_paused_clock_is_found() {
    // Arrange
    let sources = [
        "#[tokio::test(start_paused = true)] async fn waits() {}",
        "fn runtime() { Builder::new_current_thread().start_paused(true); }",
        "fn runtime() { Builder::start_paused(&mut builder, true); }",
        "async fn waits() { tokio::time::pause(); }",
        "async fn waits() { ::tokio::time::advance(LIFETIME).await; }",
        "async fn waits() { tokio::select! { () = tokio::time::advance(LIFETIME) => {} } }",
        "use tokio::time; fn wakes() { time::resume(); }",
        "use tokio::time; fn wakes() { self::time::resume(); }",
        "use tokio::time; mod tests { fn waits() { super::time::pause(); } }",
        "use tokio::{sync::Mutex, time}; fn waits() { time::pause(); }",
        "use tokio::time::{self, Duration}; fn waits() { time::pause(); }",
        "use tokio::time; use time::{pause as stop};",
        "use tokio::time::resume;",
        "use tokio::time::advance as step;",
        "use tokio::time::{Duration, advance};",
        "use tokio::{sync::Mutex, time::{self, pause}};",
    ];

    for source in sources {
        // Act
        let used = is_used(source).expect("fixture source lexes");

        // Assert
        assert!(used, "{source}");
    }
}

#[test]
fn text_and_other_items_with_the_same_names_are_ignored() {
    // Arrange
    let sources = [
        "",
        "use tokio::time::{Duration, sleep};",
        "// tokio::time::pause() and start_paused\nfn documented() {}",
        "/// Calls `tokio::time::advance`.\nconst TEXT: &str = \"start_paused = true\";",
        "fn plays(player: &Player) { player.pause(); player.resume(); }",
        "fn plays() { crate::time::pause(); }",
        "use crate::time; fn plays() { time::pause(); self::time::resume(); }",
        "use crate::{time::pause};",
        "use crate::{time::{self, advance}}; use tokio::time::{Duration, sleep};",
        "use crate::time; use tokio::time as clock; fn plays() { time::pause(); }",
        "use tokio::time; fn plays() { player::time::pause(); }",
        "fn plays(time: Clock) { time.advance(); let resume = [time]; }",
        "use tokio::time::sleep; fn plays() { advance(); }",
    ];

    for source in sources {
        // Act
        let used = is_used(source).expect("fixture source lexes");

        // Assert
        assert!(!used, "{source}");
    }
}

#[test]
fn text_that_is_not_rust_is_an_error() {
    // Act
    let result = is_used("fn pause( {");

    // Assert
    assert!(result.is_err());
}
