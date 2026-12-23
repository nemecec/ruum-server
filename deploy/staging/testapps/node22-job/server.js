// The app of the check of scheduled jobs (card JOBS-1). The scheduler calls POST /jobs/tick every 5
// minutes. GET /jobs answers the runs that this instance got (IDs and times) and how many
// other callers it refused; no token and no value of its environment.
//
// A real app uses `isOwnJob` of @ruum/app after the SDK has checked the token's signature. This app has
// no dependency and does nothing with a job, so it only reads the claims: the same rule, without the
// signature. Nobody can send it a Ruum-User of their own (the gateway removes every incoming Ruum-*
// header; ops/jobs-check.sh tries it), but do not copy this.
const http = require('http');
const crypto = require('crypto');
const boot = crypto.randomUUID();
const runs = [];
let refused = 0;

function ownJob(token) {
  try {
    const c = JSON.parse(Buffer.from(String(token).split('.')[1], 'base64url').toString('utf8'));
    return (
      c.actor === 'app' &&
      c.env === 'live' &&
      /^app:[0-9a-f-]{36}$/.test(c.sub) &&
      c.sub === c.aud &&
      c.aud === process.env.RUUM_AUDIENCE &&
      !['api', 'scopes', 'on_behalf_of', 'chain'].some((k) => k in c)
    );
  } catch {
    return false;
  }
}

function json(res, status, body) {
  res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
  res.end(JSON.stringify(body));
}

http
  .createServer((req, res) => {
    if (req.url === '/healthz') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('ok\n');
      return;
    }
    if (req.method === 'POST' && req.url === '/jobs/tick') {
      req.resume();
      if (!ownJob(req.headers['ruum-user'])) {
        refused += 1;
        json(res, 403, { error: 'only the scheduler' });
        return;
      }
      // The run's ID, the same as in the platform's records.
      runs.push({ run: String(req.headers['ruum-request-id'] || ''), at: Math.floor(Date.now() / 1000) });
      if (runs.length > 100) runs.shift();
      json(res, 200, { ok: true });
      return;
    }
    if (req.method === 'GET' && req.url === '/jobs') {
      json(res, 200, { app: 'ruum-node22-job', boot, runs, refused });
      return;
    }
    json(res, 404, { error: 'not found' });
  })
  .listen(Number(process.env.PORT || 8080));
