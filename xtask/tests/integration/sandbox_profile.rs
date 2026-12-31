//! The `local-sandbox` nextest profile, which the focused hooks select inside
//! Agentty's command sandbox, must only leave out tests that exist where its
//! filter names them, each with a stated reason, and otherwise behave like
//! `local`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

const NEXTEST_CONFIGURATION: &str = include_str!("../../../.config/nextest.toml");

/// What one line of the profile's default filter leaves out of a test
/// binary.
enum Tests {
    /// Every test of the binary.
    All,
    /// The tests of these top-level modules.
    Modules(Vec<String>),
    /// The tests under the module at this path.
    Under(Vec<String>),
    /// These test functions of the module at this path.
    Named {
        module: Vec<String>,
        functions: Vec<String>,
    },
}

/// One `or`-joined line of the profile's default filter.
struct Exclusion {
    package: String,
    /// Integration test binary, or `None` for the package's library.
    binary: Option<String>,
    tests: Tests,
}

impl Exclusion {
    /// Parses `line`, which must be exactly one of the accepted shapes:
    /// a package with a whole binary, or a package, an optional binary, and
    /// one test clause naming an exact test, alternatives in one module,
    /// top-level modules, or everything under one module.
    fn parse(line: &str) -> Result<Self, Box<dyn Error>> {
        let shape = Regex::new(
            r"^\(package\(=([a-z-]+)\)(?: and binary\(=([a-z_]+)\))?(?: and test\((.+)\))?\)$",
        )?;
        let exact = Regex::new(r"^=((?:[a-z0-9_]+::)+)([a-z0-9_]+)$")?;
        let alternatives = Regex::new(r"^/\^((?:[a-z0-9_]+::)+)\(([a-z0-9_|]+)\)\$/$")?;
        let modules = Regex::new(r"^/\^\(([a-z0-9_|]+)\)::/$")?;
        let under = Regex::new(r"^/\^((?:[a-z0-9_]+::)+)/$")?;
        let unsupported = || format!("unsupported filter line `{line}`");
        let captures = shape.captures(line).ok_or_else(unsupported)?;
        let binary = captures.get(2).map(|binary| binary.as_str().to_string());
        let split = |names: &str, separator: &str| {
            names
                .split(separator)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let tests = match captures.get(3).map(|clause| clause.as_str()) {
            None if binary.is_some() => Tests::All,
            None => return Err(unsupported().into()),
            Some(clause) => {
                if let Some(named) = exact.captures(clause).or(alternatives.captures(clause)) {
                    Tests::Named {
                        module: split(&named[1], "::"),
                        functions: split(&named[2], "|"),
                    }
                } else if let (Some(listed), Some(_)) = (modules.captures(clause), &binary) {
                    Tests::Modules(split(&listed[1], "|"))
                } else if let Some(path) = under.captures(clause) {
                    Tests::Under(split(&path[1], "::"))
                } else {
                    return Err(unsupported().into());
                }
            }
        };

        Ok(Self {
            package: captures[1].to_string(),
            binary,
            tests,
        })
    }

    /// Returns the source file of the binary's root module.
    fn root(&self, crates: &Path) -> Result<PathBuf, Box<dyn Error>> {
        // Binaries are in `apps` and libraries in `crates`, each in a
        // directory that need not match its package name, and repository
        // tooling is a sibling of `crates`, not a member of it.
        let package = [crates.to_path_buf(), crates.with_file_name("apps")]
            .iter()
            .filter_map(|group| fs::read_dir(group).ok())
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|directory| package_name(directory).as_deref() == Some(self.package.as_str()))
            .unwrap_or_else(|| crates.with_file_name(&self.package));
        let candidates = match &self.binary {
            Some(binary) => vec![
                package.join("tests").join(format!("{binary}.rs")),
                package.join("tests").join(binary).join("main.rs"),
            ],
            None => vec![package.join("src/lib.rs")],
        };

        candidates
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| format!("{} has no such test binary", self.package).into())
    }
}

/// Returns the package name that the manifest in `directory` declares, or
/// `None` when it has no manifest.
fn package_name(directory: &Path) -> Option<String> {
    let manifest: toml::Value =
        toml::from_str(&fs::read_to_string(directory.join("Cargo.toml")).ok()?).ok()?;

    manifest
        .get("package")?
        .get("name")?
        .as_str()
        .map(str::to_string)
}

/// Returns the lines of the `local-sandbox` default filter, which must be
/// `not (` followed by one parenthesized exclusion per line.
fn exclusions(configuration: &str) -> Result<Vec<Exclusion>, Box<dyn Error>> {
    let configuration: toml::Value = toml::from_str(configuration)?;
    configuration["profile"]["local-sandbox"]["default-filter"]
        .as_str()
        .ok_or("default filter")?
        .trim()
        .strip_prefix("not (")
        .and_then(|filter| filter.strip_suffix(')'))
        .ok_or("the default filter must be `not (...)`")?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .enumerate()
        .map(|(index, line)| match (index, line.strip_prefix("or ")) {
            (0, None) => Exclusion::parse(line),
            (_, Some(line)) if index > 0 => Exclusion::parse(line),
            _ => Err(format!("filter lines must be joined by `or`: `{line}`").into()),
        })
        .collect()
}

