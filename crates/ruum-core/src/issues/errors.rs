//! The hook point of card O-3a: "open or count an error issue". The first occurrence of a
//! fingerprint opens a `monitoring` issue
//! ([`super::IssueService::file_platform_issue`] with the app as actor), and every later
//! occurrence counts into its row (`issues.occurrences`, `users`, `first_seen_at`,
//! `last_seen_at`; provider state, no version). O-3a writes this module; X-1 leaves it empty
//! so the two cards do not edit one file.
