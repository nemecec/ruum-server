// The calling app of the runtime API check (card RT-DEPLOY). It prints no token and no value of
// its environment; its answer holds status codes, error codes and the called app's fixed text.
const http = require('http');
const fs = require('fs');

function token() {
  return fs.readFileSync(process.env.RUUM_TOKEN_FILE || '/var/run/ruum/token', 'utf8').trim();
}

// One GET with the workload token; answers { status } or { error } and the body for /hello.
// With `host`, the request goes to the address of ruum.internal (the internal gateway) with that
// Host header: an app chooses its own Host, so the binding check of the runtime API is the
// boundary, not DNS (review of RT-DEPLOY, 2). `wait` is the request's timeout in milliseconds.
function get(url, host, wait = 10000) {
  return new Promise((resolve) => {
    let req;
    try {
      const headers = { authorization: `Bearer ${token()}` };
      if (host) headers.host = host;
      req = http.get(url, { headers, timeout: wait }, (res) => {
        let body = '';
        res.setEncoding('utf8');
        res.on('data', (c) => { if (body.length < 4096) body += c; });
        res.on('end', () => resolve({ status: res.statusCode, body: url.endsWith('/hello') ? body : undefined }));
      });
    } catch (e) {
      resolve({ error: e.code || 'error' });
      return;
    }
    req.on('timeout', () => req.destroy(Object.assign(new Error('timeout'), { code: 'ETIMEDOUT' })));
    req.on('error', (e) => resolve({ error: e.code || 'error' }));
  });
}

http
  .createServer(async (req, res) => {
    if (req.url === '/healthz') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('ok\n');
      return;
    }
    if (req.url === '/rtdeploy') {
      const bound = process.env.RUUM_BINDING_HELLO || '';
      const out = {
        app: 'ruum-rtdeploy-caller',
        binding_address: bound,
        self: await get('http://ruum.internal/v1/self'),
        // The bound call waits at most the internal gateway's call deadline (30 s), plus 5 s: the
        // gateway holds the call while a cold called app wakes (card INT-COLD). One try, no retry.
        bound: bound ? await get(`${bound}/hello`, undefined, 35000) : { error: 'no binding' },
        unbound: await get('http://nobinding.hello.ruum.internal/hello'),
        // The internal gateway's address with a Host that no binding of this app gives: a binding
        // name it does not have on the bound API, and its binding name on an API it is not bound to.
        forged_binding: await get('http://ruum.internal/hello', 'nobinding.hello.ruum.internal'),
        forged_api: await get('http://ruum.internal/hello', 'hello.nosuchapi.ruum.internal'),
      };
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(out));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('ruum-rtdeploy-caller\n');
  })
  .listen(Number(process.env.PORT || 8080));
