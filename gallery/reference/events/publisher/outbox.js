// Publishing without a loss. Ruum cannot join a publish with a transaction in the database of an app. So the app
// writes the event to a table in the transaction of the work, and publishes it from there.

/** Keeps an order and its event, in one transaction. Call {@link publishWaiting} after it. */
export async function addOrder(pool, order) {
  const client = await pool.connect();
  try {
    await client.query("begin");
    await client.query("insert into orders (id, total_cents) values ($1, $2)", [order.id, order.total_cents]);
    await client.query("insert into waiting_events (topic, data) values ($1, $2)", [
      "orders.created",
      JSON.stringify({ order: order.id, total_cents: order.total_cents }),
    ]);
    await client.query("commit");
    client.release();
  } catch (e) {
    client.release(true); // closes the connection, and so Postgres undoes the transaction
    throw e;
  }
}

/**
 * Publishes what waits. Call it after each change, and from a job (app.yaml) for what a failure left behind.
 * `publish` is `events.publish` of `@ruum/app`. Two calls at the same time do no harm: the key is the ID of the
 * row, so Ruum gives the second one the first answer. Ruum keeps a key for 24 hours.
 */
export async function publishWaiting(pool, publish) {
  const { rows } = await pool.query("select id, topic, data from waiting_events where refused is null order by id limit 100");
  for (const row of rows) {
    try {
      await publish(row.topic, row.data, { idempotencyKey: row.id });
    } catch (e) {
      // 409 (the key has another content, or too many subscribers), 400, 403, 413: another try gives the same
      // answer. A person must look at the row.
      if ([400, 403, 409, 413].includes(e?.status)) {
        await pool.query("update waiting_events set refused = $2 where id = $1", [row.id, e.code ?? String(e.status)]);
        continue;
      }
      // 429 (too many events, or no room), 501 (events are off), 503 or no answer: the next run tries again.
      return;
    }
    await pool.query("delete from waiting_events where id = $1", [row.id]);
  }
}
