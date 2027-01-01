const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');

function element(tag) {
  return {
    tag, children: [], value: '', textContent: '',
    append(...items) { this.children.push(...items); },
    replaceChildren(...items) { this.children = items; },
    set innerHTML(_) { assert.fail('data must stay inert'); },
    words() { return this.textContent + this.children.map(el => el.words()).join(' '); },
  };
}

function open(nodes) {
  const ids = {};
  const document = {
    createElement: element,
    getElementById(id) { return ids[id] ??= element(id); },
  };
  document.getElementById('tree-data').textContent = JSON.stringify(nodes);
  const filename = path.resolve('src/app/web_preview/documents/data.js');
  vm.runInNewContext(fs.readFileSync(filename, 'utf8'), {document}, {filename});
  return ids;
}

function item(parent, key, kind, text = '') { return {parent, key, kind, text}; }

test('search matches nested values, escapes pointer components and never interprets markup', () => {
  const ui = open([
    item(null, '', 'object'), item(0, 'key~/x', 'array'), item(1, '0', 'string', '<b>Sample</b>'),
  ]);
  ui.query.value = 'samPLE';
  ui.query.oninput();
  assert.equal(ui.view.children.length, 1);
  ui.view.children[0].onclick();
  assert.equal(ui.pointer.value, '/key~0~1x/0');
  assert.equal(ui.query.value, '');
  assert.match(ui.view.words(), /<b>Sample<\/b>/);
  ui.up.onclick();
  assert.equal(ui.pointer.value, '/key~0~1x');
  ui.crumbs.children[0].onclick();
  assert.equal(ui.pointer.value, '');
  ui.query.value = 'absent';
  ui.query.oninput();
  assert.match(ui.view.words(), /No matches/);
});

test('records line up by field name and a table cell opens the correct leaf', () => {
  const ui = open([
    item(null, '', 'array'),
    item(0, '0', 'object'), item(1, '__proto__', 'number', '9007199254740993'),
    item(0, '1', 'object'), item(3, 'other', 'boolean', 'false'),
  ]);
  assert.equal(ui.mode.hidden, false);
  ui.mode.onclick();
  const table = ui.view.children[0];
  assert.equal(table.tag, 'table');
  assert.match(table.words(), /__proto__.*other.*9007199254740993.*false/);
  const last = table.children.at(-1).children.at(-1);
  assert.equal(last.children.length, 3);
  assert.equal(last.children[1].children.length, 0);
  last.children[2].children[0].onclick();
  assert.equal(ui.pointer.value, '/1/other');
  assert.match(ui.view.words(), /false/);
});

test('a long list pages and a search resets the offset', () => {
  const rows = Array.from({length: 82}, (_, n) => item(0, String(n), 'number', String(n)));
  const ui = open([item(null, '', 'array'), ...rows]);
  assert.equal(ui.view.children.length, 50);
  assert.equal(ui.prev.disabled, true);
  ui.next.onclick();
  assert.equal(ui.view.children.length, 32);
  assert.equal(ui.next.disabled, true);
  ui.query.value = '81';
  ui.query.oninput();
  assert.equal(ui.view.children.length, 1);
  assert.equal(ui.prev.disabled, true);
});
