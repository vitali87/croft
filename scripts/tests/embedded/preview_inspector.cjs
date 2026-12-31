// Run the exact script Croft injects, with a small, isolated DOM. No npm or
// browser installation is needed for the embedded helpers' coverage job.
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');

class Element extends EventTarget {
  constructor(name) {
    super();
    this.localName = name;
    this.children = [];
    this.attributes = new Map();
    this.dataset = {};
    this.style = {};
    this.value = '';
  }
  setAttribute(name, value) { this.attributes.set(name, String(value)); }
  getAttribute(name) { return this.attributes.get(name); }
  hasAttribute(name) { return this.attributes.has(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  getBoundingClientRect() { return {width:120, height:64, left:5, top:9}; }
  append(child) { this.children.push(child); child.parentElement = this; }
  replaceChildren() { this.children = []; }
  remove() {
    const p = this.parentElement;
    p.children = p.children.filter(el => el !== this);
  }
  attachShadow() { return this.shadowRoot = new Element('root'); }
  querySelector() { return this.children.find(el => el.getAttribute('aria-pressed') === 'true'); }
  click() { this.onclick(); }
}

test('inspect elements, filter and pick, redact request credentials, then detach', () => {
  const html = new Element('html');
  const button = new Element('button');
  button.id = 'add';
  button.setAttribute('class', 'primary');
  button.setAttribute('aria-label', '<Add task>');
  html.append(button);
  let capture;
  const panel = () => html.children.find(el => 'croftInspector' in el.dataset);
  const document = {
    createElement: tag => new Element(tag),
    documentElement: html, querySelector: panel,
    getElementsByTagName: () => [html, ...html.children],
    addEventListener(type, handler) { assert.equal(type, 'click'); capture = handler; },
    removeEventListener(type, handler) { assert.equal(handler, capture); capture = null; },
  };
  const performance = {
    getEntriesByType: type => type === 'navigation' ? [] : [
      {name:'broken'}, {name:'data:text/plain,private'},
      {name:'https://u:pw@demo.test/api?secret=x#fragment', initiatorType:'fetch',
       responseStatus:200, duration:1.2, startTime:0, transferSize:12,
       decodedBodySize:11, nextHopProtocol:'h2', responseEnd:1, responseStart:0},
    ]
  };
  const filename = path.resolve('src/app/web_preview/inspector.js');
  const run = () => vm.runInNewContext(fs.readFileSync(filename, 'utf8'), {
    document, Element, URL, Event, performance,
    getComputedStyle: () => ({getPropertyValue: name => name === 'display' ? 'flex' : ''}),
  }, {filename});
  run();
  const [, glow, bar] = panel().shadowRoot.children;
  const [nav, section] = bar.children;
  const [elements, network, pick, filter, refresh] = nav.children;
  const [list, detail] = section.children;
  assert.equal(list.children.length, 2);
  filter.value = 'primary';
  filter.oninput();
  assert.equal(list.children.length, 1);
  list.children[0].click();
  assert.match(detail.textContent, /aria-label = <Add task>/);
  assert.match(detail.textContent, /display: flex/);
  assert.equal(glow.style.width, '120px');
  network.click();
  refresh.click();
  assert.equal(list.children.length, 1);
  assert.match(detail.textContent, /https:\/\/demo.test\/api/);
  assert.match(detail.textContent, /200/);
  assert.doesNotMatch(detail.textContent, /pw|secret|fragment|private/);
  elements.click();
  capture({target:button}); // Normal page clicks pass through.
  pick.click();
  let prevented = false;
  capture({target:panel()});
  capture({target:button, preventDefault(){prevented=true;}, stopImmediatePropagation(){}});
  assert.ok(prevented);
  assert.match(detail.textContent, /<button>/);
  run(); // F12 toggles the inspector off and releases the capture listener.
  assert.equal(capture, null);
  assert.equal(panel(), undefined);
});
