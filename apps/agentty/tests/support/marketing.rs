//! Marketing recordings: the README and landing-page `demo`, and the
//! `sessions` and `tab_tour` feature GIFs.
//!
//! The `showcase` target records them from hand-written VHS tapes, and the e2e
//! suite checks that they are fresh. Both read this module, so the recording
//! and its check cannot drift apart: each [`Asset`] scripts its journey once
//! as [`Step`]s and seeds its own isolated [`Stage`]. [`Asset::tape`] renders
//! the steps for VHS, and [`Asset::proof`] replays the same keys in a PTY and
//! captures the screens its [`Step::Capture`] points name.
//!
//! The proof's hash is testty's feature-GIF hash over those captures and the
//! asset's [`Canvas`], the hash a `FeatureTest` sidecar records. The generator
//! writes it to the `.{name}.hash` sidecar beside the GIF it records, so a UI,
//! journey, seed, or canvas change stales the committed GIF exactly as it
//! stales a feature GIF.

#[path = "marketing/demo.rs"]
mod demo;
#[path = "marketing/tour.rs"]
mod tour;

use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin;
use testty::assertion;
use testty::feature::{compute_gif_hash, hash_sidecar_path};
use testty::proof::report::ProofReport;
use testty::scenario::Scenario;
use testty::session::PtySessionBuilder;
use testty::vhs::VhsTapeSettings;

use crate::clock::{
    PINNED_CLOCK_ENV_VAR, PINNED_CLOCK_UNIX_SECONDS, PINNED_CLOCK_UTC_OFFSET_ENV_VAR,
    PINNED_CLOCK_UTC_OFFSET_SECONDS,
};
use crate::isolation::{
    HARNESS_PROVIDER_ENV, HOST_ENV, PINNED_DISPLAY_VERSION_ENV_VAR, session_worktree_redaction,
};

/// Result type shared by the marketing recordings.
pub(crate) type MarketingResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// One marketing recording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Asset {
    /// The README and landing-page hero, `docs/site/static/demo/demo.gif`.
    Demo,
    /// The `sessions` feature GIF: the Sessions tab with populated data.
    Sessions,
    /// The `tab_tour` feature GIF: a cycle through every tab.
    TabTour,
}

impl Asset {
    /// Every marketing recording.
    pub(crate) const ALL: [Self; 3] = [Self::Demo, Self::Sessions, Self::TabTour];

