# A commenter sets the assignee of a new issue.
# Security rule: filing needs only comment on the folder, and a caller with only comment sets no
# assignee, status or links (decision 0006, open question 7; card X-1).
DESCRIPTION="createIssue lets a caller with only comment set the assignee"
FILE="crates/ruum-core/src/issues/service.rs"
PERL='s/            if req\.assignee\.is_some\(\) \{/            if false \&\& req.assignee.is_some() {/'
TESTS="-p ruum-core --lib issues::tests::a_commenter_files_but_sets_no_assignee_status_or_links -- --exact"
PLACEHOLDER=0
