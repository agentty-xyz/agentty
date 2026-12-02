//! Delegation modes a benchmark run compares one case in, and the pass
//! counts of each.

/// Variable listing the delegation modes every selected case runs in.
pub(crate) const MODES_ENV: &str = "AGENTTY_BENCHMARK_DELEGATION";

/// How one run uses the experimental `delegate` tool of `agentty run`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DelegationMode {
    /// Without the tool, as runs were before it.
    Off,
    /// With the tool, answered by the run's own model.
    Same,
    /// With the tool, answered by a smaller model of the run's provider.
    Smaller,
}

impl DelegationMode {
    /// Parses the comma-separated modes of [`MODES_ENV`], in the order runs
    /// go through them and without repeats; unset or blank means
    /// [`Self::Off`] alone.
    ///
    /// # Errors
    /// Returns an error naming a mode that is none of `off`, `same`, and
    /// `smaller`.
    pub(crate) fn parse_list(value: Option<&str>) -> Result<Vec<Self>, String> {
        let mut modes = Vec::new();
        for name in value
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            let mode = [Self::Off, Self::Same, Self::Smaller]
                .into_iter()
                .find(|mode| mode.as_str() == name)
                .ok_or_else(|| {
                    format!("{MODES_ENV} names `{name}`; use `off`, `same`, or `smaller`")
                })?;
            if !modes.contains(&mode) {
                modes.push(mode);
            }
        }
        if modes.is_empty() {
            modes.push(Self::Off);
        }

        Ok(modes)
    }

    /// Returns the name [`MODES_ENV`] selects this mode by, which each
    /// record carries as `delegation_mode`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Same => "same",
            Self::Smaller => "smaller",
        }
    }

    /// Returns what a `RUN` line adds for this mode: ` delegation=<mode>`
    /// when [`MODES_ENV`] selects the modes (`compares`), and nothing
    /// otherwise, so the output without the variable stays as it was.
    pub(crate) fn run_label(self, compares: bool) -> String {
        if compares {
            format!(" delegation={}", self.as_str())
        } else {
            String::new()
        }
    }

    /// Returns the model a run in this mode names for delegated questions:
    /// `smaller_model`, the smaller model of the provider of `model`, in
    /// [`Self::Smaller`], and none otherwise.
    ///
    /// # Errors
    /// Returns why a provider cannot run this mode: an agent CLI never
    /// delegates, and [`Self::Smaller`] needs a smaller model than the one
    /// the run is on.
    pub(crate) fn child_model(
        self,
        on_harness: bool,
        model: &str,
        smaller_model: Option<&str>,
    ) -> Result<Option<String>, String> {
        match (self, smaller_model) {
            (Self::Off, _) => Ok(None),
            _ if !on_harness => Err("an agent CLI cannot delegate".to_string()),
            (Self::Same, _) => Ok(None),
            (Self::Smaller, None) => Err("the provider has no smaller catalog model".to_string()),
            (Self::Smaller, Some(smaller)) if smaller == model => Err(format!(
                "the run is already on `{model}`, the provider's smaller model"
            )),
            (Self::Smaller, Some(smaller)) => Ok(Some(smaller.to_string())),
        }
    }

    /// Returns the `agentty run` arguments that select this mode, naming
    /// `child_model` when the mode has one.
    pub(crate) fn run_arguments(self, child_model: Option<&str>) -> Vec<String> {
        let mut arguments = Vec::new();
        if self != Self::Off {
            arguments.push("--delegate".to_string());
        }
        if let Some(child_model) = child_model {
            arguments.extend(["--delegate-model".to_string(), child_model.to_string()]);
        }

        arguments
    }
}

/// Passed and total runs of each delegation mode, in the order their first
/// runs finished.
#[derive(Default)]
pub(crate) struct ModeTally {
    rows: Vec<(DelegationMode, usize, usize)>,
}

impl ModeTally {
    /// Counts one finished run in `mode`.
    pub(crate) fn record(&mut self, mode: DelegationMode, passed: bool) {
        let position = self
            .rows
            .iter()
            .position(|(row_mode, ..)| *row_mode == mode)
            .unwrap_or_else(|| {
                self.rows.push((mode, 0, 0));

                self.rows.len() - 1
            });
        let (_, passed_runs, total_runs) = &mut self.rows[position];
        *passed_runs += usize::from(passed);
        *total_runs += 1;
    }

    /// Returns one `SUMMARY` line for each mode.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|(mode, passed, total)| {
                format!(
                    "SUMMARY delegation={} passed={passed} total={total}",
                    mode.as_str()
                )
            })
            .collect()
    }
}
