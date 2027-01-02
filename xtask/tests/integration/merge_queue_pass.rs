//! A run on `main` may leave checks out only for a job that the merge queue ran
//! in full on the same commit, and only the checks that depend on nothing but
//! the tree. The lookup itself is tested beside its action.

use std::error::Error;

use serde_yaml_ng::Value as Yaml;

const LOOKUP: &str = "$/.github/actions/merge-queue-pass";
const POSTSUBMIT: &str = include_str!("../../../.github/workflows/postsubmit.yml");
const PRESUBMIT: &str = include_str!("../../../.github/workflows/presubmit.yml");
const RELEASE_CHECKS: &str = include_str!("../../../.github/workflows/release-checks.yml");
const SANDBOX: &str = include_str!("../../../.github/workflows/harness-sandbox.yml");
const VALIDATION: &str = include_str!("../../../.github/workflows/workspace-validation.yml");

/// Returns the steps of `job` in `workflow`.
fn steps<'workflow>(
    workflow: &'workflow Yaml,
    job: &str,
) -> Result<&'workflow Vec<Yaml>, Box<dyn Error>> {
    Ok(workflow["jobs"][job]["steps"]
        .as_sequence()
        .ok_or_else(|| format!("{job} has no steps"))?)
}

/// Returns the names of the steps whose condition contains `text`.
fn steps_with_condition<'step>(steps: &'step [Yaml], text: &str) -> Vec<&'step str> {
    steps
        .iter()
        .filter(|step| {
            step["if"]
                .as_str()
                .is_some_and(|value| value.contains(text))
        })
        .filter_map(|step| step["name"].as_str())
        .collect()
}

#[test]
fn each_lookup_names_a_job_that_the_merge_queue_runs() -> Result<(), Box<dyn Error>> {
    // Arrange
    let postsubmit: Yaml = serde_yaml_ng::from_str(POSTSUBMIT)?;
    let presubmit: Yaml = serde_yaml_ng::from_str(PRESUBMIT)?;
    let sandbox: Yaml = serde_yaml_ng::from_str(SANDBOX)?;
    let validation: Yaml = serde_yaml_ng::from_str(VALIDATION)?;
    let name = |value: &Yaml| value["name"].as_str().map(str::to_string).ok_or("job name");
    let validation_name = format!(
        "{} / {}",
        name(&presubmit["jobs"]["validate"])?,
        name(&validation["jobs"]["validate"])?
    );

    for (workflow, file, source, expected) in [
        (
            &postsubmit,
            "presubmit.yml",
            &presubmit,
            vec![("validate", validation_name)],
        ),
        (
            &sandbox,
            "harness-sandbox.yml",
            &sandbox,
            vec![
                ("native", name(&sandbox["jobs"]["native"])?),
                ("minimal", name(&sandbox["jobs"]["minimal"])?),
            ],
        ),
    ] {
        // Act
        let lookups = steps(workflow, "merge-queue")?
            .iter()
            .filter(|step| !step["uses"].is_null())
            .map(|step| {
                (
                    step["uses"].as_str(),
                    step["with"]["workflow"].as_str(),
                    step["id"].as_str(),
                    step["with"]["job"].as_str(),
                )
            })
            .collect::<Vec<_>>();

        // Assert
        let expected = expected
            .iter()
            .map(|(id, job)| (Some(LOOKUP), Some(file), Some(*id), Some(job.as_str())))
            .collect::<Vec<_>>();
        assert_eq!(lookups, expected);
        assert_eq!(
            workflow["jobs"]["merge-queue"]["permissions"],
            serde_yaml_ng::from_str::<Yaml>("{actions: read, contents: read}")?
        );
        for (_, _, id, _) in lookups {
            let id = id.ok_or("lookup id")?;
            assert_eq!(
                workflow["jobs"]["merge-queue"]["outputs"][id].as_str(),
                Some(format!("${{{{ steps.{id}.outputs.url }}}}").as_str())
            );
        }
        assert!(!source["on"]["merge_group"].is_null(), "{file}");
    }

    Ok(())
}

#[test]
fn only_main_reuses_workspace_checks_and_calls_them_as_the_queue_does() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let postsubmit: Yaml = serde_yaml_ng::from_str(POSTSUBMIT)?;
    let presubmit: Yaml = serde_yaml_ng::from_str(PRESUBMIT)?;

    // Act
    let main = &postsubmit["jobs"]["validate"];
    let queue = &presubmit["jobs"]["validate"];
    let mut main_inputs = main["with"].as_mapping().ok_or("inputs")?.clone();
    let passed_job = main_inputs.remove("passed-job").ok_or("passed job")?;

    // Assert
    assert_eq!(
        passed_job.as_str(),
        Some("${{ needs.merge-queue.outputs.validate }}")
    );
    assert_eq!(main["uses"], queue["uses"]);
    assert_eq!(Some(&main_inputs), queue["with"].as_mapping());
    // The checks still run when the lookup job fails.
    assert_eq!(main["needs"].as_str(), Some("merge-queue"));
    assert_eq!(main["if"].as_str(), Some("${{ !cancelled() }}"));
    assert!(!RELEASE_CHECKS.contains("passed-job"));

    Ok(())
}

#[test]
fn workspace_checks_leave_out_only_what_depends_on_the_tree() -> Result<(), Box<dyn Error>> {
    // Arrange
    let validation: Yaml = serde_yaml_ng::from_str(VALIDATION)?;

    // Act
    let steps = steps(&validation, "validate")?;
    let left_out = steps_with_condition(steps, "steps.reuse.outcome != 'success'");
    let added = steps_with_condition(steps, "steps.reuse.outcome == 'success'");
    let reuse = steps
        .iter()
        .find(|step| step["id"].as_str() == Some("reuse"))
        .ok_or("reuse step")?;

    // Assert
    assert_eq!(
        left_out,
        [
            "Default validation hooks",
            "Public API snapshots",
            "Unused dependency check"
        ]
    );
    assert_eq!(added, ["Migration edits"]);
    assert_eq!(
        reuse["if"].as_str(),
        Some(
            "${{ inputs['passed-job'] != '' && steps.rust-setup.outputs.exact-cache-hit == 'true' \
             }}"
        )
    );

    Ok(())
}

#[test]
fn sandbox_jobs_reuse_a_pass_only_on_a_push() -> Result<(), Box<dyn Error>> {
    // Arrange
    let sandbox: Yaml = serde_yaml_ng::from_str(SANDBOX)?;

    // Act
    let lookup = &sandbox["jobs"]["merge-queue"];
    let minimal = steps(&sandbox, "minimal")?;
    let reuse = minimal
        .iter()
        .position(|step| step["id"].as_str() == Some("reuse"))
        .ok_or("reuse step")?;

    // Assert
    assert_eq!(
        lookup["if"].as_str(),
        Some("${{ github.event_name == 'push' }}")
    );
    // The daily run saves the macOS Rust cache that such a push does not.
    assert!(!sandbox["on"]["schedule"].is_null());
    assert_eq!(
        minimal[reuse]["if"].as_str(),
        Some(
            "${{ needs.merge-queue.outputs.minimal != '' && \
             steps.rust-setup.outputs.exact-cache-hit == 'true' }}"
        )
    );
    assert_eq!(
        steps_with_condition(minimal, "steps.reuse.outcome != 'success'").len(),
        minimal.len() - reuse - 1,
        "every step after the reuse is left out"
    );

    Ok(())
}
