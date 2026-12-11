use ag_sync_types::model::TaskKind;

use crate::domain::refusal::Refusal;
use crate::domain::search::{
    Fusion, Ranking, SEMANTIC_LIMIT, Scope, SearchQuery, Searchable, Semantic, bounded_limit,
};
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Task, TaskStatus};

#[test]
fn scopes_admit_tasks_by_status() {
    // Arrange
    let statuses = [TaskStatus::Open, TaskStatus::Done, TaskStatus::Canceled];

    // Act
    let admitted = [Scope::Open, Scope::Closed, Scope::All]
        .map(|scope| statuses.map(|status| scope.admits(status)));

    // Assert
    assert_eq!(
        admitted,
        [
            [true, false, false],
            [false, true, true],
            [true, true, true]
        ]
    );
}

#[test]
fn queries_take_the_guard_words_and_a_bounded_limit() {
    // Arrange
    let query = " Rate limits for login ";

    // Act
    let defaulted = SearchQuery::new(query, Scope::Open, None);
    let limited = SearchQuery::new(query, Scope::All, Some(50));

    // Assert
    assert_eq!(
        defaulted,
        Ok(SearchQuery {
            kind: None,
            limit: 10,
            phrase: "rate limits for login".to_owned(),
            repository: None,
            scope: Scope::Open,
            semantic: None,
            words: vec!["rate".to_owned(), "limits".to_owned(), "login".to_owned()],
        })
    );
    assert!(matches!(limited, Ok(SearchQuery { limit: 50, .. })));
}

#[test]
fn queries_name_the_field_they_refuse() {
    // Arrange
    let long = "q".repeat(201);
    let cases = [
        (long.as_str(), None, "query must be 1 to 200 characters"),
        ("", None, "query must be 1 to 200 characters"),
        (
            "to be or not",
            None,
            "query must hold a word of at least three letters or digits that is not a stop word",
        ),
        ("login", Some(0), "limit must be 1 to 50"),
        ("login", Some(51), "limit must be 1 to 50"),
    ];

    for (query, limit, expected) in cases {
        // Act
        let refused = SearchQuery::new(query, Scope::All, limit);

        // Assert
        assert_eq!(
            refused,
            Err(Refusal::Invalid(expected.to_owned())),
            "{query}"
        );
    }
}

#[test]
fn ranking_counts_query_words_in_the_title_brief_and_summary_then_prefers_newer()
-> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("login rate limit flaky", Scope::All, Some(3))?;
    let mut three_words = open_task(1, "Login page");
    three_words.brief = "Add a rate".to_owned();
    three_words.summary = Some("Limits applied".to_owned());
    let unrelated = open_task(2, "Release notes");
    let older_one_word = open_task(3, "Flaky test");
    let newer_one_word = open_task(4, "Login help");
    let beyond_the_limit = open_task(5, "Rate card");
    let tasks = [
        &unrelated,
        &older_one_word,
        &three_words,
        &newer_one_word,
        &beyond_the_limit,
    ];

    // Act
    let ranking = query.rank(tasks.map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [1, 5, 4]);
    assert_eq!(ranking.words, 4);
    let reasons: Vec<(usize, usize)> = ranking
        .matches
        .iter()
        .map(|found| (found.matched, found.in_title))
        .collect();
    assert_eq!(reasons, [(3, 1), (1, 1), (1, 1)]);

    Ok(())
}

#[test]
fn ranking_puts_more_words_in_the_title_before_newer_tasks_of_as_many_words() -> Result<(), Refusal>
{
    // Arrange
    let query = SearchQuery::new("Plan PR 20b", Scope::All, None)?;
    let titled = open_task(1, "Plan PR 20b: the drawing");
    let mut briefed = open_task(2, "Another piece of work");
    briefed.brief = "Plan PR 20b waits on this".to_owned();
    let mut half = open_task(3, "Plan something else");
    half.brief = "Nothing more".to_owned();

    // Act
    let ranking = query.rank([&briefed, &half, &titled].map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [1, 2, 3]);
    let reasons: Vec<(usize, usize)> = ranking
        .matches
        .iter()
        .map(|found| (found.matched, found.in_title))
        .collect();
    assert_eq!(reasons, [(2, 2), (2, 0), (1, 1)]);
    assert_eq!(ranking.words, 2);

    Ok(())
}

