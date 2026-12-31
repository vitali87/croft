// One bad diagram must not prevent the next fence from rendering. The
// original code remains available for copying, including on a parse error.
void (async () => {
  mermaid.initialize({startOnLoad: false, securityLevel: 'strict', theme: 'neutral',
    suppressErrorRendering: true, flowchart: {htmlLabels: false}});
  const blocks = document.querySelectorAll('pre > code.language-mermaid');
  for (const [i, code] of Array.from(blocks).entries()) {
    const source = code.parentElement;
    const wrapper = document.createElement('section');
    wrapper.className = 'croft-diagram';
    source.before(wrapper);
    try {
      const {svg} = await mermaid.render('croft-graph-' + i, code.textContent);
      const toolbar = document.createElement('div');
      const pane = document.createElement('div');
      pane.className = 'croft-viewport';
      wrapper.append(toolbar, pane);
      pane.innerHTML = svg;
      const graph = pane.querySelector('svg');
      let zoom = 1;
      const scale = factor => {
        zoom = Math.min(8, Math.max(0.25, factor));
        graph.style.maxWidth = 'none';
        const box = graph.viewBox.baseVal;
        const width = Math.min(pane.clientWidth, 0.7 * innerHeight * box.width / box.height);
        graph.style.width = Math.round(width * zoom) + 'px';
        graph.style.height = 'auto';
      };
      scale(1);
      addEventListener('resize', () => scale(zoom));
      const button = (label, onClick) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = label;
        b.onclick = onClick;
        toolbar.append(b);
      };
      button('−', () => scale(zoom / 1.25));
      button('+', () => scale(zoom * 1.25));
      button('Fit', () => {
        scale(1);
        pane.scrollTo(0, 0);
        wrapper.scrollIntoView({block: 'nearest'});
      });
      button('Source', () => { source.hidden = !source.hidden; });
      source.hidden = true;
      let drag;
      pane.onpointerdown = e => {
        if (e.button !== 0) return;
        pane.setPointerCapture(e.pointerId);
        drag = [pane.scrollLeft + e.clientX, pane.scrollTop + e.clientY];
      };
      pane.onpointermove = e => {
        if (drag) pane.scrollTo(drag[0] - e.clientX, drag[1] - e.clientY);
      };
      pane.onlostpointercapture = pane.onpointercancel = pane.onpointerup = () => {
        drag = null;
      };
    } catch (err) {
      wrapper.textContent = 'Mermaid: ' + err.message;
    }
  }
})();
