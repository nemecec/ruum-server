// A fake egress proxy for tests/egress-check.sh: the answers of crates/ruum-egress to CONNECT for
// one registered pod (whoever connects to 127.0.0.1; 127.0.0.3 stands for the
// address of another registered pod, any other address for a pod without a registration) with the credential of argv 2. Prints its port.
const net = require('net');
const want = 'Basic ' + Buffer.from(process.argv[2]).toString('base64');
net
  .createServer((s) => {
    s.on('error', () => {});
    s.once('data', (d) => {
      const head = d.toString('latin1');
      const [, host, port] = /^CONNECT ([^ ]+):([0-9]+) /.exec(head) || [];
      const auth = (/^proxy-authorization: (.*)$/im.exec(head) || [])[1];
      const deny = (code, why) => s.end(`HTTP/1.1 ${code} No\r\nX-Ruum-Egress-Deny: ${why}\r\nContent-Length: 0\r\n\r\n`);
      if (s.localAddress.replace('::ffff:', '') === '127.0.0.3') return deny(407, 'credential');
      if (s.localAddress.replace('::ffff:', '') !== '127.0.0.1') return deny(403, 'unknown_source');
      if ((auth || '').trim() !== want) return deny(407, 'credential');
      if (port !== '443') return deny(403, 'port');
      if (/^[0-9.]+$/.test(host) || /\.local$/.test(host)) return deny(403, 'address');
      s.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    });
  })
  .listen(0, '0.0.0.0', function () {
    console.log(this.address().port);
  });
