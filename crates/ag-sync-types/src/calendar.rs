//! Dates as Sync's texts name them, which every reader of a time computes
//! alike.

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Returns the UTC calendar date of `ms`, in Unix epoch milliseconds, as
/// `YYYY-MM-DD`.
pub fn date(ms: u64) -> String {
    // Days since 1970-01-01 shifted to 0000-03-01, so a leap day ends a year.
    let shifted = ms / DAY_MS + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
#[path = "calendar_test.rs"]
mod tests;
