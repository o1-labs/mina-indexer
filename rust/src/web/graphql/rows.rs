//! The rows a list or count query collects while it scans the store.
//!
//! A list query (`blocks`, `transactions`, ...) and its count companion
//! (`blocksCount`, ...) run the same dispatch, so that they apply the same
//! filters. [`Rows`] is what the dispatch collects into:
//!
//! - a list keeps its rows;
//! - a count only counts them. It used to keep every row of the result (the
//!   whole chain, for an unfiltered count) to take its length.
//!
//! [`Rows`] also carries the query's deadline. The resolvers are synchronous,
//! so the schema's execution timeout cannot stop one that is scanning: the
//! scan loops call [`Rows::check_deadline`] and stop with an error.

use std::time::{Duration, Instant};

/// The execution time limit of one query, as schema data. Absent: no limit.
#[derive(Debug, Clone, Copy)]
pub struct ScanTimeLimit(pub Duration);

/// A scan ran past the query's time limit
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanTimedOut {
    limit: Duration,
}

impl std::fmt::Display for ScanTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "query exceeded the {}s execution timeout: narrow the query",
            self.limit.as_secs()
        )
    }
}

impl std::error::Error for ScanTimedOut {}

#[derive(Debug)]
pub struct Rows<T> {
    rows: Vec<T>,

    /// Rows pushed, kept or not
    len: usize,
    keep: bool,

    /// When the scan started, and how long it may run
    limit: Option<(Instant, Duration)>,
}

impl<T> Rows<T> {
    /// Collect the rows of a list query
    pub fn list(limit: Option<ScanTimeLimit>) -> Self {
        Self::new(true, limit)
    }

    /// Count the rows of a count query, keeping none
    pub fn count(limit: Option<ScanTimeLimit>) -> Self {
        Self::new(false, limit)
    }

    fn new(keep: bool, limit: Option<ScanTimeLimit>) -> Self {
        Self {
            rows: Vec::new(),
            len: 0,
            keep,
            limit: limit.map(|limit| (Instant::now(), limit.0)),
        }
    }

    pub fn push(&mut self, row: T) {
        self.len += 1;
        if self.keep {
            self.rows.push(row);
        }
    }

    /// The number of rows pushed
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The rows kept: all of them for a list, none for a count
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.rows
    }

    /// The rows kept: all of them for a list, none for a count
    pub fn into_vec(self) -> Vec<T> {
        self.rows
    }

    /// Call once per scanned row, matching or not. Errors when the scan has
    /// run past the query's time limit.
    pub fn check_deadline(&self) -> Result<(), ScanTimedOut> {
        match self.limit {
            // reading the clock costs far less than reading one row
            Some((start, limit)) if start.elapsed() > limit => Err(ScanTimedOut { limit }),
            _ => Ok(()),
        }
    }
}

impl<T> Extend<T> for Rows<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for row in iter {
            self.push(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Rows, ScanTimeLimit};
    use std::time::Duration;

    #[test]
    fn a_list_keeps_its_rows_and_a_count_keeps_none() {
        let mut list = Rows::list(None);
        let mut count = Rows::count(None);
        for row in 0..5 {
            list.push(row);
            count.push(row);
        }

        assert_eq!((list.len(), count.len()), (5, 5));
        assert_eq!(list.into_vec(), vec![0, 1, 2, 3, 4]);
        assert!(count.into_vec().is_empty());
    }

    #[test]
    fn without_a_limit_a_scan_never_times_out() {
        let rows = Rows::<u8>::count(None);
        assert!(rows.check_deadline().is_ok());
    }

    #[test]
    fn a_scan_past_its_limit_stops_with_an_error() {
        let rows = Rows::<u8>::count(Some(ScanTimeLimit(Duration::ZERO)));
        std::thread::sleep(Duration::from_millis(5));

        let err = rows.check_deadline().expect_err("the scan is past its limit");
        assert_eq!(
            err.to_string(),
            "query exceeded the 0s execution timeout: narrow the query"
        );
    }

    #[test]
    fn a_scan_within_its_limit_goes_on() {
        let rows = Rows::<u8>::list(Some(ScanTimeLimit(Duration::from_secs(3600))));
        assert!(rows.check_deadline().is_ok());
    }
}