#[test]
fn three_words_in_a_brief_still_outrank_one_in_a_title() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("login rate limit", Scope::All, None)?;
    let mut briefed = open_task(1, "Sign-in notes");
    briefed.brief = "Login rate limit".to_owned();
    let titled = open_task(2, "Login");

    // Act
    let ranking = query.rank([&titled, &briefed].map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [1, 2]);

    Ok(())
}

/// Returns open tasks numbered from 1 whose titles are "Plan" and each of
/// `rest`.
fn plan_tasks(rest: &[&str]) -> Vec<Task> {
    (1..)
        .zip(rest)
        .map(|(number, title)| open_task(number, &format!("Plan {title}")))
        .collect()
}

const TEN_STEPS: [&str; 10] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
];

#[test]
fn words_in_more_than_a_fifth_of_the_open_titles_do_not_count_in_a_query() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("plan login", Scope::All, None)?;
    let mut tasks = plan_tasks(&TEN_STEPS);
    tasks.push(open_task(11, "Login page"));

    // Act
    let ranking = query.rank(tasks.iter().map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [11]);
    assert_eq!(ranking.words, 1);

    Ok(())
}

#[test]
fn a_form_of_a_shared_word_does_not_match_it_by_prefix() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("plans login", Scope::All, None)?;
    let mut tasks = plan_tasks(&TEN_STEPS);
    tasks.push(open_task(11, "Login page"));
    let mut briefed = open_task(12, "Other work");
    briefed.brief = "Plan it".to_owned();
    tasks.push(briefed);

    // Act
    let ranking = query.rank(tasks.iter().map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [11]);
    assert_eq!(ranking.words, 2);

    Ok(())
}

#[test]
fn a_query_of_shared_words_only_counts_all_of_them() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("plan", Scope::All, Some(3))?;
    let tasks = plan_tasks(&TEN_STEPS);

    // Act
    let ranking = query.rank(tasks.iter().map(Searchable::of));

    // Assert
    assert_eq!(numbers(&ranking), [10, 9, 8]);
    assert_eq!(ranking.words, 1);

    Ok(())
}

#[test]
fn no_word_is_shared_below_ten_open_tasks_or_among_closed_ones() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("plan login", Scope::All, Some(50))?;
    let mut few = plan_tasks(&TEN_STEPS[..8]);
    few.push(open_task(9, "Login page"));
    let mut closed = plan_tasks(&TEN_STEPS);
    for task in &mut closed {
        task.status = TaskStatus::Done;
    }
    closed.push(open_task(11, "Login page"));
    closed.push(open_task(12, "Plan the release"));

    // Act
    let few_ranking = query.rank(few.iter().map(Searchable::of));
    let closed_ranking = query.rank(closed.iter().map(Searchable::of));

    // Assert
    assert_eq!(few_ranking.words, 2);
    assert_eq!(few_ranking.matches.len(), 9);
    assert_eq!(closed_ranking.words, 2);
    assert_eq!(closed_ranking.matches.len(), 12);

    Ok(())
}

/// Returns the numbers of the matches of `ranking`, best first.
fn numbers(ranking: &Ranking) -> Vec<u64> {
    ranking.matches.iter().map(|found| found.number).collect()
}

#[test]
fn ranking_skips_tasks_out_of_scope() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("login", Scope::Closed, None)?;
    let open = open_task(1, "Login page");
    let mut done = open_task(2, "Login help");
    done.status = TaskStatus::Done;

    // Act
    let ranking = query.rank([Searchable::of(&open), Searchable::of(&done)]);

    // Assert
    assert_eq!(numbers(&ranking), [2]);

    Ok(())
}

