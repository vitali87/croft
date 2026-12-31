// Exercise the actual injected runner in a small DOM with no network.
const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');
const filename = path.resolve(__dirname, '../../../src/app/web_preview/check.js');
const runner = fs.readFileSync(filename, 'utf8');
const sender = path.resolve(path.dirname(filename), 'messages.js');
const writeMessage = vm.runInNewContext('(' + fs.readFileSync(sender, 'utf8') + ')', {}, {filename:sender});

test('the embedded runner declares a callable entry point and does nothing until invoked', () => {
  const context = {};
  assert.equal(vm.runInNewContext(runner, context, {filename}), undefined);
  assert.equal(typeof context.checkPage, 'function');
});

class Element extends EventTarget {
  constructor(name, type = name) {
    super();
    this.id = name;
    this.type = type;
    this.localName = name;
    this.tagName = name.toUpperCase();
    this.innerText = name;
    this.checked = false;
  }
  get value() { return this.result; }
  set value(value) { this.result = value; }
  getBoundingClientRect() { return {x:2, y:3, width:this.hidden ? 0 : 20, height:10}; }
  getAttribute(name) { return this[name]; }
  closest() { return this.href ? this : null; }
  focus() { this.focused = true; }
  matches(q) {
    if (q === ':disabled') return !!this.disabled;
    if (q.includes('checkbox')) return this.type === 'checkbox';
    return this.localName === 'button';
  }
  click() { this.checked = !this.checked; }
  scrollIntoView() { this.scrolled = true; }
}

function page() {
  const elements = {
    task: new Element('input','text'), notes: new Element('textarea'),
    add: new Element('button'), done: new Element('input','checkbox'),
    mode: new Element('select'), hidden: new Element('input','hidden'),
    secret: new Element('input','password'), link: new Element('a')
  };
  elements.mode.options = [{value:'A',disabled:true},{value:'B'}];
  elements.hidden.hidden = true;
  elements.secret.value = 'NEVER_PRINT';
  elements.link.href = 'https://outside.invalid/';
  const location = new URL('http://localhost:9010/tasks?key=SECRET');
  const document = {
    title:' Checklist ', body:{innerText:'Two   tasks'},
    querySelectorAll(q) {
      if (q === '[') throw new Error('invalid');
      if (q === 'all' || q.startsWith('a[href]')) return Object.values(elements);
      return elements[q] ? [elements[q]] : [];
    }
  };
  const lines = [];
  const context = {
    document, location, URL, Event, HTMLInputElement:Element, HTMLTextAreaElement:Element,
    innerWidth:800, innerHeight:600, getComputedStyle:()=>({visibility:'visible',opacity:'1'}),
    performance:{
      now:()=>context.now,
      getEntriesByType:()=>[{name:'/data?q=SECRET',duration:23},{name:'https://outside.invalid/test',duration:7}]
    },
    now:0, setTimeout(done,n){ context.now+=n; done(); },
    console:{info:s=>lines.push(s)}
  };
  const run = vm.runInNewContext('(' + runner + ')',context,{filename});
  async function check(steps,timeout=4000){
    const start = lines.length;
    await run({origin:'http://localhost:9010', marker:'sample:', steps, timeout}, writeMessage);
    const sent = lines.slice(start);
    if (!sent.length) return;
    const output = sent.map((line, i) => {
      let prefix = 'sample:';
      if (sent.length > 1) prefix += (i === sent.length - 1 ? '=' : '+') + i + ':';
      assert.ok(line.startsWith(prefix));
      return line.slice(prefix.length);
    });
    return JSON.parse(output.join(''));
  }
  return {check, context, elements, lines};
}

test('steps produce a bounded visual report without values or query strings', async () => {
  const {check,elements} = page();
  const events = [];
  for (const type of ['input','change']) elements.task.addEventListener(type, e=>events.push(e.type));
  const steps=[
    {action:'wait',selector:'task'}, {action:'scroll',selector:'task'},
    {action:'fill',selector:'task',value:'milk'}, {action:'fill',selector:'notes',value:'bread'},
    {action:'click',selector:'add'}, {action:'check',selector:'done',checked:true},
    {action:'select',selector:'mode',value:'B'}, {action:'expect',selector:'add',text:'button'},
    {action:'count',selector:'all',count:8}
  ];
  const report = await check(steps);
  assert.equal(report.error,null);
  assert.equal(report.completed,steps.length);
  assert.equal(report.path,'/tasks');
  assert.equal(report.text,'Two tasks');
  assert.equal(report.elements.length,7);
  assert.equal(report.resources[0].path,'/data');
  assert.equal(report.resources[1].path,'(external)');
  assert.doesNotMatch(JSON.stringify(report),/NEVER_PRINT|SECRET|milk|bread/);
  assert.deepEqual(events,['input','change']);
  assert.equal(elements.task.value,'milk');
  assert.equal(elements.notes.value,'bread');
  assert.equal(elements.mode.value,'B');
  assert.equal(elements.done.checked,true);
  assert.equal(elements.add.checked,true);
  assert.equal(elements.task.focused,true);
  assert.equal(elements.task.scrolled,true);
});

test('invalid or ambiguous actions fail before the next action',async () => {
  const {check,elements} = page();
  const click={action:'click',selector:'add'};
  for (const [action,selector] of [
    ['click','all'],['click','link'],['click','['],['wait','absent'],['wait','hidden'],
    ['fill','secret'],['select','mode'],['expect','task'],['count','task'],
    ['check','task'],['unsupported','task']
  ]) {
    const report=await check([{action,selector,value:'A',text:'missing',count:9},click],100);
    assert.equal(report.ok,false,action+' '+selector);
    assert.match(report.error,/^Step 1/);
    assert.equal(elements.add.checked,false);
  }
  elements.add.disabled=true;
  assert.match((await check([click])).error,/disabled/);
  elements.done.click=()=>{};
  assert.match((await check([{action:'check',selector:'done',checked:true}])).error,/state/);
  assert.match((await check([click],-1)).error,/deadline/);
});

test('a changed origin cancels actions and a failed report cannot look successful', async () => {
  const {check,context,elements}=page();
  context.performance.getEntriesByType=()=>{ throw new Error('unavailable'); };
  assert.equal((await check([])).ok,false);
  context.location.href='https://outside.invalid/';
  assert.equal(await check([{action:'click',selector:'add'}]),undefined);
  assert.equal(elements.add.checked,false);
});

test('large reports cross the console in order without splitting Unicode characters', async () => {
  const {check, context, lines} = page();
  const text = 'x🌙'.repeat(1100);
  context.document.body.innerText = text;
  assert.equal((await check([])).text, text);
  assert.ok(lines.length > 1);
  for (const line of lines) {
    assert.ok(line.length <= 1024, 'TGK truncates long console entries');
    assert.equal(Buffer.from(line).toString(), line);
  }
});

test('report field limits never leave an unpaired surrogate in JSON', async () => {
  const {check, context} = page();
  context.document.title = 'A'.repeat(255) + '🌙';
  context.document.body.innerText = 'x'.repeat(4095) + '🌙';
  const report = await check([]);
  assert.equal(report.title, 'A'.repeat(255));
  assert.equal(report.text, 'x'.repeat(4095));
});
