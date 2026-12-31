+++
title = "Testty"
description = "Testty runs end-to-end tests of terminal apps through a real pseudo-terminal, from Rust or from a YAML scenario. Install it and write a first test."
weight = 6
sort_by = "weight"
template = "docs-page.html"
[extra]
overview = true
+++

<a id="testty-overview"></a> Testty tests a terminal app end to end: it starts your real
binary in a pseudo-terminal, sends keys, and checks the text, colors, and highlights on
the screen. Use it as a Rust library, or run YAML scenarios with the `testty` command
against an app written in any language.

<!-- more -->

## Install

<a id="testty-install"></a> Add the library to a Rust project's tests:

```bash
cargo add --dev testty tempfile
```

For YAML scenarios, install the command with one of these:

| Method         | Command                                    |
| -------------- | ------------------------------------------ |
| npm            | `npm install --global @agentty-xyz/testty` |
| Homebrew       | `brew install agentty-xyz/tap/testty`      |
| cargo-binstall | `cargo binstall testty`                    |
| Cargo          | `cargo install testty`                     |

## Write a First Test

<a id="testty-first-test"></a> Save this as `tests/e2e.rs` in the package that builds
your app, and replace `myapp` with the name of its binary and `Welcome` with text it
shows at startup:

```rust
use testty::recipe;
use testty::scenario::Scenario;
use testty::session::PtySessionBuilder;

#[test]
fn startup_shows_welcome() {
    let workspace = tempfile::TempDir::new().unwrap();
    let app = PtySessionBuilder::new(env!("CARGO_BIN_EXE_myapp"))
        .size(80, 24)
        .workdir(workspace.path());

    let frame = Scenario::new("startup")
        .wait_for_stable_frame(500, 5_000)
        .capture()
        .run(app)
        .expect("scenario failed");

    recipe::expect_instruction_visible(&frame, "Welcome");
}
```

```bash
cargo test --test e2e
```

## Scenarios

<a id="testty-scenarios"></a> A scenario is a list of steps: type text, press keys,
wait, and capture the screen. `wait_for_stable_frame` waits until the screen stops
changing and `eventually` retries a check until it passes, so a test needs no fixed
sleeps.

The same kind of scenario fits in a file, with no Rust:

```yaml
# scenario.yaml
session:
  bin: ./myapp
  workdir: .
  size: [80, 24]
steps:
  - wait_for_stable_frame: { stable_ms: 500, timeout_ms: 5000 }
  - press_key: Tab
expect:
  - selected_tab: Sessions
```

```bash
testty run scenario.yaml
```

`workdir` is the folder the app starts in: keep it at `.` while `bin` is a relative
path, and give `bin` as an absolute path with any other folder. The command exits with
`0` when every expectation holds. See
[Scenarios](https://github.com/agentty-xyz/agentty/blob/main/apps/testty/docs/scenarios.md)
for every step and key, and
[YAML scenarios](https://github.com/agentty-xyz/agentty/blob/main/apps/testty/docs/scenarios-yaml.md)
for the file format.

## Snapshots and Reports

<a id="testty-snapshots"></a>

- **Snapshots** compare the screen with a saved baseline, as text or, with
  [VHS](https://github.com/charmbracelet/vhs) installed, as pixels. Run the tests with
  `TUI_TEST_UPDATE=1` to save new baselines. See
  [Snapshots](https://github.com/agentty-xyz/agentty/blob/main/apps/testty/docs/snapshots.md).
- **Reports** save what a Rust test saw at each capture as text, a PNG image, an
  animated GIF, an HTML page, or JUnit XML. `testty run` writes none. See the
  [Proof pipeline](https://github.com/agentty-xyz/agentty/blob/main/apps/testty/docs/proof-pipeline.md).

## Read More

The
[Testty guides](https://github.com/agentty-xyz/agentty/blob/main/apps/testty/docs/README.md)
cover assertions, reusable journeys, and upgrading, and
[docs.rs](https://docs.rs/testty) holds the API reference.
