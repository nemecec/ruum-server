# 0012: signing in to services outside Ruum with a Ruum account

Decided by the person in chat with the orchestrator on 2026-12-22 (source: item 6 of the panel's
backlog draft of that day). **Priority: low. Nothing is built.** The design that follows from these points
is a proposal: `docs/design-proposals/2026-12-22-outside-sign-in.md`.

## Decided by the person

1. A **platform admin approves** each outside service, for now. This may change later.
2. An **admin of the space** must also enable the service for the space.
3. The **space admin agrees** to the data that leaves Ruum, not each person. In a personal space the person
   is the admin, so enabling the service is their agreement.

## Proposed by the orchestrator, confirmed by the person

4. **Three levels of details:** a pseudonym for this service and the roles (default); also the name; also
   the e-mail. The application gives a reason for each detail. A service that wants more applies again,
   and space admins enable it again.
5. The person sees a **notice** at the first sign-in (what goes where, and who enabled it), without a consent
   button.
6. A public **page lists what Ruum's sign-in offers**, next to the standard discovery document
   (`/.well-known/openid-configuration`).
7. **Events** go to the service by a signed callback with retries, on existing standards (RFC 8417, RFC 8935,
   OpenID RISC and CAEP): access removed, roles changed, sign-out, account deleted. The service must confirm a
   deletion. An unconfirmed one shows to the platform admin. Ruum can tell and record, but cannot force a
   deletion at the service, so the duty is in the terms of the application.
8. **Recheck** without the person: set per service, 1 hour by default, from 5 minutes to 24 hours. A space admin
   may make it shorter. The callback removes access at once; the recheck covers a lost callback.

## Before it is live for real people

- A qualified person checks points 3 and 5 against privacy law.
- Accounts can be deleted (T-170), and the stored e-mail follows its owner (T-363) before the first service
  with e-mail.

"Sign in with another Ruum" (design 7.5) is something else: there, one Ruum trusts another Ruum. The two must
not share a label, and "Sign in with Ruum" already names the sign-in of apps on Ruum.
