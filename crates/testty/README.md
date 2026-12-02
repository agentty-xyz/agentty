<div align="center">

<h1>Testty</h1>

[![crates.io](https://img.shields.io/crates/v/testty.svg)](https://crates.io/crates/testty)
[![docs.rs](https://img.shields.io/docsrs/testty)](https://docs.rs/testty)
[![license](https://img.shields.io/crates/l/testty.svg)](../../LICENSE)

testty is a framework for end-to-end testing of terminal apps. It launches your real app
and checks what shows up on screen — text, colors, and highlights — with a single Rust
API.

[Documentation](docs/README.md) · [API reference](https://docs.rs/testty)

</div>

______________________________________________________________________

## Installation

```toml
[dev-dependencies]
testty = "0.24"
tempfile = "3"
```

## Command-line binary

The crate also ships a `testty` binary, so projects in any language can run TUI
scenarios from a YAML file. Install it with:

```sh
cargo install testty
```

Prebuilt binaries install with `cargo binstall testty`,
`brew install agentty-xyz/tap/testty`, or `npm install --global @agentty-xyz/testty`.

```text
testty run <scenario.yaml> [--bin <BIN>]
```

`run` executes a YAML scenario against a binary and reports pass/fail through the exit
code; see [YAML scenarios](docs/scenarios-yaml.md). The `--proof` flag of `run` and the
`schema`, `proof open`, `proof gallery`, and `update` commands are reserved: the
commands print a "not yet implemented" notice and exit non-zero.

## Capabilities

### Reliable • No flaky tests

- **Auto-wait.** `wait_for_stable_frame` waits for text, styling, and cursor state to
  settle, while `eventually` retries semantic assertions, so you never hard-code sleeps.
- **Screen-first assertions.** Check visible text, colors, and highlighted items, with
  ready-made helpers for tabs, dialogs, and footers.
- **Full isolation.** Each test runs your real binary in its own workspace, so tests
  never bleed into one another.
- **Terminal replies.** Sessions answer primary device attributes (DA1) requests like a
  terminal without the Kitty keyboard protocol, so capability probes return immediately
  instead of waiting for their timeout.
- **Whole frames.** Like a terminal, a session keeps showing its previous screen while a
  synchronized update (`CSI ? 2026 h` … `CSI ? 2026 l`) is open, so an app that brackets
  its redraws is never captured with a redraw only partly received.

### Proof you can share

- **Snapshots.** Compare a run against a saved baseline — screen text or pixels.
- **Reports.** Save what each test saw as plain text, a screenshot, an animated GIF, or
  a self-contained HTML report.

## Examples

#### Write a test

```rust
use testty::scenario::Scenario;
use testty::session::PtySessionBuilder;

#[test]
fn tab_switches_view() {
    let temp = tempfile::TempDir::new().unwrap();
    let builder = PtySessionBuilder::new(env!("CARGO_BIN_EXE_myapp"))
        .size(80, 24)
        .workdir(temp.path());

    let scenario = Scenario::new("tab_switch")
        .wait_for_stable_frame(500, 5_000)
        .press_key("Tab")
        .wait_for_stable_frame(300, 3_000)
        .capture();

    let frame = scenario.run(builder).expect("scenario failed");

    testty::recipe::expect_selected_tab(&frame, "Sessions");
    testty::recipe::expect_unselected_tab(&frame, "Projects");
}
```

```sh
cargo test -p my-app --test e2e
```

#### Wait for something to appear

```rust
use std::time::Duration;

use testty::assertion;
use testty::region::Region;
use testty::scenario::Scenario;

let scenario = Scenario::new("counter")
    .write_text("+++")
    .eventually(
        Duration::from_secs(5),
        Duration::from_millis(50),
        |frame| assertion::match_text_in_region(frame, "Counter: 3", &Region::full(80, 24)),
    )
    .capture();
```

#### Compare against a saved baseline

```rust
use testty::frame::TerminalFrame;
use testty::snapshot::{self, SnapshotConfig};

fn expect_startup_snapshot(frame: &TerminalFrame) {
    let config = SnapshotConfig::new("tests/baselines", "tests/artifacts");
    snapshot::assert_frame_snapshot_matches(&config, "startup", &frame.all_text())
        .expect("snapshot should match");
}
```

#### Save a shareable report

```rust
use std::path::Path;

use testty::proof::html::HtmlBackend;
use testty::proof::junit::JunitBackend;
use testty::scenario::Scenario;
use testty::session::PtySessionBuilder;

fn save_reports(scenario: &Scenario, builder: PtySessionBuilder) {
    let (_frame, report) = scenario.run_with_proof(builder).expect("failed");
    report.save(&HtmlBackend, Path::new("proof.html")).unwrap();
    report.save(&JunitBackend, Path::new("proof.xml")).unwrap();
}
```

#### Run a scenario from YAML — no Rust required

The [`testty` binary](#command-line-binary) runs a scenario from a YAML file:

```yaml
# scenario.yaml
session:
  bin: ./myapp
  size: [80, 24]
steps:
  - wait_for_stable_frame: { stable_ms: 500, timeout_ms: 5000 }
  - press_key: Tab
expect:
  - selected_tab: Sessions
```

```sh
testty run scenario.yaml
```

The exit code is the pass/fail signal (`0` = passed), so it drops straight into any CI.
See [YAML scenarios](docs/scenarios-yaml.md).

## Resources

- [Getting started](docs/getting-started.md) — install, write your first test, run it
- [Scenarios](docs/scenarios.md) — describe a sequence of actions and waits
- [YAML scenarios](docs/scenarios-yaml.md) — run scenarios from a file with
  `testty run`, no Rust required
- [Assertions](docs/assertions.md) — check text, colors, and highlights on screen
- [Snapshots](docs/snapshots.md) — compare a test against a saved baseline
- [Proof pipeline](docs/proof-pipeline.md) — save what a test saw as text, image, GIF,
  HTML, or JUnit-XML
- [Feature GIF workflow](docs/feature-gif-workflow.md) — record hash-cached feature
  demos that refresh when the UI or rendering preset changes
- [Journeys](docs/journeys.md) — reusable building blocks for tests
- [Frame diffing](docs/frame-diffing.md) — see what changed between two screens
- [Examples](docs/examples.md) — runnable example programs
- [Upgrading](docs/upgrading.md) — version migration notes
- [API reference](https://docs.rs/testty) — full generated docs

## License

Apache-2.0. See [LICENSE](../../LICENSE).
