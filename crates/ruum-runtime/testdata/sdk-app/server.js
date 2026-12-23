// An app that uses the real SDK as a person would write it (card APP-ENV): it says who called it, and
// sets nothing that the platform promises to set (contracts/apps/README.md). tests/app_keys.rs runs
// it in the sandbox of both drivers.
import http from "node:http";
import { isOwnJob, withRuumUser } from "@ruum/app";

const signedIn = withRuumUser((req, res, user) => {
  res.writeHead(200, { "content-type": "application/json" });
  res.end(JSON.stringify({ sub: user.sub, actor: user.actor, own_job: isOwnJob(user) }));
});

http
  .createServer((req, res) => {
    if (req.url === "/healthz") return res.end("ok\n");
    // The log text of the app stays readable: the platform's values are public, not redacted.
    if (req.url === "/log") {
      console.log("this app is live, not preview");
      return res.end("ok\n");
    }
    return signedIn(req, res);
  })
  .listen(Number(process.env.PORT));
