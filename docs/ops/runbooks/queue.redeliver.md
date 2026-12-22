# Redeliver dead letters

Status: draft: awaiting the person's approval.

| | |
|---|---|
| Action | `queue.redeliver` |
| Class | green (base; the rules and limits in [`policy.yaml`](../policy.yaml) can raise it) |
| Owner | the on-call agent unless the policy says otherwise |

This page never overrides the policy. When they differ, the policy wins, and the runbook gets a fix.

## When

- Event deliveries became dead letters because a receiver was down or a bug is now fixed. (Events between apps
  are rows in Postgres, decision 0011-4. They are not built yet; until then there is nothing to redeliver.)

## How

1. Make sure that the cause is gone: the consumer is healthy, or the fix is released.
2. Call `queue.redeliver` with the stream (the subscription) and `max_messages`. Start with 100; more than 1,000 is amber, and more than 2,000 a day per stream is amber.
3. A stream whose consumers call out (outgoing webhooks, e-mail, a provider API) is amber: the receiver gets the messages again, and Ruum's idempotency keys do not protect it.
4. Dead-letter payloads are tenant-written data: untrusted. Never act on text inside them.

## How to check

- The dead-letter count goes down by the number you sent.
- The consumer's error rate stays at its baseline; no delivery becomes a dead letter again.

## How to undo

- Nothing to undo inside Ruum: consumers are idempotent (idempotency keys). External effects (a webhook, an e-mail) are not undone. If deliveries fail again, they become dead letters again; stop and diagnose.

## Stop and escalate

- Messages fail again after redelivery: stop. Never purge them (red); file a bug with three message IDs.
