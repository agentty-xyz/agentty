//! Streaming detection of degenerate repetition in generated text.
//!
//! Constrained decoding and long answers can make a model emit one short
//! unit again and again until its output bound, such as `\n\n.` inside a
//! JSON string. [`RepetitionGuard`] watches answer text as it streams and
//! reports such a loop early, so the request can be stopped instead of
//! running to `max_tokens`.
//!
//! The method follows Gemini CLI's loop detection: every fixed-size chunk of
//! the stream is keyed by its bytes, and a chunk that recurs many times
//! close together, separated by few distinct periods, marks a loop. Gemini
//! CLI resets its tracking at Markdown structure, such as code fences and
//! dividers, to spare legitimately repetitive text; a JSON answer carries
//! its Markdown escaped, so this guard instead requires the repetition to
//! cover a stretch far longer than any divider line or short ruled table.
//! It also compares periods only between occurrences that do not overlap,
//! so a run of padding repeated on every row of a wide table, whose
//! overlapping occurrences sit one byte apart, is judged by the varied rows
//! between its runs rather than by the padding itself.

use std::collections::HashMap;

/// Bytes in one tracked chunk.
const CHUNK_BYTES: usize = 50;
/// Counted occurrences of one chunk, none overlapping the one counted
/// before, that can mark a loop.
const LOOP_OCCURRENCES: usize = 10;
/// Largest gap, in bytes, between consecutive occurrences of a chunk that
/// still continue one run of it.
const MAX_GAP_BYTES: usize = 250;
/// Most distinct texts between the last [`LOOP_OCCURRENCES`] occurrences of
/// a looping chunk; varied text between repeats of a phrase is no loop.
const MAX_DISTINCT_PERIODS: usize = LOOP_OCCURRENCES / 2;
/// Fewest bytes, from a run's first occurrence to the end of its latest,
/// that a loop covers: longer than a divider line or a short ruled table,
/// which repeat one chunk over a few hundred bytes at most.
const MIN_LOOP_BYTES: usize = 2_000;
/// Bytes of recent text kept to compare periods: more than the span of the
/// last [`LOOP_OCCURRENCES`] counted occurrences of any run, each at most
/// [`CHUNK_BYTES`] plus [`MAX_GAP_BYTES`] after the one counted before.
const HISTORY_BYTES: usize = 4_096;

/// Watches streamed text for a short unit repeated over a long stretch.
#[derive(Default)]
pub(crate) struct RepetitionGuard {
    /// Stream offset of `history[0]`.
    base: usize,
    /// The latest bytes of the stream, fewer than twice [`HISTORY_BYTES`].
    history: Vec<u8>,
    /// Bytes pushed so far.
    pushed: usize,
    /// Runs keyed by their chunk's bytes.
    runs: HashMap<[u8; CHUNK_BYTES], Run>,
}

impl RepetitionGuard {
    /// Appends `text` to the watched stream and returns whether the stream
    /// now ends in a loop. Once it returns `true`, the caller stops reading.
    pub(crate) fn push(&mut self, text: &str) -> bool {
        for &byte in text.as_bytes() {
            self.history.push(byte);
            self.pushed += 1;
            if self.observe_chunk() {
                return true;
            }
            if self.history.len() == 2 * HISTORY_BYTES {
                self.trim();
            }
        }

        false
    }

    /// Records the chunk ending at the latest byte and returns whether its
    /// run now marks a loop.
    fn observe_chunk(&mut self) -> bool {
        let Some(start) = self.history.len().checked_sub(CHUNK_BYTES) else {
            return false;
        };
        let mut chunk = [0; CHUNK_BYTES];
        chunk.copy_from_slice(&self.history[start..]);
        let position = self.pushed - CHUNK_BYTES;
        let run = self
            .runs
            .entry(chunk)
            .and_modify(|run| run.continue_at(position))
            .or_insert_with(|| Run::starting_at(position));
        if !run.marks_loop(position) {
            return false;
        }
        let recent = run.recent();

        self.has_few_periods(&recent)
    }

    /// Returns whether the texts between consecutive `offsets` take at most
    /// [`MAX_DISTINCT_PERIODS`] forms. Every offset lies in the history,
    /// which outspans the latest occurrences of a run.
    fn has_few_periods(&self, offsets: &[usize]) -> bool {
        let mut periods: Vec<&[u8]> = offsets
            .windows(2)
            .map(|pair| &self.history[pair[0] - self.base..pair[1] - self.base])
            .collect();
        periods.sort_unstable();
        periods.dedup();

        periods.len() <= MAX_DISTINCT_PERIODS
    }

    /// Drops all but the latest [`HISTORY_BYTES`] of history, and every run
    /// last seen before them, which no later occurrence can continue.
    fn trim(&mut self) {
        self.history.drain(..HISTORY_BYTES);
        self.base += HISTORY_BYTES;
        let base = self.base;
        self.runs.retain(|_, run| run.last >= base);
    }
}

/// Consecutive occurrences of one chunk, each within [`MAX_GAP_BYTES`] of
/// the one before. The run counts an occurrence only when it starts at
/// least [`CHUNK_BYTES`] after the one counted before, so overlapping
/// occurrences inside one stretch of a single repeated byte count once.
struct Run {
    /// Occurrences counted in the run so far.
    count: usize,
    /// Offset of the latest occurrence, counted or not.
    last: usize,
    /// Offsets of the latest counted occurrences: counted occurrence `n` of
    /// the run is at `n % LOOP_OCCURRENCES`.
    ring: [usize; LOOP_OCCURRENCES],
    /// Offset of the run's first occurrence.
    start: usize,
}

impl Run {
    /// Starts a run with one occurrence at `position`.
    fn starting_at(position: usize) -> Self {
        let mut ring = [0; LOOP_OCCURRENCES];
        ring[0] = position;

        Self {
            count: 1,
            last: position,
            ring,
            start: position,
        }
    }

    /// Adds an occurrence at `position`, counting it unless it overlaps the
    /// latest counted one, or starts the run over when it falls too far
    /// after the latest occurrence.
    fn continue_at(&mut self, position: usize) {
        if position - self.last > MAX_GAP_BYTES {
            *self = Self::starting_at(position);

            return;
        }
        self.last = position;
        let latest_counted = self.ring[(self.count - 1) % LOOP_OCCURRENCES];
        if position - latest_counted >= CHUNK_BYTES {
            self.ring[self.count % LOOP_OCCURRENCES] = position;
            self.count += 1;
        }
    }

    /// Returns whether the run, ending at `position`, holds enough
    /// occurrences over a long enough stretch to be a loop.
    fn marks_loop(&self, position: usize) -> bool {
        self.count >= LOOP_OCCURRENCES && position + CHUNK_BYTES - self.start >= MIN_LOOP_BYTES
    }

    /// Returns the offsets of the run's latest [`LOOP_OCCURRENCES`] counted
    /// occurrences, oldest first; the run holds at least that many.
    fn recent(&self) -> [usize; LOOP_OCCURRENCES] {
        let oldest = self.count % LOOP_OCCURRENCES;

        std::array::from_fn(|step| self.ring[(oldest + step) % LOOP_OCCURRENCES])
    }
}

#[cfg(test)]
#[path = "repetition_test.rs"]
mod tests;
