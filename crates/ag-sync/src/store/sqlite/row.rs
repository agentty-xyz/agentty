//! Rows: the cells a table holds, written and read one value at a time, and
//! the statements that bring a database to the rows a snapshot holds.
//!
//! A table is described once by its [`Table`]: the statements follow from
//! it, so a store never spells a column twice. Counts, times, and
//! identifiers are unsigned 64-bit values that a cell holds by their bits,
//! so every value round-trips and none is refused.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::query::Query;
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row as _, Sqlite, SqliteConnection};

use super::SqliteError;

/// Bytes of one little-endian `f32`, which a vector is stored as a sequence
/// of.
const FLOAT_BYTES: usize = 4;

/// One value of a row.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Cell {
    /// Bytes.
    Blob(Vec<u8>),
    /// A signed 64-bit integer, or an unsigned one by its bits.
    Int(i64),
    /// No value.
    Null,
    /// Text.
    Text(String),
}

impl Cell {
    /// Returns the cell holding `value` by its bits.
    pub(super) fn int(value: u64) -> Self {
        Self::Int(i64::from_le_bytes(value.to_le_bytes()))
    }
}

/// What a column holds, which decides how a database value is read.
#[derive(Clone, Copy, Debug)]
pub(super) enum Kind {
    /// Bytes.
    Blob,
    /// An integer.
    Int,
    /// Text.
    Text,
}

/// A table of the database: its columns in order, of which the first `key`
/// identify a row, and the order its rows are read in.
#[derive(Debug)]
pub(super) struct Table {
    /// Every column with what it holds.
    pub(super) columns: &'static [(&'static str, Kind)],
    /// How many leading columns identify a row.
    pub(super) key: usize,
    /// The table's name.
    pub(super) name: &'static str,
    /// The `ORDER BY` terms rows are read in.
    pub(super) order: &'static str,
}

impl Table {
    /// Returns the rows of the table, in its order, of those whose column
    /// holds the value when `filter` names both.
    pub(super) async fn select(
        &self,
        connection: &mut SqliteConnection,
        filter: Option<(&str, &Cell)>,
    ) -> Result<Vec<Row>, SqliteError> {
        let names: Vec<&str> = self.columns.iter().map(|(name, _)| *name).collect();
        let condition = filter.map_or(String::new(), |(column, _)| format!(" WHERE {column} = ?"));
        let statement = format!(
            "SELECT {} FROM {}{condition} ORDER BY {}",
            names.join(", "),
            self.name,
            self.order
        );
        let mut query = sqlx::query(AssertSqlSafe(statement));
        if let Some((_, value)) = filter {
            query = bind(query, value);
        }
        let rows = query.fetch_all(&mut *connection).await?;

        rows.iter().map(|row| self.read(row)).collect()
    }

    /// Returns the cells of `row`, each read as its column holds.
    fn read(&self, row: &SqliteRow) -> Result<Row, SqliteError> {
        let mut cells = Vec::with_capacity(self.columns.len());
        for (index, (_, kind)) in self.columns.iter().enumerate() {
            cells.push(match kind {
                Kind::Blob => row
                    .try_get::<Option<Vec<u8>>, _>(index)?
                    .map_or(Cell::Null, Cell::Blob),
                Kind::Int => row
                    .try_get::<Option<i64>, _>(index)?
                    .map_or(Cell::Null, Cell::Int),
                Kind::Text => row
                    .try_get::<Option<String>, _>(index)?
                    .map_or(Cell::Null, Cell::Text),
            });
        }

        Ok(Row(cells))
    }

    /// Deletes the row `key` identifies.
    async fn delete(
        &self,
        connection: &mut SqliteConnection,
        key: &[Cell],
    ) -> Result<(), SqliteError> {
        let terms: Vec<String> = self.columns[..self.key]
            .iter()
            .map(|(name, _)| format!("{name} = ?"))
            .collect();
        let statement = format!("DELETE FROM {} WHERE {}", self.name, terms.join(" AND "));
        let mut query = sqlx::query(AssertSqlSafe(statement));
        for cell in key {
            query = bind(query, cell);
        }
        query.execute(&mut *connection).await?;

        Ok(())
    }

