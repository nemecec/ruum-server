# Platform-origin downloadContent sends raw MIME types instead of passive_content_type (card
# FILESAFE2). Rule: platform-origin downloads send non-passive MIME types as application/octet-stream.
DESCRIPTION="downloadContent omits passive_content_type on the platform origin"
FILE="crates/ruum-api/src/routes/blobs.rs"
PERL='s/let ct = if passive \{\n        passive_content_type\(&c\.content_type\)\n    \} else \{\n        c\.content_type\.as_str\(\)\n    \};/let ct = c.content_type.as_str();/'
TESTS="-p ruum-api --lib routes::blobs::tests::download_content_uses_passive_content_type_on_platform_origin -- --exact"
PLACEHOLDER=0
