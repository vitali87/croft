// Run the actual extension bridge with a browser console and a controllable clock.
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');
const filename = path.resolve(__dirname, '../../../src/app/web_preview/panel.js');
const marker = 'croft-panel-local:';
const source = fs.readFileSync(filename, 'utf8');
const sender = path.resolve(path.dirname(filename), 'messages.js');
const writeMessage = vm.runInNewContext('(' + fs.readFileSync(sender, 'utf8') + ')', {}, {filename:sender});

test('parsing a bridge does not install it on an ordinary page', () => {
  const context = {window:{}};
  assert.equal(vm.runInNewContext(source, context, {filename}), undefined);
  assert.equal(context.window.croft, undefined);
  assert.equal(typeof context.installPanel, 'function');
});

function page(limit = 48) {
  const sent = [];
  const timers = new Set();
  const window = {};
  const location = {href:'about:srcdoc'};
  const script = new vm.Script('(' + source + ')', {filename});
  script.runInNewContext({
    window, location, TextEncoder, console: {info:s => sent.push(s)},
    setTimeout(fn) { timers.add(fn); return fn; },
    clearTimeout(fn) { timers.delete(fn); }
  })(marker, limit, writeMessage);
  const post = value => window.croft.postMessage(value);
  return {window, location, sent, post, timers};
}

test('the panel bridge serializes calls and matches each reply exactly once', async () => {
  const {window, sent, post, timers} = page();
  assert.equal(typeof window.croft?.postMessage, 'function');
  const first = post({step:1});
  const second = post(false);
  assert.deepEqual(sent, [marker + '[1,{"step":1}]']);
  window[marker](0, true, 'stale');
  assert.equal(sent.length, 1);
  window[marker](1, true, 'ok');
  assert.equal(await first, 'ok');
  assert.equal(sent[1], marker + '[2,false]');
  window[marker](1, true, 'duplicate');
  window[marker](2, false, 'program refused');
  await assert.rejects(second, /program refused/);
  assert.equal(timers.size, 0);
});

test('the panel bridge refuses unrepresentable, oversized, and off-page messages', async () => {
  const {sent, post, location} = page();
  const invalid = post(undefined);
  assert.deepEqual(sent, []);
  await assert.rejects(invalid, /JSON/);
  await assert.rejects(post('🌧'.repeat(13)), /large/);
  const cycle = {};
  cycle.self = cycle;
  await assert.rejects(post(cycle), /circular/);
  location.href = 'https://example.invalid';
  await assert.rejects(post({}), /navigat/);
  assert.deepEqual(sent, []);
});

test('a blocked reply times out and cannot grow the queue indefinitely', async () => {
  const {window, timers, post, sent} = page();
  const requests = Array.from({length:8}, (_, i) => post(i));
  const ninth = post(9);
  assert.equal(timers.size, 1);
  await assert.rejects(Promise.race([ninth, new Promise(resolve => setImmediate(resolve))]), /busy/);
  assert.equal(sent.length, 1);
  [...timers][0]();
  await assert.rejects(requests.shift(), /timed out/);
  for (let i = 2; i <= 8; i++) window[marker](i, true, null);
  await Promise.all(requests);
  assert.equal(timers.size, 0);
});

test('fragment navigation keeps panel messages active only on the approved document', async () => {
  const {window, sent, post, location} = page();
  location.href = 'about:srcdoc#runs/818';
  const response = post(818);
  window[marker](1, true, 42);
  assert.equal(await response, 42);
  for (const address of ['about:srcdoc.evil#runs', 'about:srcdoc?other#runs', 'about:blank#runs']) {
    location.href = address;
    await assert.rejects(post(819), /navigat/);
  }
  assert.deepEqual(sent, [marker + '[1,818]']);
});

test('an 8 KiB Unicode message reaches the host in full and still counts as one call', async () => {
  const {window, sent, post} = page(8192);
  const text = 'x🌙'.repeat(1638);
  assert.equal(Buffer.byteLength(JSON.stringify(text)), 8192);
  const first = post(text);
  await assert.rejects(post(text + 'x'), /large/);
  const next = post(820);
  assert.ok(sent.length > 1);
  const parts = sent.map((line, i) => {
    const prefix = marker + (i === sent.length - 1 ? '=' : '+') + i + ':';
    assert.ok(line.length <= 1024 && line.startsWith(prefix));
    assert.equal(Buffer.from(line).toString(), line);
    return line.slice(prefix.length);
  });
  assert.deepEqual(JSON.parse(parts.join('')), [1, text]);
  window[marker](1, true, text);
  assert.equal(await first, text);
  assert.equal(sent.at(-1), marker + '[2,820]');
  window[marker](2, true, true);
  assert.equal(await next, true);
});
