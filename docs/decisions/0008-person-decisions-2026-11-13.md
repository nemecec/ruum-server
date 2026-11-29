# 0008: decisions of the person, 2026-11-13

Decided by the person after the run 9 digest. Not provisional.

1. **Personal workspaces get random slugs (backlog S-35).** A personal tenant no longer takes its
   slug from the display name ("<name>'s space"); it gets a neutral random slug (for example
   `ws-7k2m9q`, lower-case, fits the slug rules of docs/STEP3.md "Host names and slugs"). The person
   may choose a readable slug explicitly; the UI says that the slug is public (DNS, certificate
   transparency logs) and permanent. Team tenants keep name-based slugs. The next-free-number
   sequence must not reveal other tenants' names (random suffixes instead of `-2`, `-3`). Before
   the first public app.
2. **The deploy controller (backlog O-34, option a).** A small deploy controller in the cluster,
   in its own namespace with its own ServiceAccount, takes a release request (the commit and the two
   image digests), verifies the provenance itself, runs the migration step and the rollout. The
   deployer may only write release requests; it loses the rights to create Pods and Jobs in `ruum`.
   A card in the next run. Until it is merged, the deployer kubeconfig stays on the person's Mac
   only: no CI job, agent or other person deploys.
3. **Cards may add CI lines for their own tests (backlog T-42, 2026-11-14).** A card may add lines
   to `.github/workflows/ci.yml` when its own tests need them (a database role, a service, an
   environment variable, a suite line, a "require" flag so a test fails instead of skipping). The
   reviewer checks those lines like code: they must only make the card's tests run (never skip,
   weaken or remove other jobs), and they name the card in a comment. Changes to CI beyond that
   (new jobs, triggers, permissions, secrets) stay a card of their own.
4. **Static app files in their own bucket, read-only for the gateway (I6-3, 2026-11-21).** Static
   app files (the published apps' HTML, JavaScript, CSS, images, fonts) move out of the tenant blob
   bucket into a bucket of their own. Only the core writes to it; the Internet-facing gateway gets
   a read-only key scoped to that bucket and nothing else, so a compromised gateway can read only
   published app files and change nothing. Designed for production: on Hetzner, whose keys cannot
   be scoped, the static bucket lives on Garage (self-hosted, read-only per-bucket keys) or the
   gateway holds no key and fetches through short-lived links signed by the core. Until this card
   lands, staging serves no static files (no gateway bucket key is made).
5. **The Kubernetes runtime driver stays off until S-89 is fixed (2026-11-25).** Kimi's re-check
   of card I6-1 (run 15) showed that the S-83 admission rule binds a sandbox pod to "its own"
   Secret through the `ruum.instance` label, which the pod's creator sets. A holder of the
   runtime ServiceAccount's token (not only a fully compromised server) could create a pod with
   another instance's label and mount that instance's Secret. The person chose to turn the driver
   off (`runtime.kubernetes: false` in `charts/ruum`), so the server gets no token of
   `ruum/ruum-server`. It is turned on again only with an ownership binding that the creator
   cannot forge (backlog S-89; likely the in-sandbox supervisor that also fixes I6-20). Nothing
   is lost today: staging has no builder or registry, so node22 deploys are refused anyway.
   **Turned on (2026-11-29, the person: "Yes, turn them on").** The binding S-89 asked for exists
   (card I6-20), and the gate rows of cards I620-G and I620-R are built and Kimi-approved. The
   person turns on, on staging, the Kubernetes runtime driver, the cluster registry and the
   Kubernetes builder for node22 apps, following `deploy/staging/README.md` "Turning the
   Kubernetes runtime driver on" and "node22 apps on staging". Accepted while only test apps and
   test values run: the open rows of `docs/backlog/2026-11-26-i620.md` "Open after card I620-R"
   (I620-4, I620-5, I620-7, and I620-6 and I620-15, a hostile app's harm to its own run only) and
   of `docs/backlog/2026-11-28-i613.md` (among them I613-4, the registry keeps every image, and
   I613-5, plain HTTP to the registry on the private node network). Going back:
   `runtime.kubernetes: false` (and `runtime.builder: false`) and a deploy.