#[test]
fn limits_default_and_stay_in_bounds() {
    // Arrange
    let cases = [
        (None, Ok(50)),
        (Some(1), Ok(1)),
        (Some(200), Ok(200)),
        (
            Some(201),
            Err(Refusal::Invalid("limit must be 1 to 200".to_owned())),
        ),
        (
            Some(u64::MAX),
            Err(Refusal::Invalid("limit must be 1 to 200".to_owned())),
        ),
    ];

    for (limit, expected) in cases {
        // Act
        let bounded = bounded_limit("limit", limit, 50, 200);

        // Assert
        assert_eq!(bounded, expected, "{limit:?}");
    }
}

/// The fusion the tests below rank with, whatever the chosen one is: even
/// weights, and cosine at least 0.5 to be close.
const EVEN: Fusion = Fusion {
    floor: 0.5,
    rank_constant: 60.0,
    lexical: 1.0,
    semantic: 1.0,
    coverage: 0.0,
};

/// Returns a search for `query` in `scope` whose vector is `vector`, and that
/// answers at most 50.
fn meaning(query: &str, scope: Scope, vector: &[f32]) -> Result<SearchQuery, Refusal> {
    Ok(SearchQuery {
        semantic: Some(Semantic {
            model: "test-model@1".to_owned(),
            vector: vector.to_vec(),
        }),
        ..SearchQuery::new(query, scope, Some(50))?
    })
}

/// Returns `tasks` with the vector of each, in order.
fn with_vectors<'text>(
    tasks: &'text [Task],
    vectors: &'text [Option<Vec<f32>>],
) -> Vec<Searchable<'text>> {
    tasks
        .iter()
        .zip(vectors)
        .map(|(task, vector)| Searchable::of(task).with_vector(vector.as_deref()))
        .collect()
}

#[test]
fn tasks_close_in_meaning_rank_without_sharing_a_word_and_say_so() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("sign-in throttling", Scope::All, &[1.0, 0.0])?;
    let tasks = [
        open_task(1, "Login rate limit"),
        open_task(2, "Release notes"),
        open_task(3, "Sign-in page"),
    ];
    let vectors = [Some(vec![0.9, 0.1]), Some(vec![0.0, 1.0]), None];

    // Act
    let ranking = query.rank_with(&EVEN, with_vectors(&tasks, &vectors));

    // Assert
    let found: Vec<(u64, bool, usize)> = ranking
        .matches
        .iter()
        .map(|found| (found.number, found.close, found.matched))
        .collect();
    assert_eq!(found, [(3, false, 1), (1, true, 0)]);

    Ok(())
}

#[test]
fn a_task_whose_title_is_the_query_ranks_first_though_a_brief_quotes_it() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("login, RATE limit!", Scope::All, &[1.0, 0.0])?;
    let mut quoting = open_task(2, "Throttle accounts");
    "Login rate limit".clone_into(&mut quoting.brief);
    let tasks = [
        open_task(1, "Login rate limit"),
        quoting,
        open_task(3, "Account throttling"),
    ];
    let vectors = [
        Some(vec![0.6, 0.8]),
        Some(vec![1.0, 0.0]),
        Some(vec![0.8, 0.6]),
    ];
    let fusion = Fusion {
        rank_constant: 45.0,
        ..EVEN
    };

    // Act
    let ranked = query.rank_with(&fusion, with_vectors(&tasks, &vectors));
    let unboosted = SearchQuery {
        phrase: String::new(),
        ..query
    }
    .rank_with(&fusion, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&unboosted), [2, 1, 3]);
    assert_eq!(numbers(&ranked), [1, 2, 3]);

    Ok(())
}

#[test]
fn a_title_that_is_not_the_whole_query_ranks_by_score_and_equal_titles_by_newer()
-> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("Login rate limit", Scope::All, None)?;
    let loose = [
        open_task(1, "Login rate limit for the API"),
        open_task(2, "Rate limit login"),
    ];
    let twins = [
        open_task(1, "Login rate limit"),
        open_task(2, "Login rate limit for the API"),
        open_task(3, "login RATE-limit"),
    ];

    // Act
    let by_score = query.rank(loose.iter().map(Searchable::of));
    let twin_titles = query.rank(twins.iter().map(Searchable::of));

    // Assert
    assert_eq!(numbers(&by_score), [2, 1]);
    assert_eq!(numbers(&twin_titles), [3, 1, 2]);

    Ok(())
}

