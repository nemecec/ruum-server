// An app that receives `orders.created` from the app `shop`. See ../README.md: events are not turned on yet.

import http from "node:http";
import { DropEventError, UserTokenVerifier, configFromEnv, events, isOwnJob, withRuumUser } from "@ruum/app";
import pg from "pg";
import { forgetOldEvents, isOrder, saveOrder } from "./orders.js";

function log(template, fields) {
  process.stdout.write(JSON.stringify({ time: new Date().toISOString(), severity_number: 9, severity_text: "INFO", template, fields }) + "\n");
}

const pool = new pg.Pool({ connectionString: process.env.RUUM_BINDING_DB, max: 5 });
pool.on("error", () => {}); // the pool opens a new connection for the next query

const verifier = new UserTokenVerifier(configFromEnv()); // one for all helpers

const onOrder = events.receive({
  binding: "shop", // the same two values as in app.yaml
  topic: "orders.created",
  verifier,
  async handle(event) {
    // Another try would not make it an order. Ruum has no list of dropped events, so onFailure logs the ID.
    if (!isOrder(event.data)) throw new DropEventError();
    const isNew = await saveOrder(pool, event);
    log("event {event_id} handled, new: {is_new}", { event_id: event.id, is_new: isNew });
    // No error: Ruum gets 204, also for a repeat.
  },
  // Only the code of an error: its message can hold the values of a row.
  onFailure: ({ status, reason, id, error }) =>
    log("event {event_id} not handled: {reason} {status} {error_code}", { event_id: id ?? null, reason, status, error_code: error?.code ?? null }),
});

const app = withRuumUser(
  async (req, res, user) => {
    if (req.method === "POST" && req.url === "/jobs/forget") {
      if (!isOwnJob(user)) return void res.writeHead(403).end();
      await forgetOldEvents(pool);
      return void res.writeHead(204).end();
    }
    res.writeHead(404).end();
  },
  { verifier },
);

http
  .createServer((req, res) => {
    if (req.method === "GET" && req.url === "/healthz") return void res.end("ok\n");
    // Before withRuumUser: the token of an event is not a visitor, so withRuumUser refuses it.
    if (req.url === "/hooks/order") return onOrder(req, res);
    return app(req, res);
  })
  .listen(Number(process.env.PORT ?? 8080));
