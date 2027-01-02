//! A check that the `main` ruleset can require must report on every pull
//! request and merge queue run: GitHub waits for a job that never starts, and
//! takes a skipped job as passed.

use std::error::Error;

use serde_yaml_ng::Value as Yaml;

const SANDBOX_WORKFLOW: &str = include_str!("../../../.github/workflows/harness-sandbox.yml");
const PRESUBMIT_WORKFLOW: &str = include_str!("../../../.github/workflows/presubmit.yml");

/// Returns the only job of `workflow` whose check is called `name`.
fn job<'workflow>(
    workflow: &'workflow Yaml,
    name: &str,
) -> Result<&'workflow Yaml, Box<dyn Error>> {
    let jobs = workflow["jobs"]
        .as_mapping()
        .ok_or("jobs")?
        .values()
        .filter(|job| job["name"].as_str() == Some(name))
        .collect::<Vec<_>>();
    let [job] = jobs[..] else {
        return Err(format!("{} jobs are named {name}", jobs.len()).into());
    };

    Ok(job)
}

#[test]
fn both_checks_start_on_every_pull_request_and_queue_run() -> Result<(), Box<dyn Error>> {
    for (source, name, condition) in [
        (
            SANDBOX_WORKFLOW,
            "ag-harness without default features",
            // `!cancelled()` starts the job when the job it needs fails.
            Some("${{ !cancelled() && github.event_name != 'schedule' }}"),
        ),
        (PRESUBMIT_WORKFLOW, "Sync server image", None),
    ] {
        // Arrange
        let workflow: Yaml = serde_yaml_ng::from_str(source)?;

        // Act
        let events = workflow["on"].as_mapping().ok_or("events")?;
        let job = job(&workflow, name)?;

        // Assert
        assert!(events["pull_request"].is_null(), "{name}: filtered");
        assert_eq!(
            events["merge_group"],
            serde_yaml_ng::from_str::<Yaml>("types: [checks_requested]")?,
            "{name}"
        );
        assert_eq!(job["if"].as_str(), condition, "{name}");
        assert!(job["strategy"].is_null(), "{name}: a matrix renames it");
        assert!(job["continue-on-error"].is_null(), "{name}");
    }

    Ok(())
}

#[test]
fn reduced_feature_job_skips_its_build_only_on_an_unrelated_pull_request()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let workflow: Yaml = serde_yaml_ng::from_str(SANDBOX_WORKFLOW)?;

    // Act
    let job = job(&workflow, "ag-harness without default features")?;
    let steps = job["steps"].as_sequence().ok_or("steps")?;

    // Assert
    assert_eq!(
        job["needs"],
        serde_yaml_ng::from_str::<Yaml>("[changes, merge-queue]")?
    );
    // The output is empty when `changes` fails, which then differs from
    // `false`.
    assert_eq!(
        job["env"]["RUN_CHECKS"].as_str(),
        Some(
            "${{ github.event_name != 'pull_request' || needs.changes.outputs.native != 'false' }}"
        )
    );
    for step in steps {
        let condition = step["if"].as_str().ok_or("step condition")?;
        assert!(
            [
                "${{ env.RUN_CHECKS == 'true' }}",
                // Only a push to `main` reuses a pass, as `merge_queue_pass`
                // tests.
                "${{ needs.merge-queue.outputs.minimal != '' && \
                 steps.rust-setup.outputs.exact-cache-hit == 'true' }}",
                "${{ env.RUN_CHECKS == 'true' && steps.reuse.outcome != 'success' }}",
                "${{ always() && env.RUN_CHECKS == 'true' && steps.reuse.outcome != 'success' }}",
            ]
            .contains(&condition),
            "{condition}"
        );
        assert!(step["continue-on-error"].is_null());
    }
    for hook in ["clippy-ag-harness-features", "coverage-ag-harness-features"] {
        assert!(
            steps.iter().any(|step| step["run"].as_str()
                == Some(&format!("prek run {hook} --all-files --hook-stage manual"))),
            "{hook}"
        );
    }

    Ok(())
}