    /// Returns the asset's name: its GIF stem and the name
    /// `AGENTTY_MARKETING_ASSETS` selects it by.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Demo => "demo",
            Self::Sessions => "sessions",
            Self::TabTour => "tab_tour",
        }
    }

    /// Returns the published GIF.
    pub(crate) fn gif_path(self) -> PathBuf {
        self.output_dir().join(format!("{}.gif", self.name()))
    }

    /// Returns the freshness sidecar beside the GIF, named as a feature GIF's
    /// sidecar is.
    pub(crate) fn hash_path(self) -> PathBuf {
        hash_sidecar_path(&self.output_dir(), self.name())
    }

    /// Returns the VHS canvas the asset records on.
    pub(crate) fn canvas(self) -> &'static Canvas {
        match self {
            Self::Demo => &demo::CANVAS,
            Self::Sessions | Self::TabTour => &tour::CANVAS,
        }
    }

    /// Seeds a fresh, isolated stage for one recording or proof.
    ///
    /// # Errors
    ///
    /// Returns an error when a directory, stub, Git repository, or database
    /// seed cannot be created.
    pub(crate) async fn stage(self) -> MarketingResult<Stage> {
        match self {
            Self::Demo => demo::stage().await,
            Self::Sessions | Self::TabTour => tour::stage().await,
        }
    }

    /// Returns the VHS tape that records the asset on `stage`.
    ///
    /// The tape holds every command after the canvas settings and the
    /// `Output` line, which the generator writes. A hidden preamble exports
    /// the stage's environment and changes to its working directory; the
    /// recording then types `agentty`, plays the asset's steps, and quits
    /// out of sight.
    pub(crate) fn tape(self, stage: &Stage) -> String {
        let exports = stage
            .env()
            .into_iter()
            .map(|(key, value)| format!("{key}='{value}'"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut tape = format!(
            "Set Shell \"bash\"\nSet TypingSpeed 0\n\nHide\nType \"export \
             {exports}\"\nEnter\nSleep 200ms\nType \"unset NO_COLOR\"\nEnter\nSleep 200ms\nType \
             \"cd '{}'\"\nEnter\nSleep 200ms\nType \"clear\"\nEnter\nSleep 200ms\nSet TypingSpeed \
             55ms\nShow\n\nSleep 600ms\nType \"agentty\"\nSleep 400ms\nEnter\n",
            stage.workdir.display()
        );
        for step in self.steps() {
            step.write_tape(&mut tape);
        }
        tape.push_str("\nHide\nType \"q\"\nSleep 1s\n");

        tape
    }

    /// Replays the asset's steps in a PTY on a fresh stage and returns the
    /// freshness hash with the captures it covers.
    ///
    /// The proof runs the built `agentty` directly in a terminal of about the
    /// recording's size, with colors on and the status-bar version pinned.
    /// Generated session worktree names are redacted from the hash.
    ///
    /// # Errors
    ///
    /// Returns an error when the stage cannot be seeded or a step fails,
    /// such as a capture whose text never renders.
    pub(crate) async fn proof(self) -> MarketingResult<(u64, ProofReport)> {
        let stage = self.stage().await?;
        let (cols, rows) = self.terminal_size();
        let builder = stage
            .env()
            .into_iter()
            .fold(
                PtySessionBuilder::new(cargo_bin("agentty"))
                    .size(cols, rows)
                    .workdir(&stage.workdir),
                |builder, (key, value)| builder.env(key, value),
            )
            .env("NO_COLOR", "")
            .env(PINNED_DISPLAY_VERSION_ENV_VAR, "1");
        let scenario = self
            .steps()
            .iter()
            .fold(Scenario::new(self.name()), |scenario, step| {
                step.add_to_proof(scenario)
            });
        let (_, report) =
            tokio::task::spawn_blocking(move || scenario.run_with_proof(builder)).await??;
        drop(stage);
        let hash = compute_gif_hash(
            &report,
            &[session_worktree_redaction()],
            &self.canvas().hash_settings(),
        );

        Ok((hash, report))
    }

    /// Returns the asset's scripted journey after `agentty` starts.
    fn steps(self) -> &'static [Step] {
        match self {
            Self::Demo => demo::STEPS,
            Self::Sessions => tour::SESSIONS_STEPS,
            Self::TabTour => tour::TAB_TOUR_STEPS,
        }
    }

    /// Returns the proof's terminal columns and rows, about what the
    /// asset's canvas fits.
    fn terminal_size(self) -> (u16, u16) {
        match self {
            Self::Demo => demo::TERMINAL_SIZE,
            Self::Sessions | Self::TabTour => tour::TERMINAL_SIZE,
        }
    }

    /// Returns the directory the GIF, sidecar, and poster live in.
    fn output_dir(self) -> PathBuf {
        let site_static = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/site/static");

        match self {
            Self::Demo => site_static.join("demo"),
            Self::Sessions | Self::TabTour => site_static.join("features"),
        }
    }
}

/// A VHS theme with the background VHS pads its frames with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Theme {
    /// The theme's `background` in VHS's `themes.json`.
    pub(crate) background: &'static str,
    /// Name VHS knows the theme by.
    pub(crate) name: &'static str,
}

/// The `Dracula` theme of the marketing demo.
pub(crate) const DRACULA: Theme = Theme {
    background: "#1e1f29",
    name: "Dracula",
};

/// The `OneDark` theme of the feature recordings.
pub(crate) const ONE_DARK: Theme = Theme {
    background: "#1e2127",
    name: "OneDark",
};

/// The VHS settings that shape a recording's frames, shared by its tape,
/// its GIF encode, and its freshness hash.
#[derive(Debug)]
pub(crate) struct Canvas {
    /// Terminal font size in points.
    pub(crate) font_size: u16,
    /// Frames VHS captures per second.
    pub(crate) framerate: u16,
    /// GIF height in pixels, padding included.
    pub(crate) height: u16,
    /// Theme-colored border around the terminal, in pixels.
    pub(crate) padding: u16,
    /// Terminal colors and the padding's background.
    pub(crate) theme: Theme,
    /// GIF width in pixels, padding included.
    pub(crate) width: u16,
}

impl Canvas {
    /// Returns the canvas as the testty settings the freshness hash covers.
    fn hash_settings(&self) -> VhsTapeSettings {
        VhsTapeSettings {
            font_size: self.font_size,
            framerate: self.framerate,
            height: self.height,
            padding: self.padding,
            theme: self.theme.name.to_string(),
            width: self.width,
        }
    }
}