#[test]
fn a_task_in_both_lists_outranks_one_in_either_alone() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("login throttling", Scope::All, &[1.0, 0.0])?;
    let tasks = [
        open_task(1, "Login page"),
        open_task(2, "Rate limits"),
        open_task(3, "Login limits"),
    ];
    let vectors = [
        Some(vec![0.0, 1.0]),
        Some(vec![1.0, 0.0]),
        Some(vec![0.8, 0.6]),
    ];
    let fusion = EVEN;

    // Act
    let ranking = query.rank_with(&fusion, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&ranking), [3, 2, 1]);
    let close: Vec<bool> = ranking.matches.iter().map(|found| found.close).collect();
    assert_eq!(close, [true, true, false]);

    Ok(())
}

#[test]
fn equal_scores_break_toward_the_word_match_list_then_the_newer_task() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("login", Scope::All, &[1.0, 0.0])?;
    let tasks = [
        open_task(1, "Sign-in help"),
        open_task(2, "Login page"),
        open_task(3, "Account help"),
    ];
    let vectors = [Some(vec![1.0, 0.0]), None, Some(vec![1.0, 0.0])];

    // Act
    let ranking = query.rank_with(&EVEN, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&ranking), [2, 3, 1]);

    Ok(())
}

#[test]
fn weights_and_the_floor_decide_which_list_leads() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("login", Scope::All, &[1.0, 0.0])?;
    let tasks = [open_task(1, "Login page"), open_task(2, "Sign-in help")];
    let vectors = [Some(vec![0.0, 1.0]), Some(vec![1.0, 0.0])];
    let lexical_leads = Fusion {
        semantic: 0.5,
        ..EVEN
    };
    let semantic_leads = Fusion {
        semantic: 2.0,
        ..EVEN
    };
    let all_close = Fusion {
        floor: -1.0,
        ..EVEN
    };
    let none_close = Fusion { floor: 1.1, ..EVEN };

    // Act
    let by_words = query.rank_with(&lexical_leads, with_vectors(&tasks, &vectors));
    let by_meaning = query.rank_with(&semantic_leads, with_vectors(&tasks, &vectors));
    let every_task = query.rank_with(&all_close, with_vectors(&tasks, &vectors));
    let no_task = query.rank_with(&none_close, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&by_words), [1, 2]);
    assert_eq!(numbers(&by_meaning), [2, 1]);
    assert_eq!(numbers(&every_task), [1, 2]);
    assert!(every_task.matches.iter().all(|found| found.close));
    assert_eq!(numbers(&no_task), [1]);
    assert!(!no_task.matches[0].close);

    Ok(())
}

#[test]
fn a_task_that_shares_few_of_the_query_words_weighs_less_by_the_coverage_power()
-> Result<(), Refusal> {
    // Arrange
    let query = meaning("login throttling policy", Scope::All, &[1.0, 0.0])?;
    let tasks = [
        open_task(1, "Login page"),
        open_task(2, "Login throttling"),
        open_task(3, "Sign-in help"),
    ];
    let vectors = [None, None, Some(vec![1.0, 0.0])];
    let covered = Fusion {
        coverage: 2.0,
        ..EVEN
    };

    // Act
    let unscaled = query.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let scaled = query.rank_with(&covered, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&unscaled), [2, 3, 1]);
    assert_eq!(numbers(&scaled), [3, 2, 1]);

    Ok(())
}

#[test]
fn without_a_vector_the_coverage_power_keeps_the_word_match_order() -> Result<(), Refusal> {
    // Arrange
    let query = SearchQuery::new("login throttling policy", Scope::All, Some(50))?;
    let tasks = [
        open_task(1, "Login page"),
        open_task(2, "Login throttling policy"),
        open_task(3, "Login throttling"),
        open_task(4, "Throttling"),
    ];
    let steep = Fusion {
        coverage: 8.0,
        ..EVEN
    };

    // Act
    let chosen = query.rank(tasks.iter().map(Searchable::of));
    let scaled = query.rank_with(&steep, tasks.iter().map(Searchable::of));

    // Assert
    assert_eq!(numbers(&chosen), [2, 3, 4, 1]);
    assert_eq!(numbers(&scaled), [2, 3, 4, 1]);

    Ok(())
}

