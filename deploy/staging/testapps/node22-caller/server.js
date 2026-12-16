// The calling app of the runtime API check (card RT-DEPLOY). It prints no token and no value of
// its environment; its answer holds status codes, error codes and the called app's fixed text.
const http = require('http');
const fs = require('fs');

function token() {
  return fs.readFileSync(process.env.RUUM_TOKEN_FILE || '/var/run/ruum/token', 'utf8').trim();
}

// One GET with the workload token; answers { status } or { error } and the body for /hello.
function get(url) {
  return new Promise((resolve) => {
    let req;
    try {
      req = http.get(url, { headers: { authorization: `Bearer ${token()}` }, timeout: 10000 }, (res) => {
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
        bound: bound ? await get(`${bound}/hello`) : { error: 'no binding' },
        unbound: await get('http://nobinding.hello.ruum.internal/hello'),
      };
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(out));
      return;
    }
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('ruum-rtdeploy-caller\n');
  })
  .listen(Number(process.env.PORT || 8080));
