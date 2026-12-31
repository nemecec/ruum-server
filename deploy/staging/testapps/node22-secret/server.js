// The first-sandbox app of staging (card SBX-1). ops/first-sandbox-check.sh reads its log lines.
//
// At its start it prints the app secret SBX1_TEST_SECRET once on stdout and once on stderr. The
// sandbox supervisor must replace the value with "<hidden secret>" before the kubelet's log. The
// value must be the fixed fake test value below, never a real secret: the app says whether it is, and
// prints no other value.
//
// GET /healthz answers "ok". GET /proc1 tries to write to /proc/1/fd/1 (the supervisor's standard
// output) and answers the result; under gVisor the supervisor is not dumpable, so the write must
// be refused (EACCES).
const http = require('http');
const fs = require('fs');

// The fixed fake test value (not a secret; also in ops/first-sandbox-check.sh).
const TEST_VALUE = 'ruum-sbx1-fixed-test-value-0001';

console.log('sbx1-app=node22-secret');
const value = process.env.SBX1_TEST_SECRET;
if (value === undefined || value === '') {
  console.log('sbx1-secret-unset');
} else {
  console.log(`sbx1-secret-match=${value === TEST_VALUE ? 'yes' : 'no'}`);
  if (value === TEST_VALUE) {
    console.log(`sbx1-secret-out=${value}`);
    console.error(`sbx1-secret-err=${value}`);
  }
}

function proc1Write() {
  try {
    fs.writeFileSync('/proc/1/fd/1', 'sbx1-proc1-write\n');
    return 'proc1-write=allowed';
  } catch (e) {
    return `proc1-write=refused code=${e.code || 'unknown'}`;
  }
}

http
  .createServer((req, res) => {
    if (req.url === '/healthz') {
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end('ok\n');
      return;
    }
    if (req.url === '/proc1') {
      const result = proc1Write();
      console.log(result);
      res.writeHead(200, { 'content-type': 'text/plain' });
      res.end(`${result}\n`);
      return;
    }
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('ruum-node22-secret\n');
  })
  .listen(Number(process.env.PORT || 8080));
