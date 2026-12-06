//! Reports from the report widget (card X-2, with G-4): the `issue_reports` rows, the hold of
//! the raw copies and the `reporter_email` deletion. Empty in X-1: `getIssue` reads a report row
//! through [`super::store::IssueStore::report`] and shows it only to callers with `edit`.
