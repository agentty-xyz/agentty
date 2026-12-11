use crate::calibration::{Closed, status_forecast};
use crate::human_input::Level;
use crate::limit::STATUS_SURPRISES;
use crate::model::{EventKind, ForecastLevel, ForecastRow};
use crate::timing::window_start_ms;

const HOUR_MS: u64 = 60 * 60 * 1_000;
const NOW_MS: u64 = 100 * 24 * HOUR_MS;

/// A task closed `NOW_MS - 10 days + number` ms, created 20 hours before.
fn closed(number: u64, level: Option<Level>, marks: Vec<(EventKind, u64)>) -> Closed {
    let closed_at_ms = NOW_MS - 10 * 24 * HOUR_MS + number;

    Closed {
        answered: false,
        closed_at_ms,
        created_at_ms: closed_at_ms - 20 * HOUR_MS,
        level,
        marks,
        milestone: Some(1),
        number,
        title: format!("Task {number}"),
    }
}

/// A block of `hours` that ended with the closing of `task`.
fn blocked_for(task: &Closed, hours: u64) -> Vec<(EventKind, u64)> {
    vec![(EventKind::TaskBlocked, task.closed_at_ms - hours * HOUR_MS)]
}

fn row(forecast: &crate::model::StatusForecast, level: ForecastLevel) -> &ForecastRow {
    forecast
        .levels
        .iter()
        .find(|row| row.level == level)
        .expect("every level has a row")
}

#[test]
fn a_row_counts_each_level_even_when_no_task_had_it() {
    // Arrange
    let tasks = [closed(1, Some(Level::Likely), Vec::new())];

    // Act
    let forecast = status_forecast(&tasks, NOW_MS);

    // Assert
    let levels: Vec<ForecastLevel> = forecast.levels.iter().map(|row| row.level).collect();
    assert_eq!(levels, ForecastLevel::ALL);
    assert_eq!(row(&forecast, ForecastLevel::Likely).tasks, 1);
    assert_eq!(
        row(&forecast, ForecastLevel::None),
        &ForecastRow {
            answered: 0,
            blocked: 0,
            level: ForecastLevel::None,
            median_blocked_ms: None,
            tasks: 0,
        }
    );
    assert_eq!(forecast.surprises, Vec::new());
}

#[test]
fn a_row_counts_the_blocked_the_median_blocked_time_and_the_answered() {
    // Arrange
    let blocked_task = |number, hours| {
        let task = closed(number, Some(Level::Required), Vec::new());
        let marks = blocked_for(&task, hours);

        Closed { marks, ..task }
    };
    let answered = Closed {
        answered: true,
        ..blocked_task(3, 4)
    };
    let tasks = [
        blocked_task(1, 2),
        blocked_task(2, 8),
        answered,
        closed(4, Some(Level::Required), Vec::new()),
        closed(5, Some(Level::Certain), Vec::new()),
    ];

    // Act
    let forecast = status_forecast(&tasks, NOW_MS);

    // Assert
    assert_eq!(
        row(&forecast, ForecastLevel::Required),
        &ForecastRow {
            answered: 1,
            blocked: 3,
            level: ForecastLevel::Required,
            median_blocked_ms: Some(4 * HOUR_MS),
            tasks: 4,
        }
    );
    assert_eq!(row(&forecast, ForecastLevel::Certain).blocked, 0);
    assert_eq!(
        row(&forecast, ForecastLevel::Certain).median_blocked_ms,
        None
    );
}

#[test]
fn a_block_that_ended_counts_its_duration_only() {
    // Arrange
    let task = closed(1, Some(Level::None), Vec::new());
    let from_ms = task.created_at_ms + HOUR_MS;
    let task = Closed {
        marks: vec![
            (EventKind::TaskBlocked, from_ms),
            (EventKind::TaskUnblocked, from_ms + 3 * HOUR_MS),
        ],
        ..task
    };

    // Act
    let forecast = status_forecast(&[task], NOW_MS);

    // Assert
    assert_eq!(
        row(&forecast, ForecastLevel::None).median_blocked_ms,
        Some(3 * HOUR_MS)
    );
}

