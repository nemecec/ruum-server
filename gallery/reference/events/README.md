# Events between apps: an example

> **Events are not turned on yet.** A deploy refuses these two manifests (`409 runtime_not_ready`), and
> `events.publish` fails with the status `501`. This folder shows how the code will look. It is not a template:
> nobody can choose it in the gallery.

| Folder | What it shows |
|---|---|
| `receiver/` | An app that gets `orders.created`: `events.receive`, the table that drops a repeat (`orders.js`), and the job that forgets old IDs |
| `publisher/` | The parts of an app that publishes: `app.yaml`, and the table that holds events until they are published (`outbox.js`) |

The rules, in short:

1. **Everybody who may use your app can call the path of a subscription.** `events.receive` refuses all but Ruum.
2. **The same event can come again**, also while the first request still runs. Write its `id` to a table with a unique
   key, in the same transaction as the work. Answer a repeat as if it were new.
3. **Keep the IDs for at least 30 days**; the example keeps them for 90.
4. **`data` comes from another app.** Check it as you check the input of a person.
5. **Publish with an `idempotencyKey`**, from a table that you write in the transaction of the work.

All answers and errors: "Events between apps" in `sdk/node/README.md` of the Ruum repository.
