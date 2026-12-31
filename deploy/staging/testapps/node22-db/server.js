// The app with a database of the data cluster check (card DATA-STG). ops/data-app-check.sh calls it
// inside its own sandbox (kubectl exec), so nothing here needs a sign-in; access is `platform`.
//
//   GET  /healthz    ok, without a database
//   GET  /state      how many rows, whether their e-mail addresses are pseudonyms, TLS
//   POST /add        one more row
//   POST /delete     every row goes (before a restore)
//   GET  /isolation  what this app must not reach with its own password: each line "refused", "OPEN", or
//                    "failed (<code>)" when something else than a refusal stopped the try; an error
//                    when the app's own connection does not work before and after them
//   GET  /memory     a query over the memory limit of a session: "refused" when Postgres says so
//
// No answer holds a value of the database, a password or an address.
import http from 'node:http';
import net from 'node:net';
import pg from 'pg';

const url = process.env.RUUM_BINDING_DB;
const pool = url ? new pg.Pool({ connectionString: url, max: 3, connectionTimeoutMillis: 10000 }) : null;
pool?.on('error', () => {});

// `denied`: the error that counts as a refusal. In the app's own database only "no right" (42501) is one: a
// table that is not there is none. A connection as somebody else, or to another place, is refused by any
// error (the pooler lets a client wait after a login that Postgres refused), but only while the app's own
// connection works: see isolation().
async function once(connectionString, sql, denied = () => true) {
  const c = new pg.Client({ connectionString, connectionTimeoutMillis: 5000 });
  c.on('error', () => {});
  try {
    await c.connect();
    await c.query(sql);
    return 'OPEN';
  } catch (e) {
    return denied(e) ? 'refused' : `failed (${e.code ?? 'no code'})`;
  } finally {
    await c.end().catch(() => {});
  }
}
const right = (e) => e.code === '42501';

// The app's own connection, made anew: without it no refusal means anything.
async function control() {
  if ((await once(url, 'select 1')) !== 'OPEN') throw Object.assign(new Error('no control'), { code: 'the own connection does not work' });
}

const reach = (host, port) =>
  new Promise((done) => {
    const s = net.connect({ host, port, timeout: 3000 });
    const end = (r) => {
      s.destroy();
      done(r);
    };
    s.on('connect', () => end('OPEN'));
    s.on('error', () => end('refused'));
    s.on('timeout', () => end('refused'));
  });

async function state() {
  const { rows } = await pool.query(
    "select count(*)::int as rows, count(*) filter (where email ~ '^p_[0-9a-f]{12}$')::int as pseudonyms, count(*) filter (where email like '%@example.test')::int as clear from people",
  );
  const u = new URL(url);
  return { ...rows[0], sslmode: u.searchParams.get('sslmode'), ca: u.searchParams.has('sslrootcert') };
}

async function isolation(query) {
  const as = (change) => {
    const u = new URL(url);
    change(u);
    return u.toString();
  };
  await control();
  const out = {
    // With this app's own role and password.
    'the database postgres': await once(as((u) => (u.pathname = '/postgres')), 'select 1'),
    'the database template1': await once(as((u) => (u.pathname = '/template1')), 'select 1'),
    'the console of the pooler': await once(as((u) => (u.pathname = '/pgbouncer')), 'show users'),
    'a connection without TLS': await once(as((u) => (u.search = '?sslmode=disable')), 'select 1'),
    'the engine role ruum_dbhost': await once(as((u) => (u.username = 'ruum_dbhost')), 'select 1'),
    'the list of passwords': await once(url, 'select rolpassword from pg_authid', right),
    'the pseudonym key': await once(url, 'select * from ruum_mask.key', right),
    'a program on the server': await once(url, "copy people from program 'id'", right),
  };
  // Another database and the addresses of the cluster, when the check names them.
  if (/^d_[0-9a-f]{16}$/.test(query.get('other') ?? '')) {
    out["another customer's database"] = await once(as((u) => (u.pathname = `/${query.get('other')}`)), 'select 1');
  }
  if (net.isIP(query.get('cluster') ?? '')) out['Postgres without the pooler'] = await reach(query.get('cluster'), 5432);
  await control();
  return out;
}

// 2 GB of work_mem is a setting that a session may ask for: the limit must not depend on it.
async function memory() {
  const c = await pool.connect();
  try {
    await c.query("set work_mem = '2GB'");
    await c.query('select count(*) from (select g from generate_series(1, 20000000) g order by md5(g::text)) s');
    return { query: 'OPEN' };
  } catch (e) {
    return { query: e.code === '53200' ? 'refused' : `failed (${e.code ?? 'no code'})` };
  } finally {
    c.release(true);
  }
}

const routes = {
  'GET /state': state,
  'GET /isolation': isolation,
  'GET /memory': memory,
  'POST /add': async () => {
    await pool.query("insert into people (email, note) values ('added@example.test', 'added')");
    return state();
  },
  'POST /delete': async () => {
    await pool.query('delete from people');
    return state();
  },
};

http
  .createServer(async (req, res) => {
    const u = new URL(req.url, 'http://app.invalid');
    if (u.pathname === '/healthz') return res.end('ok\n');
    const route = routes[`${req.method} ${u.pathname}`];
    if (!route) return res.end('ruum-node22-db\n');
    let status = 200;
    let body;
    try {
      if (!pool) throw Object.assign(new Error('no binding'), { code: 'RUUM_BINDING_DB is not set' });
      body = await route(u.searchParams);
    } catch (e) {
      status = 500;
      body = { error: e.code ?? 'failed' };
    }
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(`${JSON.stringify(body)}\n`);
  })
  .listen(Number(process.env.PORT || 8080));
