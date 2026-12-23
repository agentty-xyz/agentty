use ag_sync_types::limit::USAGE_SOURCES_MAX;
use ag_sync_types::model::{Actor, MemberRole};
use ag_sync_types::usage::{Figures, SourceUsage, UsageReport};

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;
use crate::domain::usage::{remove, report, reporter};

/// The time every report of these tests arrives.
const NOW_MS: u64 = 1_000_000;

/// Returns the account `github_id` with the login `login`.
fn account(github_id: u64, login: &str) -> Account {
    Account {
        github_id,
        github_login: login.to_owned(),
    }
}

/// Returns a report of `source` as of `as_of_ms`.
fn sent(source: &str, as_of_ms: Option<u64>) -> UsageReport {
    UsageReport {
        as_of_ms,
        basis: None,
        figures: Figures {
            output_tokens: Some(3),
            ..Figures::default()
        },
        label: None,
        measured_by: None,
        model: None,
        source: source.to_owned(),
    }
}

/// Returns the stored report of `source` as of `as_of_ms` by the account
/// `github_id`.
fn held(github_id: u64, source: &str, as_of_ms: Option<u64>) -> SourceUsage {
    SourceUsage {
        report: sent(source, as_of_ms),
        reported_at_ms: 1,
        reporter: Actor {
            github_id,
            github_login: "before".to_owned(),
        },
    }
}

#[test]
fn a_new_source_joins_the_others_in_order_with_its_reporter_and_time() -> Result<(), Refusal> {
    // Arrange
    let before = vec![held(1, "b", None), held(3, "a", None)];

    // Act
    let change = report(before.clone(), sent("a", None), &account(2, "mona"), NOW_MS)?;

    // Assert
    let stored = SourceUsage {
        report: sent("a", None),
        reported_at_ms: NOW_MS,
        reporter: Actor {
            github_id: 2,
            github_login: "mona".to_owned(),
        },
    };
    assert_eq!(change.earlier, None);
    assert_eq!(change.stored, Some(stored.clone()));
    assert_eq!(
        change.sources,
        [before[0].clone(), stored, before[1].clone()]
    );

    Ok(())
}

#[test]
fn a_known_source_is_replaced_under_the_accounts_present_login() -> Result<(), Refusal> {
    // Arrange: the account sent the earlier report under another login.
    let before = vec![held(2, "a", Some(5)), held(2, "b", None)];

    // Act
    let change = report(
        before.clone(),
        sent("a", Some(5)),
        &account(2, "mona"),
        NOW_MS,
    )?;

    // Assert
    assert_eq!(change.earlier.as_ref(), before.first());
    assert_eq!(change.sources.len(), 2);
    assert_eq!(change.sources[0].reporter.github_login, "mona");
    assert_eq!(change.sources[1], before[1]);

    Ok(())
}

#[test]
fn only_the_same_accounts_earlier_report_of_the_source_can_refuse_an_older_one() {
    // Arrange
    let others = vec![held(1, "a", Some(9)), held(2, "A", Some(9))];
    let own = vec![held(2, "a", Some(9))];
    let mona = account(2, "mona");

    // Act
    let taken = report(others, sent("a", Some(8)), &mona, NOW_MS);
    let refused = report(own.clone(), sent("a", Some(8)), &mona, NOW_MS);
    let undated = report(own, sent("a", None), &mona, NOW_MS);

    // Assert
    assert!(taken.is_ok());
    assert!(
        matches!(&refused, Err(Refusal::Invalid(text)) if text.contains("must not be before 9"))
    );
    assert!(undated.is_ok());
}

#[test]
fn an_invalid_report_is_refused_before_the_limit_of_sources() {
    // Arrange
    let full: Vec<SourceUsage> = (0..USAGE_SOURCES_MAX)
        .map(|number| held(2, &format!("run-{number}"), None))
        .collect();
    let mona = account(2, "mona");

    // Act
    let invalid = report(full.clone(), sent("a b", None), &mona, NOW_MS);
    let extra = report(full.clone(), sent("one-more", None), &mona, NOW_MS);
    let known = report(full, sent("run-0", None), &mona, NOW_MS);

    // Assert
    assert!(matches!(&invalid, Err(Refusal::Invalid(text)) if text.starts_with("source")));
    assert_eq!(
        extra,
        Err(Refusal::LimitReached(
            "The account has 50 sources of usage on this task, its limit; report one of them \
             again, or remove one first"
                .to_owned()
        ))
    );
    assert!(known.is_ok_and(|change| change.sources.len() == USAGE_SOURCES_MAX));
}

#[test]
fn a_member_removes_its_own_report_and_the_owner_any() {
    // Arrange
    let before = vec![held(1, "a", None), held(2, "a", None)];

    // Act
    let own = remove(before.clone(), (2, "a"), (2, MemberRole::Member));
    let others = remove(before.clone(), (1, "a"), (2, MemberRole::Member));
    let owner = remove(before.clone(), (2, "a"), (1, MemberRole::Owner));
    let absent = remove(before.clone(), (2, "b"), (2, MemberRole::Member));

    // Assert
    assert_eq!(own, owner);
    assert!(own.is_ok_and(|change| {
        change.earlier.as_ref() == before.get(1)
            && change.sources == before[..1]
            && change.stored.is_none()
    }));
    assert_eq!(others, Err(Refusal::NotOwner));
    assert!(absent.is_ok_and(|change| change.earlier.is_none() && change.sources == before));
}

#[test]
fn a_login_names_the_account_that_reported_the_source_last_with_it() {
    // Arrange: the login passed from account 1 to account 3.
    let by = |github_id, source, login: &str, reported_at_ms| SourceUsage {
        reported_at_ms,
        reporter: Actor {
            github_id,
            github_login: login.to_owned(),
        },
        ..held(github_id, source, None)
    };
    let reports = [
        by(1, "a", "mona", 5),
        by(2, "a", "hubot", 9),
        by(3, "a", "Mona", 6),
        by(4, "b", "mona", 9),
    ];

    // Act
    let named = reporter(&reports, "a", "MONA");
    let bare = reporter(&reports, "a", "hubot");
    let no_report = reporter(&reports, "b", "hubot");

    // Assert
    assert_eq!(named, Some(3));
    assert_eq!(bare, Some(2));
    assert_eq!(no_report, None);
}
