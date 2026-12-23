//! Tests of finding the task a run worked on.

use std::collections::BTreeSet;

use crate::attribution::Attribution;
use crate::record::{Claim, Run};

/// Returns a run whose brief names `brief` and whose calls name `claims`.
fn run(brief: &[u64], claims: &[(u64, Option<&str>)]) -> Run {
    Run {
        brief: brief.to_vec(),
        claims: claims
            .iter()
            .map(|(number, project)| Claim {
                number: *number,
                project: project.map(str::to_owned),
            })
            .collect(),
        ..Run::default()
    }
}

#[test]
fn a_run_belongs_to_the_one_task_it_names() {
    // Arrange
    let here = Some("acme");
    let elsewhere = Some("atlas");

    // Act and assert
    for (brief, claims, expected) in [
        (vec![], vec![(7, None), (7, here)], Attribution::Task(7)),
        (vec![8], vec![(7, None)], Attribution::Task(7)),
        (vec![8, 8], vec![], Attribution::Task(8)),
        (vec![], vec![], Attribution::Unnamed),
        (
            vec![],
            vec![(7, None), (9, None)],
            Attribution::Several(BTreeSet::from([7, 9])),
        ),
        (
            vec![7, 8],
            vec![],
            Attribution::Several(BTreeSet::from([7, 8])),
        ),
        (
            vec![],
            vec![(7, None), (7, elsewhere)],
            Attribution::Several(BTreeSet::from([7])),
        ),
        (vec![7], vec![(7, elsewhere)], Attribution::Elsewhere),
    ] {
        assert_eq!(
            Attribution::of(&run(&brief, &claims), "acme"),
            expected,
            "{brief:?} {claims:?}"
        );
    }
}

#[test]
fn a_run_outgrows_the_task_whose_claim_was_refused() {
    // Act and assert
    for (brief, claims, project, expected) in [
        (vec![], vec![], None, vec![7]),
        (vec![8], vec![], None, vec![7]),
        (vec![], vec![(9, None)], None, vec![7]),
        (vec![], vec![(7, None)], None, vec![]),
        (vec![], vec![], Some("atlas"), vec![]),
    ] {
        let mut run = run(&brief, &claims);
        run.refused = vec![Claim {
            number: 7,
            project: project.map(str::to_owned),
        }];
        let outgrown = Attribution::of(&run, "acme").outgrown(&run, "acme");

        assert_eq!(
            outgrown,
            BTreeSet::from_iter(expected),
            "{brief:?} {claims:?} {project:?}"
        );
    }
}

#[test]
fn a_run_outgrows_the_task_that_it_named_alone_at_first() {
    // Act and assert
    for (brief, claims, expected) in [
        (vec![], vec![(7, None)], vec![]),
        (vec![7], vec![(7, None)], vec![]),
        (vec![], vec![(9, None), (7, None), (8, None)], vec![9]),
        (vec![8], vec![(7, None)], vec![8]),
        (vec![8], vec![(7, None), (9, None)], vec![7, 8]),
        (vec![8], vec![(7, Some("atlas"))], vec![8]),
        (vec![7, 8], vec![], vec![]),
        (vec![], vec![], vec![]),
    ] {
        let run = run(&brief, &claims);
        let outgrown = Attribution::of(&run, "acme").outgrown(&run, "acme");

        assert_eq!(
            outgrown,
            BTreeSet::from_iter(expected),
            "{brief:?} {claims:?}"
        );
    }
}
