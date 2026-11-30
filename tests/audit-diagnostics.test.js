const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const app = fs.readFileSync(path.join(__dirname, "..", "dist", "app.js"), "utf8").replace(/\r\n/g, "\n");

test("copied diagnostics hide console addresses and preserve timestamps", () => {
  const fn = app.match(/function redactNetworkIdentifiers\(text\) \{[\s\S]*?\n\}/)?.[0];
  assert.ok(fn);
  const redact = new Function(fn + "\nreturn redactNetworkIdentifiers;")();
  assert.equal(
    redact("12:34:56 aa:bb:cc:dd:ee:ff AABBCCDDEEFF 192.168.1.1:9295 [fe80::abcd%en0]:9296"),
    "12:34:56 [console ID] [console ID] [IP address]:9295 [IP address]:9296"
  );
  assert.match(app, /navigator\.clipboard\.writeText\(redactNetworkIdentifiers\(text\)\)/);
  assert.match(app, /navigator\.clipboard\.writeText\(redactNetworkIdentifiers\(debugText\(\)\)\)/);
});
