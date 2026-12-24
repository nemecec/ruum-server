# The text of an SMTP refusal, which can hold the recipient, gets into the error that the outbox
# stores and logs (card MAIL-1, Kimi finding 4).
DESCRIPTION="the error of a send holds the reply of the relay"
FILE="crates/ruum-core/src/tenants/mail.rs"
PERL='s/expected \{code\}, got \{got\}/expected {code}, got {got} {line}/'
TESTS="-p ruum-core --lib tenants::mail::tests::a_refusal_of_the_relay_gives_its_code_only -- --exact"
PLACEHOLDER=0
