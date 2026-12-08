//! Host facts that size graph build work: the machine's cores and the build
//! job variables the user started Agentty with.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::num::NonZeroUsize;

use ag_contracts::BUILD_JOB_VARIABLES;

/// Cores and build job variables of the host, read once at startup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BuildHost {
    cores: NonZeroUsize,
    /// Only the variables of [`BUILD_JOB_VARIABLES`]; nothing else of the
    /// user's environment is kept.
    environment: BTreeMap<String, String>,
}

impl BuildHost {
    /// Describes a host with `cores` cores, keeping the build job variables
    /// of the user's `environment`.
    pub(crate) fn new(cores: NonZeroUsize, environment: BTreeMap<String, String>) -> Self {
        let environment = environment
            .into_iter()
            .filter(|(name, _)| BUILD_JOB_VARIABLES.contains(&name.as_str()))
            .collect();

        Self { cores, environment }
    }

    /// Reads this process's available parallelism, one core when it is
    /// unknown, and its build job variables.
    pub(crate) fn from_process() -> Self {
        let cores = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);

        Self::from_lookup(cores, |name| std::env::var_os(name))
    }

    /// Describes a host with `cores` cores whose build job variables
    /// `lookup` returns. A value that is not valid Unicode keeps a
    /// replacement character, so the caps leave it alone.
    fn from_lookup(cores: NonZeroUsize, lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let environment = BUILD_JOB_VARIABLES
            .iter()
            .filter_map(|name| {
                let value = lookup(name)?;

                Some(((*name).to_string(), value.to_string_lossy().into_owned()))
            })
            .collect();

        Self::new(cores, environment)
    }

    /// Returns the number of cores build work may use.
    pub(crate) fn cores(&self) -> NonZeroUsize {
        self.cores
    }

    /// Returns the value build job variable `name` has in the user's
    /// environment.
    pub(crate) fn variable(&self, name: &str) -> Option<String> {
        self.environment.get(name).cloned()
    }
}

#[cfg(test)]
#[path = "build_host_test.rs"]
mod tests;