    /// Writes `row`, replacing the row with its key.
    async fn upsert(
        &self,
        connection: &mut SqliteConnection,
        row: &Row,
    ) -> Result<(), SqliteError> {
        let names: Vec<&str> = self.columns.iter().map(|(name, _)| *name).collect();
        let marks = vec!["?"; names.len()];
        let statement = format!(
            "INSERT OR REPLACE INTO {} ({}) VALUES ({})",
            self.name,
            names.join(", "),
            marks.join(", ")
        );
        let mut query = sqlx::query(AssertSqlSafe(statement));
        for cell in &row.0 {
            query = bind(query, cell);
        }
        query.execute(&mut *connection).await?;

        Ok(())
    }
}

/// Returns `query` with `cell` bound as its next parameter.
fn bind<'query>(
    query: Query<'query, Sqlite, <Sqlite as sqlx::Database>::Arguments>,
    cell: &Cell,
) -> Query<'query, Sqlite, <Sqlite as sqlx::Database>::Arguments> {
    match cell {
        Cell::Blob(bytes) => query.bind(bytes.clone()),
        Cell::Int(value) => query.bind(*value),
        Cell::Null => query.bind(None::<i64>),
        Cell::Text(text) => query.bind(text.clone()),
    }
}

/// The cells of one row of a table, in the order of its columns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Row(Vec<Cell>);

impl Row {
    /// Returns a row with no cell yet.
    pub(super) fn new() -> Self {
        Self(Vec::new())
    }

    /// Appends the number `value`.
    pub(super) fn int(mut self, value: u64) -> Self {
        self.0.push(Cell::int(value));

        self
    }

    /// Appends the number `value`, or no value.
    pub(super) fn opt_int(mut self, value: Option<u64>) -> Self {
        self.0.push(value.map_or(Cell::Null, Cell::int));

        self
    }

    /// Appends the flag `value` as a number.
    pub(super) fn flag(self, value: bool) -> Self {
        self.int(u64::from(value))
    }

    /// Appends the text `value`.
    pub(super) fn text(mut self, value: &str) -> Self {
        self.0.push(Cell::Text(value.to_owned()));

        self
    }

    /// Appends the text `value`, or no value.
    pub(super) fn opt_text(mut self, value: Option<&str>) -> Self {
        self.0
            .push(value.map_or(Cell::Null, |text| Cell::Text(text.to_owned())));

        self
    }

    /// Appends `bytes`.
    pub(super) fn blob(mut self, bytes: &[u8]) -> Self {
        self.0.push(Cell::Blob(bytes.to_vec()));

        self
    }

    /// Appends `vector` as little-endian `f32` values.
    pub(super) fn vector(self, vector: &[f32]) -> Self {
        let bytes: Vec<u8> = vector
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();

        self.blob(&bytes)
    }

    /// Appends `value` as JSON text.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` has no JSON form.
    pub(super) fn json<Value: Serialize>(mut self, value: &Value) -> Result<Self, SqliteError> {
        self.0.push(Cell::Text(serde_json::to_string(value)?));

        Ok(self)
    }

    /// Appends `value` as JSON text, or no value.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` has no JSON form.
    pub(super) fn opt_json<Value: Serialize>(
        mut self,
        value: Option<&Value>,
    ) -> Result<Self, SqliteError> {
        self.0.push(match value {
            Some(value) => Cell::Text(serde_json::to_string(value)?),
            None => Cell::Null,
        });

        Ok(self)
    }

    /// Returns the cells the row's key is.
    fn key(&self, table: &Table) -> Vec<Cell> {
        self.0[..table.key].to_vec()
    }

    /// Returns a reader of the row's cells from the first.
    pub(super) fn cells(&self) -> Cells<'_> {
        Cells(self.0.iter())
    }
}

