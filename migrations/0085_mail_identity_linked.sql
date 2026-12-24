-- The notices when an identity is linked to an account and when the provider reports another
-- address for a known identity (card MAIL-1, finding AUTH-1; design 4.2.1).
--
-- Expand only (design 12.7, decision 42): the check of `mail_outbox.kind` takes two more values.
-- The previous release writes no such row. Its mail worker leaves a row of a kind that it does
-- not know for a worker that knows it, and gives it up after 24 hours, so a rolling deploy and a
-- rollback both work; the other mails are not held up. A row of the new kinds has no node and no
-- invitation, so the two other checks of the table stay as they are.
--
-- The table is small (rows go after 7 days), so the check of the existing rows is short.
alter table mail_outbox drop constraint mail_outbox_kind_check;
alter table mail_outbox add constraint mail_outbox_kind_check
    check (kind in ('share', 'invitation', 'issue_reveal', 'identity_linked',
                    'identity_email_changed'));
