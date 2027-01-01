// The page receives static, equal-sized PNGs and no filesystem paths.
const el = id => document.getElementById(id);

const stage = el('stage');
const amount = el('amount');
const before = el('before');
const hints = {
    swipe: 'Drag across the image to reveal either version.',
    blend: 'Adjust the opacity of the first version.',
    pair: 'Both versions use the same scale and top-left origin.',
    diff: 'White marks changed pixels, including differences in opacity.',
};
let mode = 'swipe';
let pointer = null;

function adjust() {
    const pct = Number(amount.value);
    before.style.clipPath = mode === 'swipe' ? 'inset(0 ' + (100 - pct) + '% 0 0)' : 'none';
    before.style.opacity = mode === 'blend' ? String(pct / 100) : '1';
    el('divider').style.left = pct + '%';
    el('percent').textContent = pct + '%';
}

function choose(name) {
    pointer = null;
    mode = name;
    stage.className = name;
    el('adjust').hidden = name === 'pair' || name === 'diff';
    for (const option of Object.keys(hints)) {
        el(option).setAttribute('aria-pressed', option === name);
    }
    el('hint').textContent = hints[name];
    adjust();
}

function move(event) {
    if (event.pointerId !== pointer) return;
    const bounds = stage.getBoundingClientRect();
    if (!bounds.width) return;
    const percent = Math.round(100 * (event.clientX - bounds.left) / bounds.width);
    amount.value = String(Math.max(0, Math.min(100, percent)));
    adjust();
}

function end(event) {
    if (event.pointerId === pointer) pointer = null;
}

for (const name of Object.keys(hints)) el(name).onclick = () => choose(name);
amount.oninput = adjust;
stage.onpointerdown = event => {
    if (event.button !== 0 || pointer !== null || el('adjust').hidden) return;
    pointer = event.pointerId;
    stage.setPointerCapture(pointer);
    move(event);
};
stage.onpointermove = move;
stage.onpointercancel = end;
stage.onpointerup = end;
stage.onlostpointercapture = end;
choose('swipe');
