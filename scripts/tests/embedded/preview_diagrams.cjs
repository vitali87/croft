const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const fs = require('node:fs');
const path = require('node:path');

test('a failed fence preserves its source and the next diagram pans and zooms', async () => {
  const wrappers = [];
  const blocks = ['broken', 'flowchart TD\n a-->b'].map(textContent => ({
    textContent, parentElement: {hidden:false, before(el) {wrappers.push(el);}}
  }));
  const svg = {style:{},viewBox:{baseVal:{width:400,height:800}}};
  const document = {
    querySelectorAll: () => blocks,
    createElement: () => ({
      clientWidth:400,children:[], append(...nodes) { this.children.push(...nodes); },
      querySelector(selector) {assert.equal(selector,'svg');return svg;},
      setPointerCapture(id) {this.pointer = id;},
      scrollIntoView({block}) {this.align = block;},
      scrollTo(x,y) {this.scrollLeft=x;this.scrollTop=y;}
    })
  };
  const mermaid = {
    initialize(options) {assert.equal(options.securityLevel, 'strict');},
    async render(id, source) {
      if (source === 'broken') throw new Error('invalid graph');
      assert.equal(id, 'croft-graph-1');
      return {svg:'<svg></svg>'};
    },
  };
  let resize;
  const addEventListener = (name, fn) => { assert.equal(name, 'resize'); resize = fn; };
  const filename=path.resolve('src/app/web_preview/documents/diagrams.js');
  vm.runInNewContext(fs.readFileSync(filename,'utf8'),{document,mermaid,innerHeight:500,addEventListener},{filename});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(wrappers[0].textContent,'Mermaid: invalid graph');
  assert.equal(blocks[0].parentElement.hidden,false);
  const [toolbar,pane] = wrappers[1].children;
  assert.equal(blocks[1].parentElement.hidden,true);
  const [shrink, enlarge, fit, source] = toolbar.children;
  assert.equal(svg.style.width, '175px');
  enlarge.onclick();
  assert.equal(svg.style.width,'219px');
  resize();
  shrink.onclick();
  assert.equal(svg.style.width,'175px');
  assert.equal(wrappers[1].align, undefined);
  fit.onclick();
  assert.equal(wrappers[1].align, 'nearest');
  pane.onpointerdown({button:2});
  assert.equal(pane.pointer, undefined);
  pane.onpointerdown({button:0,pointerId:4,clientX:25,clientY:35});
  pane.onpointermove({clientX:10,clientY:15});
  assert.equal(pane.pointer, 4);
  pane.onpointerup();
  pane.onpointermove({clientX:15,clientY:20});
  assert.deepEqual([pane.scrollLeft,pane.scrollTop],[15,20]);
  source.onclick();
  assert.equal(blocks[1].parentElement.hidden,false);
});
