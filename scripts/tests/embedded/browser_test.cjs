// Run in its own Node test process. Exercise the packaged browser page
// with a local WebSocket double and a grid of 8 x 19 pixel cells.
'use strict';
const assert = require('node:assert/strict');
const test = require('node:test');
const path = require('node:path');
const page = path.resolve('crates/croft-software-lang/src/web/page');
const model = require(path.join(page, 'term.js'));

function element() {
  const handlers = {};
  return {
    style: {}, classList: {add() {}, remove() {}}, focus() {},
    addEventListener(type, fn) { handlers[type] = fn; },
    emit(type, data = {}) {
      handlers[type]({preventDefault() {}, stopPropagation() {}, ...data});
    },
    getBoundingClientRect() { return {left: 0, top: 0}; },
    remove() { this.removed = true; },
  };
}

test('terminal rendering, input and observer controls', () => {
  let socket, frame, resize, terminal, copied, cleanUrl;
  const sent = [], painted = [], images = [], timers = new Map();
  const nodes = Object.fromEntries(
    'screen grid images input banner ro-bar ro-text ro-btn ro-detach'.split(' ').map(id => [id, element()])
  );
  const {screen, grid, input, banner} = nodes;
  grid.getContext = () => ({
    measureText: () => ({width: 80}), setTransform() {}, fillRect() {},
    fillText(c) { painted.push(c); },
  });
  nodes.images.appendChild = img => images.push(img);
  screen.clientWidth = 640;
  screen.clientHeight = 456;
  Object.defineProperty(globalThis, 'navigator', {value: {
    platform: 'Linux', clipboard: {async writeText(text) { copied = text; }},
  }, configurable: true});
  Object.assign(globalThis, {
    document: {getElementById: id => nodes[id], createElement: element},
    window: {...element(), isSecureContext: true, CroftTerm: {
      ...model, Terminal: class extends model.Terminal {
        constructor(...args) { super(...args); terminal = this; }
      },
    }},
    location: {protocol: 'https:', host: 'localhost', pathname: '/', search: '', hash: '#token=ab12'},
    history: {replaceState(_, title, url) { cleanUrl = url; }},
    setTimeout(fn, ms) { timers.set(ms, fn); return ms; },
    clearTimeout(ms) { timers.delete(ms); },
    requestAnimationFrame(fn) { frame = fn; },
    ResizeObserver: class { constructor(fn) { resize = fn; } observe() {} },
    WebSocket: class {
      constructor(url, protocols) {
        assert.equal(url, 'wss://localhost/');
        assert.deepEqual(protocols, ['croft', 'croft.token.ab12']);
        socket = this;
        this.readyState = 1;
      }
      send(data) { sent.push(typeof data === 'string' ? JSON.parse(data) : new TextDecoder().decode(data)); }
      close() { this.onclose(); }
    },
  });
  require(path.join(page, 'app.js'));
  assert.equal(cleanUrl, '/');
  socket.onopen();
  assert.deepEqual(sent.pop(), {t: 'hello', name: 'browser', cols: 80, rows: 24});
  const message = (t, fields) => socket.onmessage({data: JSON.stringify({t, ...fields})});
  const output = data => socket.onmessage({data: new TextEncoder().encode(data).buffer});
  output('\x1b]2;demo\x07\x1b[1;3;4;7;9;32mA\x1b[0m界');
  frame(0);
  frame(600);
  assert.equal(document.title, 'demo');
  assert.deepEqual(painted.slice(0, 2), ['A', '界']);
  terminal.onImage({key: 'kitty:1', x: 2, y: 1, cols: 4, rows: 2, data: 'AA=='});
  screen.clientWidth = 800;
  resize();
  assert.deepEqual(sent.pop(), {t: 'resize', cols: 100, rows: 24});
  assert.equal(images[0].style.left, '16px');
  terminal.onImageDelete({x: 3, y: 2});
  assert.ok(images[0].removed);
  terminal.onClipboard(btoa('copy'));
  assert.equal(copied, 'copy');

  message('self_role', {control: true});
  input.emit('compositionstart');
  input.emit('input', {inputType: 'insertText', data: 'pending'});
  input.emit('compositionend', {data: '界'});
  input.emit('paste', {clipboardData: {getData: () => 'paste'}});
  input.emit('input', {inputType: 'insertLineBreak'});
  input.emit('input', {inputType: 'deleteContentBackward'});
  input.emit('keydown', {key: 'ArrowRight'});
  screen.emit('wheel', {deltaMode: 1, deltaY: -1});
  assert.deepEqual(sent.splice(0), ['界', 'paste', '\r', '\x7f', '\x1b[C', '\x1b[A']);
  output('\x1b[?1002h\x1b[?1006h\x1b[?1004h');
  const point = {clientX: 9, clientY: 20, button: 0};
  screen.emit('mousedown', point);
  screen.emit('mousemove', {...point, clientX: 19});
  window.emit('mouseup', point);
  screen.emit('contextmenu');
  screen.emit('touchstart', {touches: [point]});
  screen.emit('touchmove', {touches: [{...point, clientY: 1}]});
  screen.emit('touchend', {changedTouches: [point]});
  assert.deepEqual(sent.splice(0), ['\x1b[<0;2;2M', '\x1b[<32;3;2M', '\x1b[<0;2;2m', '\x1b[<65;2;1M']);
  window.emit('focus');
  input.emit('focus');
  input.emit('blur');
  assert.deepEqual(sent.splice(0), ['\x1b[I', '\x1b[O']);

  message('self_role', {control: false});
  message('input_rejected');
  nodes['ro-btn'].emit('click');
  message('input_rejected');
  assert.ok(nodes['ro-btn'].disabled);
  message('control_request_pending');
  timers.get(10000)();
  assert.equal(nodes['ro-btn'].disabled, false);
  const chord = key => {
    input.emit('keydown', {key: 'k', ctrlKey: true});
    input.emit('keydown', {key, shiftKey: key === 'q'});
  };
  chord('a');
  assert.deepEqual(sent.splice(0), [{t: 'request_control'}, {t: 'request_control'}]);
  message('control_denied');
  timers.get(900)();
  assert.match(nodes['ro-text'].textContent, /denied/);
  chord('q');
  assert.deepEqual(sent.pop(), {t: 'detach'});
  assert.match(banner.textContent, /Detached/);
});

test('the Node reporter labels leaves, skips parent failures and separates output', async () => {
  const {default: report} = await import(path.resolve('crates/croft-software-widgets/assets/extensions/test-node/reporter.mjs'));
  const rows = [];
  for await (const line of report([
    {type: 'test:start', data: {name: 'suite', nesting: 0}},
    {type: 'test:stdout', data: {message: 'partial'}},
    {type: 'test:fail', data: {name: 'child', nesting: 1, details: {error: {message: 'failure'}}}},
    {type: 'test:pass', data: {name: 'todo', nesting: 1, todo: true}},
    {type: 'test:fail', data: {details: {type: 'suite'}}},
  ])) rows.push(line);
  assert.equal(rows.length, 3);
  assert.equal(rows[0], 'partial');
  const prefix = process.env.CROFT_NODE_TEST_PREFIX || 'croft:node ';
  assert.ok(rows[1].startsWith('\n' + prefix));
  assert.deepEqual(JSON.parse(rows[1].slice(1 + prefix.length)),
    {name: 'suite::child', status: 'fail', message: 'failure'});
  assert.equal(JSON.parse(rows[2].slice(prefix.length)).status, 'skip');
});
