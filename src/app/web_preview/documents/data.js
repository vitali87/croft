// Data is always a text node, including keys, URLs and the breadcrumb trail.
const el = id => document.getElementById(id);
const nodes = JSON.parse(el('tree-data').textContent);
for (const [id, item] of nodes.entries()) {
    item.children = [];
    if (item.parent !== null) nodes[item.parent].children.push(id);
}

const query = el('query');
const view = el('view');
const mode = el('mode');
const pageSize = 50;
const page = { id: 0, offset: 0, table: false };

function create(tag, text = '', className = '') {
    const node = document.createElement(tag);
    node.className = className;
    node.textContent = text;
    return node;
}

function link(id, label, style) {
    const button = create('button', label, style);
    button.onclick = () => visit(id);
    return button;
}

function visit(id) {
    page.id = id;
    page.table = false;
    query.value = '';
    resetPage();
}

function resetPage() {
    page.offset = 0;
    render();
}

function clip(text) {
    return text.length > 110 ? text.slice(0, 110) + '…' : text;
}

function preview(item) {
    if (item.kind === 'array') return item.children.length + ' items';
    if (item.kind === 'object') return item.children.length + ' fields';
    if (item.kind === 'string') return JSON.stringify(clip(item.text));
    return clip(item.text);
}

function describe(id) {
    const item = nodes[id];
    if (id === 0) return 'Root';
    if (nodes[item.parent].kind === 'array') return '[' + item.key + ']';
    return item.key === '' ? '""' : clip(item.key);
}

function trail(id) {
    const ids = [];
    while (id !== null) {
        ids.push(id);
        id = nodes[id].parent;
    }
    return ids.reverse();
}

function navigate() {
    const crumbs = el('crumbs');
    const path = trail(page.id);
    crumbs.replaceChildren();
    for (const id of path) {
        if (id) crumbs.append(create('span', '›'));
        crumbs.append(link(id, describe(id)));
    }
    crumbs.scrollLeft = crumbs.scrollWidth;
    // RFC 6901: escape the tilde before escaping path separators.
    el('pointer').value = path.slice(1).map(id =>
        '/' + nodes[id].key.replaceAll('~', '~0').replaceAll('/', '~1')
    ).join('');
    el('pointer').hidden = page.id === 0;
    el('up').disabled = page.id === 0;
}

function row(id, searching) {
    const item = nodes[id];
    const button = link(id, '', 'row');
    let key = describe(id);
    if (searching && item.parent > 0) {
        key = describe(item.parent) + ' › ' + key;
    }
    button.append(create('span', key, 'key'), create('span', item.kind, 'kind'),
        create('span', preview(item), 'value ' + item.kind));
    return button;
}

// A very wide collection is still fully browsable as a tree. Only create a
// table if the complete schema fits, so no late field disappears silently.
function schema(group) {
    if (group.kind !== 'array') return [];
    const columns = new Set();
    for (const id of group.children) {
        const record = nodes[id];
        if (record.kind !== 'object') return [];
        for (const cell of record.children) {
            columns.add(nodes[cell].key);
            if (columns.size > 24) return [];
        }
    }
    return Array.from(columns);
}

function table(ids, columns) {
    const grid = create('table');
    const head = create('thead');
    const headings = create('tr');
    headings.append(create('th', '#'));
    for (const name of columns) headings.append(create('th', clip(name) || '""'));
    head.append(headings);
    const body = create('tbody');
    for (const id of ids) {
        const record = create('tr');
        const index = create('td');
        index.append(link(id, nodes[id].key));
        record.append(index);
        const fields = new Map(nodes[id].children.map(n => [nodes[n].key, n]));
        for (const name of columns) {
            const cell = create('td');
            const n = fields.get(name);
            if (n !== undefined) cell.append(link(n, preview(nodes[n]), nodes[n].kind));
            record.append(cell);
        }
        body.append(record);
    }
    grid.append(head, body);
    return grid;
}

function matches(term) {
    const ids = [];
    nodes.forEach((item, id) => {
        if (item.key.toLowerCase().includes(term) || item.text.toLowerCase().includes(term)) {
            ids.push(id);
        }
    });
    return ids;
}

function renderItems(items, group, term, columns) {
    if (term && !items.length) {
        view.append(create('p', 'No matches. Try a key or a value.'));
    } else if (!term && group.kind !== 'array' && group.kind !== 'object') {
        view.append(create('pre', group.kind === 'string' ? JSON.stringify(group.text) : group.text, group.kind));
    } else if (!items.length) {
        view.append(create('p', 'Empty ' + group.kind));
    } else if (page.table && columns.length) {
        view.append(table(items, columns));
    } else {
        for (const id of items) view.append(row(id, !!term));
    }
}

function render() {
    const group = nodes[page.id];
    const term = query.value.trim().toLowerCase();
    const ids = term ? matches(term) : group.children;
    const columns = term ? [] : schema(group);
    mode.hidden = !columns.length;
    mode.textContent = page.table ? 'Tree' : 'Table';
    el('count').textContent = term ? ids.length + ' matches' : nodes.length + ' values';
    navigate();
    view.replaceChildren();
    view.scrollLeft = 0;
    const items = ids.slice(page.offset, page.offset + pageSize);
    renderItems(items, group, term, columns);
    el('range').textContent = items.length
        ? (page.offset + 1) + '–' + (page.offset + items.length) + ' of ' + ids.length
        : group.kind;
    el('prev').disabled = page.offset === 0;
    el('next').disabled = page.offset + pageSize >= ids.length;
    el('prev').hidden = el('next').hidden = ids.length <= pageSize;
}

query.oninput = resetPage;
el('pointer').onclick = () => el('pointer').select();
el('up').onclick = () => visit(nodes[page.id].parent);
mode.onclick = () => { page.table = !page.table; render(); };
el('prev').onclick = () => { page.offset -= pageSize; render(); };
el('next').onclick = () => { page.offset += pageSize; render(); };
render();
