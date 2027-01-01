// The work of one event, and the table that drops a repeat.

/** Whether `data` is what `orders.created` promises. The publisher is another app: its data is untrusted. */
export function isOrder(data) {
  return typeof data.order === "string" && /^[A-Za-z0-9-]{1,64}$/.test(data.order) && Number.isSafeInteger(data.total_cents);
}

/**
 * Keeps the order of an event. Returns `false` for an event that this app has already.
 *
 * The ID of the event and the work are in ONE transaction. So either both are there or none, also when the
 * app stops in the middle. The unique key decides, not a `select` before the work: Ruum can send the same event
 * again while the first request still runs. The second `insert` then waits for the first transaction.
 */
export async function saveOrder(pool, event) {
  const client = await pool.connect();
  try {
    await client.query("begin");
    const first = await client.query("insert into received_events (event_id) values ($1) on conflict (event_id) do nothing", [event.id]);
    if (first.rowCount === 1) {
      // The publisher can name one order in two events with two IDs: then the first one stays.
      await client.query("insert into orders (id, total_cents) values ($1, $2) on conflict (id) do nothing", [event.data.order, event.data.total_cents]);
    }
    await client.query("commit");
    client.release();
    return first.rowCount === 1;
  } catch (e) {
    client.release(true); // closes the connection, and so Postgres undoes the transaction
    throw e;
  }
}

/**
 * Forgets old IDs. At least 30 days must stay: an event can wait for 7 days, be a dead letter for 14 days,
 * and be tried for days again after a person sent it again. This app keeps them for 90 days: a row is small, and
 * an ID that is gone too early means that the work is done twice.
 */
export async function forgetOldEvents(pool) {
  await pool.query("delete from received_events where received_at < now() - interval '90 days'");
}
