//! The `local-sandbox` nextest profile, which the focused hooks select inside
//! Agentty's command sandbox, must only leave out tests that exist, each
//! with a stated reason, and otherwise behave like `local`.

use std::error::Error;
use std::path::Path;
use std::{fs, io};

use regex::Regex;

const NEXTEST_CONFIGURATION: &str = include_str!("../../../.config/nextest.toml");

/// One `or`-joined line of the profile's default filter.
struct Exclusion {
    package: String,
    /// Test binary left out as a whole, if the line names one.
    binary: Option<String>,
    /// Function names of the tests the line leaves out.
    tests: Vec<String>,
}

/// Returns the lines of the `local-sandbox` default filter, which must be
/// `not (` followed by one parenthesized exclusion per line.
fn exclusions() -> Result<Vec<Exclusion>, Box<dyn Error>> {
    let configuration: toml::Value = toml::from_str(NEXTEST_CONFIGURATION)?;
    let filter = configuration["profile"]["local-sandbox"]["default-filter"]
        .as_str()
        .ok_or("default filter")?
        .trim();
    let lines = filter
        .strip_prefix("not (")
        .and_then(|filter| filter.strip_suffix(')'))
        .ok_or("the default filter must be `not (...)`")?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let package = Regex::new(r"package\(=([a-z-]+)\)")?;
    let binary = Regex::new(r"binary\(=([a-z_]+)\)")?;
    let exact = Regex::new(r"test\(=(?:[a-z_]+::)*([a-z0-9_]+)\)")?;
    let alternatives = Regex::new(r"test\(/\^(?:[a-z_]+::)*\(([a-z0-9_|]+)\)\$/\)")?;

    lines
        .map(|line| {
            let line = line.strip_prefix("or ").unwrap_or(line);
            let name = |pattern: &Regex| {
                pattern
                    .captures(line)
                    .map(|captures| captures[1].to_string())
            };
            let tests = name(&exact)
                .into_iter()
                .chain(
                    name(&alternatives)
                        .iter()
                        .flat_map(|names| names.split('|'))
                        .map(str::to_string),
                )
                .collect::<Vec<_>>();
            let exclusion = Exclusion {
                package: name(&package).ok_or_else(|| format!("no package in `{line}`"))?,
                binary: name(&binary),
                tests,
            };
            if exclusion.binary.is_some() == exclusion.tests.is_empty() {
                return Ok(exclusion);
            }

            Err(format!("`{line}` must name one binary or its tests").into())
        })
        .collect()
}

/// Returns whether a Rust source file under `directory` defines `function`.
fn defines(directory: &Path, function: &str) -> io::Result<bool> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let found = if path.is_dir() {
            defines(&path, function)?
        } else {
            path.extension().is_some_and(|extension| extension == "rs")
                && fs::read_to_string(&path)?.contains(&format!("fn {function}("))
        };
        if found {
            return Ok(true);
        }
    }

    Ok(false)
}

#[test]
fn sandbox_profile_leaves_out_only_existing_tests_with_reasons() -> Result<(), Box<dyn Error>> {
    // Arrange
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let reasons = Regex::new(r"(?m)^# \d+\. ")?
        .find_iter(NEXTEST_CONFIGURATION)
        .count();

    // Act
    let exclusions = exclusions()?;

    // Assert
    assert_eq!(
        reasons,
        exclusions.len(),
        "every line of the `local-sandbox` default filter needs its numbered reason"
    );
    for exclusion in &exclusions {
        let package = crates.join(&exclusion.package);
        if let Some(binary) = &exclusion.binary {
            assert!(
                package.join("tests").join(format!("{binary}.rs")).is_file(),
                "{} has no `{binary}` test binary",
                exclusion.package
            );
        }
        for test in &exclusion.tests {
            assert!(
                defines(&package, test)?,
                "{} has no test `{test}`; update `.config/nextest.toml`",
                exclusion.package
            );
        }
    }

    Ok(())
}

#[test]
fn sandbox_profile_otherwise_runs_as_the_local_profile() -> Result<(), Box<dyn Error>> {
    // Arrange, Act
    let configuration: toml::Value = toml::from_str(NEXTEST_CONFIGURATION)?;
    let profile = &configuration["profile"]["local-sandbox"];

    // Assert
    assert_eq!(profile["inherits"].as_str(), Some("local"));
    assert_eq!(
        profile["junit"]["path"].as_str(),
        Some("../local/junit.xml"),
        "the timing report stays where the `local` profile writes it"
    );
    assert_eq!(
        profile
            .as_table()
            .ok_or("profile table")?
            .keys()
            .collect::<Vec<_>>(),
        ["default-filter", "inherits", "junit"]
    );
    assert!(
        configuration["profile"]["local"]
            .get("default-filter")
            .is_none()
    );

    Ok(())
}