#[test]
fn ranking_uses_the_chosen_fusion_and_needs_no_vector_to_rank_by_words() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("login throttling", Scope::All, &[1.0, 0.0])?;
    let words = SearchQuery::new("login throttling", Scope::All, Some(50))?;
    let tasks = [
        open_task(1, "Login throttling page"),
        open_task(2, "Rate limits"),
    ];
    let vectors = [None, Some(vec![0.3, 0.954])];

    // Act
    let chosen = query.rank(with_vectors(&tasks, &vectors));
    let explicit = query.rank_with(&Fusion::CHOSEN, with_vectors(&tasks, &vectors));
    let stricter = query.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let unembedded = words.rank(with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(chosen, explicit);
    assert_eq!(numbers(&chosen), [1, 2]);
    assert_eq!(numbers(&stricter), [1]);
    assert_eq!(numbers(&unembedded), [1]);
    assert!(!unembedded.matches[0].close);

    Ok(())
}

#[test]
fn only_vectors_that_compare_make_a_task_close() -> Result<(), Refusal> {
    // Arrange
    let query = meaning("throttling", Scope::All, &[1.0, 0.0])?;
    let tasks = [
        open_task(1, "Short vector"),
        open_task(2, "Long vector"),
        open_task(3, "Empty vector"),
        open_task(4, "Zero vector"),
        open_task(5, "Not a number"),
        open_task(6, "Scaled vector"),
    ];
    let vectors = [
        Some(vec![1.0]),
        Some(vec![1.0, 0.0, 0.0]),
        Some(Vec::new()),
        Some(vec![0.0, 0.0]),
        Some(vec![f32::NAN, 0.0]),
        Some(vec![5.0, 0.0]),
    ];

    // Act
    let ranking = query.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let empty =
        meaning("throttling", Scope::All, &[])?.rank_with(&EVEN, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(numbers(&ranking), [6]);
    assert_eq!(numbers(&empty), Vec::<u64>::new());

    Ok(())
}

#[test]
fn the_semantic_list_holds_the_most_similar_fifty_in_scope_and_filters() -> Result<(), Refusal> {
    // Arrange
    let mut tasks: Vec<Task> = (1..=60)
        .map(|number| open_task(number, &format!("Work item {number}")))
        .collect();
    tasks[0].status = TaskStatus::Done;
    tasks[1].kind = TaskKind::Bug;
    tasks[2].repository = Some("acme/app".to_owned());
    let vectors: Vec<Option<Vec<f32>>> = (1..=60)
        .map(|number| Some(vec![100.0, f32::from(u8::try_from(number).unwrap_or(0))]))
        .collect();
    let open = meaning("throttling", Scope::Open, &[1.0, 0.0])?;
    let bugs = SearchQuery {
        kind: Some(TaskKind::Bug),
        ..meaning("throttling", Scope::All, &[1.0, 0.0])?
    };
    let repository = SearchQuery {
        repository: Some("Acme/app".to_owned()),
        ..meaning("throttling", Scope::All, &[1.0, 0.0])?
    };
    let all = meaning("throttling", Scope::All, &[1.0, 0.0])?;

    // Act
    let in_scope = open.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let of_kind = bugs.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let of_repository = repository.rank_with(&EVEN, with_vectors(&tasks, &vectors));
    let everything = all.rank_with(&EVEN, with_vectors(&tasks, &vectors));

    // Assert
    assert_eq!(in_scope.matches.len(), SEMANTIC_LIMIT);
    assert!(!numbers(&in_scope).contains(&1));
    assert_eq!(numbers(&of_kind), [2]);
    assert_eq!(numbers(&of_repository), [3]);
    assert_eq!(numbers(&everything).len(), SEMANTIC_LIMIT);
    assert_eq!(numbers(&everything)[..3], [1, 2, 3]);

    Ok(())
}
