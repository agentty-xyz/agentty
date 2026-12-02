//! Pass counts of the benchmark's runs, for each provider and case and in
//! total.

/// Passed and total runs of each provider and case, in the order their first
/// runs finished.
#[derive(Default)]
pub(crate) struct Tally {
    rows: Vec<TallyRow>,
}

impl Tally {
    /// Counts one finished run of `case` on `provider`.
    pub(crate) fn record(&mut self, provider: &'static str, case: &'static str, passed: bool) {
        let position = self
            .rows
            .iter()
            .position(|row| row.provider == provider && row.case == case)
            .unwrap_or_else(|| {
                self.rows.push(TallyRow {
                    case,
                    passed: 0,
                    provider,
                    total: 0,
                });

                self.rows.len() - 1
            });
        let row = &mut self.rows[position];
        row.passed += usize::from(passed);
        row.total += 1;
    }

    /// Returns one `SUMMARY` line for each provider and case.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                format!(
                    "SUMMARY provider={} case={} passed={} total={}",
                    row.provider, row.case, row.passed, row.total
                )
            })
            .collect()
    }

    /// Returns the number of runs that passed.
    pub(crate) fn passed(&self) -> usize {
        self.rows.iter().map(|row| row.passed).sum()
    }

    /// Returns the number of runs.
    pub(crate) fn total(&self) -> usize {
        self.rows.iter().map(|row| row.total).sum()
    }
}

/// Pass count of one case on one provider.
struct TallyRow {
    case: &'static str,
    passed: usize,
    provider: &'static str,
    total: usize,
}
