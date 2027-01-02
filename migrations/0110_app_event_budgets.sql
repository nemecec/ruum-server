-- Budgets, warnings and alarms of events between apps (card R-6d2;
-- docs/design-proposals/2026-12-22-app-events.md, section 20).
--
-- - `app_event_rates.resend_*`: the window of what the people of a receiving app send again.
-- - `app_event_usage.warned_at`: when the people who run the space were last told that its storage of
--   events fills up.
-- - `app_event_subscriptions.served_at`: when its last try ended. How long a due subscription waits for its
--   turn counts from here.
-- - `mail_outbox.kind` takes one more value.
--
-- Expand only (design 12.7, decision 42): columns that are null or have a fixed default, and a wider check. The
-- previous release neither reads nor writes them, and its mail worker leaves a kind that it does not know
-- (see migration 0085).
set local lock_timeout = '10s';

alter table app_event_rates
    add column resend_at    timestamptz not null default 'epoch',
    add column resend_count integer not null default 0 check (resend_count >= 0);
alter table app_event_usage add column warned_at timestamptz;
alter table app_event_subscriptions add column served_at timestamptz;

alter table mail_outbox drop constraint mail_outbox_kind_check;
alter table mail_outbox add constraint mail_outbox_kind_check
    check (kind in ('share', 'invitation', 'issue_reveal', 'identity_linked',
                    'identity_email_changed', 'identity_removed', 'event_storage'));