/// One scripted moment of a marketing journey.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    /// Proof only: waits until the screen settles, then captures it under
    /// the label. The recording shows the same moment through its sleeps.
    Capture(&'static str, Settle),
    /// Presses a key VHS and testty both name, such as `Enter`, `Tab`, or
    /// `Down`.
    Key(&'static str),
    /// Recording only: pauses for the given milliseconds. The proof waits at
    /// its captures instead, so host speed cannot change what it captures.
    Sleep(u32),
    /// Types the text.
    Type(&'static str),
}

impl Step {
    /// Appends the step's VHS command, if it has one, to `tape`.
    fn write_tape(self, tape: &mut String) {
        let _ = match self {
            Self::Capture(..) => Ok(()),
            Self::Key(key) => writeln!(tape, "{key}"),
            Self::Sleep(milliseconds) => writeln!(tape, "Sleep {milliseconds}ms"),
            Self::Type(text) => writeln!(tape, "Type \"{text}\""),
        };
    }

    /// Appends the step's PTY actions, if it has any, to `scenario`.
    fn add_to_proof(self, scenario: Scenario) -> Scenario {
        match self {
            Self::Capture(label, settle) => {
                settle.add_to_proof(scenario).capture_labeled(label, label)
            }
            Self::Key(key) => scenario.press_key(key),
            Self::Sleep(_) => scenario,
            Self::Type(text) => scenario.write_text(text),
        }
    }
}

/// What a [`Step::Capture`] waits for before capturing. Every variant ends
/// with a frame that stops changing.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Settle {
    /// A frame that stops changing.
    Stable,
    /// The startup screen with every agent CLI version check finished.
    Startup,
    /// Every listed text. Use it where the screen waits on background work,
    /// such as a Git status check or an agent reply.
    Text(&'static [&'static str]),
}

impl Settle {
    /// Label the Projects tab shows while an agent CLI version check runs.
    const CLI_VERSION_LOADING: &str = "updating...";
    /// How often a capture polls for a finished version check.
    const POLL: Duration = Duration::from_millis(50);
    /// How long a frame must stay unchanged to count as settled.
    const STABLE_MS: u32 = 300;
    /// How long a capture waits for its texts or a settled frame.
    const TIMEOUT_MS: u32 = 15_000;

    /// Appends the waits that settle the screen to `scenario`.
    fn add_to_proof(self, scenario: Scenario) -> Scenario {
        let scenario = match self {
            Self::Stable => scenario,
            Self::Startup => scenario
                .wait_for_text("Agentty", Self::TIMEOUT_MS)
                .eventually(
                    Duration::from_millis(u64::from(Self::TIMEOUT_MS)),
                    Self::POLL,
                    |frame| assertion::match_not_visible(frame, Self::CLI_VERSION_LOADING),
                ),
            Self::Text(needles) => needles.iter().fold(scenario, |scenario, needle| {
                scenario.wait_for_text(*needle, Self::TIMEOUT_MS)
            }),
        };

        scenario.wait_for_stable_frame(Self::STABLE_MS, Self::TIMEOUT_MS)
    }
}

/// An isolated environment one recording or proof runs in.
///
/// Every path the UI paints lives below `home`, so it renders home-collapsed
/// (`~/opencloudtool`) and the same screen paints the same text on every
/// host, whatever its temporary directory.
pub(crate) struct Stage {
    /// Directory exported as `AGENTTY_ROOT`.
    agentty_root: PathBuf,
    /// Directory exported as `HOME`.
    home: PathBuf,
    /// Directory of stub executables, first on `PATH`.
    stub_bin: PathBuf,
    /// Project directory Agentty starts in, a Git repository on `main`.
    workdir: PathBuf,
    /// Keeps the stage's directories until the stage is dropped.
    _root: tempfile::TempDir,
}

impl Stage {
    /// Host tools the stage links into `stub_bin`, its only `PATH` entry:
    /// Agentty runs `git`, the agent stubs run `sed` and `sleep`, and the
    /// recording's hidden preamble runs `clear`.
    const HOST_TOOLS: [&str; 4] = ["clear", "git", "sed", "sleep"];