#[test]
fn a_task_closed_before_the_window_is_left_out() {
    // Arrange
    let since_ms = window_start_ms(NOW_MS);
    let old = Closed {
        closed_at_ms: since_ms - 1,
        created_at_ms: 0,
        ..closed(1, None, Vec::new())
    };
    let edge = Closed {
        closed_at_ms: since_ms,
        created_at_ms: 0,
        ..closed(2, None, Vec::new())
    };

    // Act
    let forecast = status_forecast(&[old, edge], NOW_MS);

    // Assert
    assert_eq!(row(&forecast, ForecastLevel::Unset).tasks, 1);
}

#[test]
fn a_task_forecast_none_or_unset_that_was_blocked_is_a_surprise() {
    // Arrange
    let with_block = |number, level| {
        let task = closed(number, level, Vec::new());
        let marks = blocked_for(&task, 2);

        Closed { marks, ..task }
    };
    let tasks = [
        with_block(1, None),
        with_block(2, Some(Level::None)),
        with_block(3, Some(Level::Likely)),
        with_block(4, Some(Level::Required)),
        closed(5, None, Vec::new()),
        Closed {
            milestone: None,
            ..with_block(6, None)
        },
    ];

    // Act
    let forecast = status_forecast(&tasks, NOW_MS);

    // Assert
    let seen: Vec<(u64, ForecastLevel, Option<u64>)> = forecast
        .surprises
        .iter()
        .map(|surprise| (surprise.number, surprise.level, surprise.milestone))
        .collect();
    assert_eq!(
        seen,
        [
            (6, ForecastLevel::Unset, None),
            (2, ForecastLevel::None, Some(1)),
            (1, ForecastLevel::Unset, Some(1)),
        ]
    );
    assert_eq!(forecast.surprises[0].title, "Task 6");
    assert_eq!(forecast.surprises[0].blocked_ms, 2 * HOUR_MS);
    assert_eq!(forecast.surprises[0].closed_at_ms, tasks[5].closed_at_ms);
}

#[test]
fn the_surprises_are_the_latest_ten_closed() {
    // Arrange
    let tasks: Vec<Closed> = (1..=12)
        .map(|number| {
            let task = closed(number, None, Vec::new());
            let marks = blocked_for(&task, 1);

            Closed { marks, ..task }
        })
        .collect();

    // Act
    let forecast = status_forecast(&tasks, NOW_MS);

    // Assert
    assert_eq!(forecast.surprises.len(), STATUS_SURPRISES);
    assert_eq!(forecast.surprises[0].number, 12);
    assert_eq!(forecast.surprises[STATUS_SURPRISES - 1].number, 3);
}

#[test]
fn an_empty_project_has_a_row_for_every_level_and_no_surprise() {
    // Act
    let forecast = status_forecast(&[], NOW_MS);

    // Assert
    assert_eq!(forecast.levels.len(), ForecastLevel::ALL.len());
    assert!(forecast.levels.iter().all(|row| row.tasks == 0));
    assert_eq!(forecast.surprises, Vec::new());
}

#[test]
fn a_level_is_named_by_its_forecast() {
    // Assert
    assert_eq!(ForecastLevel::of(None), ForecastLevel::Unset);
    assert_eq!(ForecastLevel::of(Some(Level::None)), ForecastLevel::None);
    assert_eq!(
        ForecastLevel::of(Some(Level::Likely)),
        ForecastLevel::Likely
    );
    assert_eq!(
        ForecastLevel::of(Some(Level::Certain)),
        ForecastLevel::Certain
    );
    assert_eq!(
        ForecastLevel::of(Some(Level::Required)),
        ForecastLevel::Required
    );
}
