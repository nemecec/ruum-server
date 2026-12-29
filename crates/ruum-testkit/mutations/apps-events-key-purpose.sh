# App events are sealed with the key of the app secrets (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="app events are sealed with the key of the app secrets"
FILE="crates/ruum-core/src/privacy/keys.rs"
PERL='s/self\.key_for\(tenant\, PURPOSE_APP_EVENTS\)\.await\?\;\n        Ok\(AppEventKeys/self.key_for(tenant, PURPOSE_APP_SECRETS).await?;\n        Ok(AppEventKeys/'
TESTS="-p ruum-core --lib privacy::keys::tests::memory_tenant_keys_conform -- --exact"
PLACEHOLDER=0
