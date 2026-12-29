# A publish cuts an open download instead of letting it go on until the old instance stops (card
# LR-3, design 9.11).
DESCRIPTION="a publish cuts an open HTTP answer"
FILE="crates/ruum-gateway/src/recheck.rs"
PERL='s/matches!\(self, Self::Denied \| Self::Silent\)/matches!(self, Self::Denied | Self::Silent | Self::Replaced)/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes"
PLACEHOLDER=0
