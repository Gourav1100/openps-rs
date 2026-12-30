const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const app = fs.readFileSync(path.join(__dirname, "..", "dist", "app.js"), "utf8");
const code = app.slice(app.indexOf("let microphoneOn"), app.indexOf('listen("openps://microphone-off"'));

function harness() {
  const button = { setAttribute(name, value) { this[name] = value; } };
  const label = {};
  const state = { info: { microphone: true }, session: { state: "connected", takion_version: 14 } };
  const calls = [];
  const call = (cmd, args) => new Promise((finish) => calls.push({ cmd, args, finish }));
  const node = (id) => id === "microphone-btn" ? button : label;
  const { paintMicrophone, resetMicrophone } = new Function("$", "S", "call", "toast",
    code + "\nreturn { paintMicrophone, resetMicrophone };")(node, state, call, () => {});
  return { button, label, state, calls, paintMicrophone, resetMicrophone };
}

test("voice chat is opt-in, can be muted, and hides on an unsupported session", async () => {
  const h = harness();
  h.paintMicrophone();
  assert.equal(h.label.textContent, "Mic off");
  assert.equal(h.calls.length, 0);
  let action = h.button.onclick();
  assert.deepEqual(h.calls[0].args, { enabled: true });
  h.calls[0].finish([null, true]);
  await action;
  assert.equal(h.label.textContent, "Mic on");
  action = h.button.onclick();
  assert.deepEqual(h.calls[1].args, { enabled: false });
  h.calls[1].finish([null, false]);
  await action;
  assert.equal(h.button["aria-pressed"], "false");
  h.state.session.takion_version = 20;
  h.paintMicrophone();
  assert.equal(h.button.hidden, true);
});

test("a late permission completion cannot carry an enabled state across disconnect", async () => {
  const h = harness();
  const action = h.button.onclick();
  h.state.session.state = "closed";
  h.resetMicrophone();
  h.calls[0].finish([null, true]);
  await action;
  assert.equal(h.label.textContent, "Mic off");
  assert.equal(h.button.hidden, true);
  assert.equal(h.button.disabled, false);
});

test("denied permission leaves the local microphone state muted", async () => {
  const h = harness();
  const action = h.button.onclick();
  h.calls[0].finish(["Permission denied"]);
  await action;
  assert.equal(h.button["aria-pressed"], "false");
  assert.equal(h.button.disabled, false);
});
