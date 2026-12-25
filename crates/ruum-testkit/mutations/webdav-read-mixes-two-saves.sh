# A WebDAV GET gives the bytes of a later save under the size and the entity tag of an earlier one
# (card SMALL-48).
DESCRIPTION="a WebDAV read does not check the content that it opened"
FILE="crates/ruum-webdav/src/file.rs"
PERL='s/\?\.revision != self\.node\.revision\s+\|\| content\.total_size != len\s+\{/?.revision != self.node.revision \&\& false {/'
TESTS="-p ruum-webdav --test dav a_get_never_mixes_two_saves -- --exact"
PLACEHOLDER=0