    /// Creates the stage's directories, links the built `agentty` into
    /// `stub_bin`, and initializes `workdir` with an empty commit on `main`.
    ///
    /// `PATH` holds only `stub_bin`, with the few host tools the stage needs
    /// linked into it. Failing `curl` and `npm` stubs keep the startup
    /// update check off the network, so the npm registry cannot add an
    /// update notice, and a failing `ps` stub keeps host CPU and memory out
    /// of the status bar, as it does for every `FeatureTest` run.
    ///
    /// # Errors
    ///
    /// Returns an error when a directory, the link, or a Git command fails.
    fn new() -> MarketingResult<Self> {
        let root = tempfile::TempDir::new()?;
        // Agentty registers its physical working directory, and collapses it
        // only when `HOME` is spelled the same way.
        let root_path = root.path().canonicalize()?;
        let home = root_path.join("home");
        let stage = Self {
            agentty_root: home.join(".agentty"),
            stub_bin: root_path.join("stub-bin"),
            workdir: home.join("opencloudtool"),
            home,
            _root: root,
        };
        for directory in [&stage.agentty_root, &stage.stub_bin, &stage.workdir] {
            std::fs::create_dir_all(directory)?;
        }
        std::os::unix::fs::symlink(cargo_bin("agentty"), stage.stub_bin.join("agentty"))?;
        for arguments in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "demo@example.com"],
            &["config", "user.name", "Demo"],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            stage.git(&stage.workdir, arguments)?;
        }
        for tool in Self::HOST_TOOLS {
            stage.link_host_tool(tool)?;
        }
        for name in ["curl", "npm", "ps"] {
            stage.install_stub(name, "#!/bin/sh\nexit 1\n")?;
        }

        Ok(stage)
    }

    /// Links the host's `name`, found on this process's `PATH`, into
    /// `stub_bin`.
    ///
    /// # Errors
    ///
    /// Returns an error when `name` is not on `PATH` or cannot be linked.
    fn link_host_tool(&self, name: &str) -> MarketingResult {
        let host_path = std::env::var_os("PATH").unwrap_or_default();
        let tool = std::env::split_paths(&host_path)
            .map(|directory| directory.join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| format!("{name} is not on PATH"))?;
        std::os::unix::fs::symlink(tool, self.stub_bin.join(name))?;

        Ok(())
    }

    /// Runs Git in `directory` without the host's Git configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when Git cannot start or fails.
    fn git(&self, directory: &Path, arguments: &[&str]) -> MarketingResult {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(format!("git {} failed with {status}", arguments.join(" ")).into());
        }

        Ok(())
    }

    /// Writes an executable stub named `name` into `stub_bin`.
    ///
    /// # Errors
    ///
    /// Returns an error when the stub cannot be written.
    fn install_stub(&self, name: &str, script: &str) -> MarketingResult {
        let path = self.stub_bin.join(name);
        std::fs::write(&path, script)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750))?;

        Ok(())
    }

    /// Runs every agent CLI stub once before Agentty starts.
    ///
    /// A host can scan a new executable on its first run, which can push
    /// Agentty's two-second version check past its deadline and paint
    /// `version unknown` instead of the stub's version.
    ///
    /// # Errors
    ///
    /// Returns an error when a stub cannot run or fails `--version`.
    fn warm_agent_stubs(&self) -> MarketingResult {
        for name in ["agy", "claude", "codex"] {
            let status = Command::new(self.stub_bin.join(name))
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(format!("the {name} stub failed `--version` with {status}").into());
            }
        }

        Ok(())
    }

    /// Returns the environment the recording exports and the proof sets.
    ///
    /// Besides the stage's directories, it pins the wall clock and blanks the
    /// host variables that could change what Agentty shows.
    fn env(&self) -> Vec<(&'static str, String)> {
        let path = self.stub_bin.display().to_string();
        let mut env = vec![
            ("AGENTTY_ROOT", self.agentty_root.display().to_string()),
            (
                "GIT_CONFIG_GLOBAL",
                self.home.join(".gitconfig").display().to_string(),
            ),
            ("HOME", self.home.display().to_string()),
            ("PATH", path),
            (PINNED_CLOCK_ENV_VAR, PINNED_CLOCK_UNIX_SECONDS.to_string()),
            (
                PINNED_CLOCK_UTC_OFFSET_ENV_VAR,
                PINNED_CLOCK_UTC_OFFSET_SECONDS.to_string(),
            ),
            ("TMUX", String::new()),
            (
                "XDG_CONFIG_HOME",
                self.home.join(".config").display().to_string(),
            ),
        ];
        env.extend(
            HARNESS_PROVIDER_ENV
                .iter()
                .chain(&HOST_ENV)
                .map(|(key, value)| (*key, (*value).to_string())),
        );

        env
    }
}