/// Returns the source file of the module `name` declared in `file`, as the
/// compiler resolves it: `file` itself for an inline module, the file a
/// `#[path]` attribute names, or the module's default location.
fn module_file(file: &Path, name: &str) -> Result<PathBuf, Box<dyn Error>> {
    let source = fs::read_to_string(file)?;
    let directory = file.parent().ok_or("module directory")?;
    let visibility = r"(?:pub(?:\([a-z]+\))? )?";
    let with_path = Regex::new(&format!(
        r#"(?m)^\s*#\[path = "([^"]+)"\]\n\s*{visibility}mod {name};"#
    ))?;
    if let Some(captures) = with_path.captures(&source) {
        return Ok(directory.join(&captures[1]));
    }
    if Regex::new(&format!(r"(?m)^\s*{visibility}mod {name} \{{"))?.is_match(&source) {
        return Ok(file.to_path_buf());
    }
    if !Regex::new(&format!(r"(?m)^\s*{visibility}mod {name};"))?.is_match(&source) {
        return Err(format!("{} declares no module `{name}`", file.display()).into());
    }
    let stem = file.file_stem().and_then(|stem| stem.to_str());
    let children = match stem {
        Some("lib" | "main" | "mod") => directory.to_path_buf(),
        Some(stem) => directory.join(stem),
        None => return Err("module file name".into()),
    };

    [
        children.join(format!("{name}.rs")),
        children.join(name).join("mod.rs"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or_else(|| format!("module `{name}` of {} has no file", file.display()).into())
}

/// Checks that everything `exclusion` names exists under `crates`.
fn check(exclusion: &Exclusion, crates: &Path) -> Result<(), Box<dyn Error>> {
    let root = exclusion.root(crates)?;
    match &exclusion.tests {
        Tests::All => {}
        Tests::Modules(modules) => {
            for module in modules {
                module_file(&root, module)?;
            }
        }
        Tests::Under(module) => {
            module
                .iter()
                .try_fold(root, |file, name| module_file(&file, name))?;
        }
        Tests::Named { module, functions } => {
            let file = module
                .iter()
                .try_fold(root, |file, name| module_file(&file, name))?;
            let source = fs::read_to_string(&file)?;
            for function in functions {
                if !source.contains(&format!("fn {function}(")) {
                    return Err(format!("{} has no test `{function}`", file.display()).into());
                }
            }
        }
    }

    Ok(())
}

/// Returns the configuration with `filter` as the profile's default filter.
fn configuration_with(filter: &str) -> String {
    format!("[profile.local-sandbox]\ndefault-filter = '''\nnot (\n{filter}\n)\n'''\n")
}

#[test]
fn sandbox_profile_leaves_out_only_existing_tests_with_reasons() -> Result<(), Box<dyn Error>> {
    // Arrange
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates");
    let reasons = Regex::new(r"(?m)^# \d+\. ")?
        .find_iter(NEXTEST_CONFIGURATION)
        .count();

    // Act
    let exclusions = exclusions(NEXTEST_CONFIGURATION)?;

    // Assert
    assert_eq!(
        reasons,
        exclusions.len(),
        "every line of the `local-sandbox` default filter needs its numbered reason"
    );
    for exclusion in &exclusions {
        check(exclusion, &crates)
            .map_err(|error| format!("update `.config/nextest.toml`: {error}"))?;
    }

    Ok(())
}

#[test]
fn sandbox_profile_guard_rejects_stale_and_unsupported_filter_lines() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates");
    let stale = [
        // A renamed test, a moved module, and missing binaries and modules.
        "(package(=xtask) and binary(=sandbox_profile) and \
         test(=tests::sandbox_profile_was_renamed))",
        "(package(=ag-harness) and \
         test(=execution::moved::tests::host_caches_refuse_homes_credentials_programs_and_other_grants))",
        "(package(=ag-harness) and test(=execution::native::tests::no_such_test))",
        "(package(=ag-harness) and binary(=no_such_binary))",
        "(package(=ag-harness) and binary(=sandbox) and test(/^(access|no_such_module)::/))",
        "(package(=ag-sync) and test(/^store::postgres::no_such_module::/))",
    ];
    let unsupported = [
        // Extra clauses, unanchored patterns, and lines that name no test.
        "(package(=ag-harness) and binary(=sandbox)) or package(=ag-sync)",
        "(package(=ag-harness) and binary(=sandbox) and not test(=a::b))",
        "(package(=ag-harness) and test(grant_adds))",
        "(package(=ag-harness) and test(/sandbox::tests::(a|b)/))",
        "(package(=ag-harness) and test(/^(execution)::/))",
        "(package(=ag-harness))",
        "package(=ag-harness) and binary(=sandbox)",
    ];

    // Act, Assert
    for line in stale {
        let parsed = exclusions(&configuration_with(line))?;
        assert_eq!(parsed.len(), 1);
        assert!(check(&parsed[0], &crates).is_err(), "{line}");
    }
    for line in unsupported {
        assert!(exclusions(&configuration_with(line)).is_err(), "{line}");
    }
    let unjoined =
        "(package(=ag-harness) and binary(=sandbox))\n(package(=ag-release) and binary(=release))";
    assert!(exclusions(&configuration_with(unjoined)).is_err());
    let joined_first = "or (package(=ag-harness) and binary(=sandbox))";
    assert!(exclusions(&configuration_with(joined_first)).is_err());
    let present = "(package(=ag-harness) and \
                   test(=execution::native::tests::host_caches_refuse_homes_credentials_programs_and_other_grants))";
    check(&exclusions(&configuration_with(present))?[0], &crates)?;
    let under = "(package(=ag-sync) and test(/^store::postgres::tests::contract_test::/))";
    check(&exclusions(&configuration_with(under))?[0], &crates)?;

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
