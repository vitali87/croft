function installPanel(marker, limit, writeMessage) {
    "use strict";
    // Queue in the page. At most one request per tab is in the host at once.
    const write = console.info.bind(console);
    const queue = [];
    let next = 0;
    function send() {
        const item = queue[0];
        if (!item) return;
        item.timer = setTimeout(() => reply(item.id, false, 'Webview request timed out'), 15000);
        writeMessage(write, marker, '[' + item.id + ',' + item.text + ']');
    }
    function reply(id, ok, body) {
        const item = queue[0];
        if (!item || item.id !== id) return;
        clearTimeout(item.timer);
        queue.shift();
        if (ok) item.resolve(body);
        else item.reject(new Error(body));
        send();
    }
    function postMessage(value) {
        return new Promise((resolve, reject) => {
            if (location.href.split('#', 1)[0] !== 'about:srcdoc') throw new Error('Webview navigated away');
            if (queue.length >= 8) throw new Error('Webview busy');
            const text = JSON.stringify(value);
            if (text === undefined) throw new Error('Expected JSON');
            if (text.length > limit || new TextEncoder().encode(text).length > limit) {
                throw new Error('Webview message too large');
            }
            queue.push({id:++next, text, resolve, reject});
            if (queue.length === 1) send();
        });
    }
    Object.defineProperty(window, marker, {value:reply});
    Object.defineProperty(window, 'croft', {value:Object.freeze({postMessage})});
}
