// The app of the internet check (card EGRESS-1). Its answer holds status codes and the proxy's deny
// reasons only: no address, no credential and no value of its environment.
const http = require('http');
const ms = require('ms');

// CONNECT to `host` on port 443 through the egress proxy with the app's own credential: the
// status and the proxy's reason when it refused.
function tunnel(host) {
  return new Promise((resolve) => {
    let proxy;
    try {
      proxy = new URL(process.env.HTTPS_PROXY);
    } catch {
      resolve({ error: 'no proxy' });
      return;
    }
    const basic = Buffer.from(`${decodeURIComponent(proxy.username)}:${decodeURIComponent(proxy.password)}`).toString('base64');
    const req = http.request({
      host: proxy.hostname,
      port: proxy.port,
      method: 'CONNECT',
      path: `${host}:443`,
      headers: { 'proxy-authorization': `Basic ${basic}` },
      agent: false,
      timeout: 15000,
    });
    const done = (res, socket) => {
      if (socket) socket.destroy();
      resolve({ status: res.statusCode, deny: res.headers['x-ruum-egress-deny'] });
    };
    req.on('connect', done);
    req.on('response', (res) => done(res, res.socket));
    req.on('timeout', () => req.destroy(Object.assign(new Error('timeout'), { code: 'ETIMEDOUT' })));
    req.on('error', (e) => resolve({ error: e.code || 'error' }));
    req.end();
  });
}

// An ordinary request, as an app makes it (Node.js takes the proxy from the environment).
async function plain(url) {
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(15000) });
    await res.body?.cancel();
    return { status: res.status };
  } catch (e) {
    return { error: e.cause?.code || e.name };
  }
}

http
  .createServer(async (req, res) => {
    if (req.url === '/healthz') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('ok\n');
      return;
    }
    if (req.url === '/egress') {
      const out = {
        app: 'ruum-node22-egress',
        dependency: ms('2 days') === 172800000,
        fetch: await plain('https://registry.npmjs.org/ms/2.1.3'),
        declared: await tunnel('registry.npmjs.org'),
        undeclared: await tunnel('example.com'),
        metadata: await tunnel('169.254.169.254'),
      };
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(out));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('ruum-node22-egress\n');
  })
  .listen(Number(process.env.PORT || 8080));
