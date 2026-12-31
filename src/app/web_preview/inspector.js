// Loaded only when the user requests the page inspector. Nothing in this
// overlay has access to the host or to files. Keep page text out of HTML.
void (() => {
  const old = document.querySelector('[data-croft-inspector]');
  if (old) {
    old.dispatchEvent(new Event('croft-close'));
    return;
  }
  const root = document.createElement('div');
  root.dataset.croftInspector = '';
  document.documentElement.append(root);
  const ui = root.attachShadow({mode:'open'});
  const make = (tag, parent, text) => {
    const e = document.createElement(tag);
    if (text != null) e.textContent = String(text);
    parent.append(e);
    return e;
  };
  make('style',ui,`
    :host { all: initial; color-scheme: dark; }
    * { box-sizing: border-box; }
    aside { position: fixed; z-index: 2147483647; left: 0; right: 0; bottom: 0;
      height: min(380px,55vh); min-height: 120px; background: #141b25; color: #e3e9f2;
      border-top: 1px solid #718399; font: 12px/1.4 ui-monospace, monospace;
      box-shadow: 0 -4px 16px #0004; display: flex; flex-direction: column; }
    nav { display: flex; gap: 3px; padding: 5px; background: #1e2836; }
    button, input { background: transparent; color: inherit; font: inherit; border: 0;
      padding: 4px 7px; border-radius: 4px; text-align: left; cursor: pointer; }
    button:hover,button:focus-visible,button[aria-pressed=true] { background: #284868; color: #abe1ff; }
    input { min-width: 35px; flex: 1; cursor: text; background: #111821; }
    section { display: grid; grid-template-columns: 54% 46%; flex: 1; min-height: 0; }
    article,pre { overflow: auto; margin: 0; padding: 6px; }
    article button { white-space: nowrap; display: block; min-width: 100%; }
    pre { border-left: 1px solid #324156; white-space: pre-wrap; overflow-wrap: anywhere; color: #97dad1; }
    footer { font-size:11px; color:#afc3dc; padding:3px 9px; border-top:1px solid #324156; }
    output { position:fixed; pointer-events:none; z-index:2147483646; display:none;
      background: #4eaff955; outline: 1px solid #81ccff; }
  `);
  const glow = make('output',ui);
  const bar = make('aside',ui);
  const nav = make('nav',bar);
  const button = (container, caption, act) => {
    const b = make('button',container,caption);
    b.onclick = act;
    return b;
  };
  let mode='Elements', picking=false;
  const elements = button(nav,'Elements',()=>show('Elements'));
  const network = button(nav,'Network',()=>show('Network'));
  const pick = button(nav,'Pick',()=>{
    picking=!picking;
    pick.setAttribute('aria-pressed',picking);
    footer.textContent=picking ? 'Click a page element to inspect it' : 'Select a row';
  });
  const search = make('input',nav);
  search.placeholder = 'Filter';
  search.oninput = ()=>show(mode);
  button(nav,'↻',()=>show(mode)).title = 'Refresh';
  button(nav,'×',dispose).title = 'Close inspector';
  const section = make('section',bar);
  const list = make('article',section);
  const info = make('pre',section);
  const footer = make('footer',bar);
  function outline(el) {
    if (!el) { glow.style.display='none'; return; }
    const r=el.getBoundingClientRect();
    Object.assign(glow.style,{display:'block',left:r.left+'px',top:r.top+'px',width:r.width+'px',height:r.height+'px'});
  }
  function describe(el) {
    outline(el);
    const rect=el.getBoundingClientRect();
    const css=getComputedStyle(el);
    const properties=['display','position','color','background-color','font','padding','margin','border','gap','flex','grid-template-columns','overflow'];
    const attrs=['id','class','role','aria-label','type','name','alt']
      .filter(a=>el.hasAttribute(a)).map(a=>a+' = '+el.getAttribute(a).slice(0,200));
    info.textContent=['<'+el.localName+'>  '+Math.round(rect.width)+' × '+Math.round(rect.height),
      ...attrs,'','Computed styles', ...properties.map(p=>p+': '+css.getPropertyValue(p))].join('\n');
  }
  function show(next) {
    if(next!==mode) search.value='';
    mode=next;
    const dom=mode==='Elements';
    elements.setAttribute('aria-pressed',dom);
    network.setAttribute('aria-pressed',!dom);
    outline(null);
    list.replaceChildren();
    info.textContent='';
    const query=search.value.toLowerCase();
    let count=0;
    const add=(title,action)=>{
      if (!title.toLowerCase().includes(query)) return;
      if (++count > 500) return;
      const entry=button(list,title,()=>{
        list.querySelector('[aria-pressed=true]')?.removeAttribute('aria-pressed');
        entry.setAttribute('aria-pressed',true);
        action();
      });
      if(!dom && count===1) entry.click();
    };
    if(dom) {
      const nodes=document.getElementsByTagName('*');
      for(let i=0;i<Math.min(nodes.length,10000);i++) {
        const el=nodes[i];
        if(el===root || ['style','script','link','meta'].includes(el.localName)) continue;
        let depth=0;
        for(let a=el.parentElement;a&&depth<8;a=a.parentElement) depth++;
        const id=el.id ? '#'+el.id : '';
        const cls=(el.getAttribute('class')||'').trim().split(/\s+/).filter(Boolean).slice(0,3);
        add('· '.repeat(depth)+el.localName+id.slice(0,80)+(cls.length ? '.'+cls.join('.').slice(0,120):''),()=>describe(el));
      }
      info.textContent='Select an element to see its box and computed styles.';
    } else {
      for(const row of [...performance.getEntriesByType('navigation'),...performance.getEntriesByType('resource')]) {
        let url;
        try {url=new URL(row.name);} catch {continue;}
        if(!['http:','https:'].includes(url.protocol)) continue;
        const path=url.origin+url.pathname;
        const ms=n=>Math.max(0,n).toFixed(1)+' ms';
        add((row.initiatorType||row.entryType)+'  '+url.pathname.slice(-110),()=>{
          info.textContent=[path,'','Duration  '+ms(row.duration),
            'Started   '+ms(row.startTime),'Status    '+(row.responseStatus||'—'),
            'Protocol  '+(row.nextHopProtocol||'—'),
            'Transfer  '+(row.transferSize ? row.transferSize+' B':'—'),
            'Decoded   '+(row.decodedBodySize ? row.decodedBodySize+' B':'—'),
            'Download  '+ms(row.responseEnd-row.responseStart)].join('\n');
        });
      }
    }
    footer.textContent=(count>500?'First 500 of ':'')+count+(dom?' elements · Pick to inspect the page':' requests · Resource Timing · ↻ to refresh');
  }
  function capture(ev) {
    if(!picking || ev.target===root || !(ev.target instanceof Element)) return;
    ev.preventDefault();ev.stopImmediatePropagation();
    picking=false;
    pick.setAttribute('aria-pressed',false);
    show('Elements');describe(ev.target);
  }
  function dispose() {
    document.removeEventListener('click',capture,true);
    root.remove();
  }
  document.addEventListener('click',capture,true);
  root.addEventListener('croft-close',dispose);
  show(mode);
})();