/// A reader of a row's cells in order.
pub(super) struct Cells<'row>(std::slice::Iter<'row, Cell>);

impl Cells<'_> {
    /// Reads the next cell, which a malformed row may lack.
    fn take(&mut self) -> Result<&Cell, SqliteError> {
        self.0.next().ok_or(SqliteError::Malformed)
    }

    /// Reads a number.
    pub(super) fn int(&mut self) -> Result<u64, SqliteError> {
        self.opt_int()?.ok_or(SqliteError::Malformed)
    }

    /// Reads a number, or no value.
    pub(super) fn opt_int(&mut self) -> Result<Option<u64>, SqliteError> {
        match self.take()? {
            Cell::Int(value) => Ok(Some(u64::from_le_bytes(value.to_le_bytes()))),
            Cell::Null => Ok(None),
            Cell::Blob(_) | Cell::Text(_) => Err(SqliteError::Malformed),
        }
    }

    /// Reads a flag.
    pub(super) fn flag(&mut self) -> Result<bool, SqliteError> {
        Ok(self.int()? != 0)
    }

    /// Reads text.
    pub(super) fn text(&mut self) -> Result<String, SqliteError> {
        self.opt_text()?.ok_or(SqliteError::Malformed)
    }

    /// Reads text, or no value.
    pub(super) fn opt_text(&mut self) -> Result<Option<String>, SqliteError> {
        match self.take()? {
            Cell::Text(text) => Ok(Some(text.clone())),
            Cell::Null => Ok(None),
            Cell::Blob(_) | Cell::Int(_) => Err(SqliteError::Malformed),
        }
    }

    /// Reads bytes.
    pub(super) fn blob(&mut self) -> Result<Vec<u8>, SqliteError> {
        match self.take()? {
            Cell::Blob(bytes) => Ok(bytes.clone()),
            Cell::Int(_) | Cell::Null | Cell::Text(_) => Err(SqliteError::Malformed),
        }
    }

    /// Reads a vector of little-endian `f32` values.
    pub(super) fn vector(&mut self) -> Result<Vec<f32>, SqliteError> {
        let bytes = self.blob()?;
        let (chunks, remainder) = bytes.as_chunks::<FLOAT_BYTES>();
        if !remainder.is_empty() {
            return Err(SqliteError::Malformed);
        }

        Ok(chunks
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect())
    }

    /// Reads a value stored as JSON text.
    pub(super) fn json<Value: DeserializeOwned>(&mut self) -> Result<Value, SqliteError> {
        Ok(serde_json::from_str(&self.text()?)?)
    }

    /// Reads a value stored as JSON text, or no value.
    pub(super) fn opt_json<Value: DeserializeOwned>(
        &mut self,
    ) -> Result<Option<Value>, SqliteError> {
        match self.opt_text()? {
            Some(text) => Ok(Some(serde_json::from_str(&text)?)),
            None => Ok(None),
        }
    }
}

/// Every row a store holds of the projects and tokens it loaded, or will
/// hold after an operation, by table and key.
#[derive(Debug, Default)]
pub(super) struct Snapshot(BTreeMap<(&'static str, Vec<Cell>), (&'static Table, Row)>);

impl Snapshot {
    /// Adds `row` of `table`.
    pub(super) fn insert(&mut self, table: &'static Table, row: Row) {
        self.0.insert((table.name, row.key(table)), (table, row));
    }

    /// Brings the database to the rows of `after`, given that it holds the
    /// rows of `self`: deletes the rows `after` lacks and writes the ones it
    /// changes or adds.
    pub(super) async fn apply(
        &self,
        after: &Self,
        connection: &mut SqliteConnection,
    ) -> Result<(), SqliteError> {
        for (key, (table, _)) in &self.0 {
            if !after.0.contains_key(key) {
                table.delete(connection, &key.1).await?;
            }
        }
        for (key, (table, row)) in &after.0 {
            if self.0.get(key).is_none_or(|(_, held)| held != row) {
                table.upsert(connection, row).await?;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "row_test.rs"]
mod tests;
