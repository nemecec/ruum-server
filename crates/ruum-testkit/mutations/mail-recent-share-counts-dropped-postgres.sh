# A share mail that never went out holds back the next one (card PROVSAFE).
DESCRIPTION="nobody gets the mail of a share"
FILE="crates/ruum-core/src/mailing/outbox.rs"
PERL='s/and dropped_at is null and given_up_at is null \\\n         and coalesce/and coalesce/'
TESTS="-p ruum-core --lib sharing::conformance::postgres_only_a_sent_share_mail_holds_back_the_next -- --exact"
PLACEHOLDER=0
