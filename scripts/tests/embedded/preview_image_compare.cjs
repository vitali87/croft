const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');

function page() {
  const ids = {};
  const document = {
    getElementById(id) {
      return ids[id] ??= {
        style: {}, value: '50', attrs: {},
        getBoundingClientRect: () => ({left: 100, width: 400}),
        setAttribute(key, value) { this.attrs[key] = String(value); },
        setPointerCapture(pointer) { this.captured = pointer; },
      };
    }
  };
  const filename = path.resolve('src/app/web_preview/documents/compare/view.js');
  vm.runInNewContext(fs.readFileSync(filename, 'utf8'), {document}, {filename});
  return ids;
}

test('swipe and blend share the slider but clear each other’s effects', () => {
  const ui = page();
  assert.equal(ui.divider.style.left, '50%');
  ui.amount.value = '75';
  ui.amount.oninput();
  assert.equal(ui.divider.style.left, '75%');
  assert.match(ui.before.style.clipPath, /25%/);
  ui.blend.onclick();
  assert.equal(ui.before.style.clipPath, 'none');
  assert.equal(ui.before.style.opacity, '0.75');
  ui.diff.onclick();
  assert.equal(ui.stage.className, 'diff');
  assert.equal(ui.adjust.hidden, true);
  ui.pair.onclick();
  assert.equal(ui.before.style.opacity, '1');
  assert.equal(ui.pair.attrs['aria-pressed'], 'true');
  assert.equal(ui.diff.attrs['aria-pressed'], 'false');
});

test('only the captured pointer can drag, and out-of-bounds drags clamp to the image', () => {
  const ui = page();
  ui.stage.onpointerdown({pointerId: 2, clientX: 200, button: 0});
  assert.equal(ui.stage.captured, 2);
  assert.equal(ui.divider.style.left, '25%');
  ui.stage.onpointermove({pointerId: 1, clientX: 150});
  assert.equal(ui.divider.style.left, '25%');
  ui.stage.onpointermove({pointerId: 2, clientX: 1000});
  assert.equal(ui.divider.style.left, '100%');
  ui.stage.onpointercancel({pointerId: 2});
  ui.stage.onpointermove({pointerId: 2, clientX: 0});
  assert.equal(ui.divider.style.left, '100%');
  ui.diff.onclick();
  ui.stage.onpointerdown({pointerId: 9, clientX: 0, button: 0});
  assert.equal(ui.stage.captured, 2);
});
