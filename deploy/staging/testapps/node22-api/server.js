// The called app of the runtime API check (card RT-DEPLOY): GET /hello answers a fixed text and
// whether the internal gateway sent a Ruum-User header (never its value). No dependency.
const http = require('http');
http
  .createServer((req, res) => {
    if (req.url === '/healthz') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('ok\n');
      return;
    }
    if (req.url === '/hello') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ app: 'ruum-rtdeploy-api', ruum_user: Boolean(req.headers['ruum-user']) }));
      return;
    }
    res.writeHead(404);
    res.end();
  })
  .listen(Number(process.env.PORT || 8080));
