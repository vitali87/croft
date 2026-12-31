async function checkPage(options, writeMessage) {
    "use strict";
    const { origin, marker, steps, timeout } = options;
    // Runs in the selected app. This is a DOM smoke test, not a sandbox.
    const send = console.info.bind(console);
    const delay = ms => new Promise(done => setTimeout(done, ms));
    const deadline = performance.now() + timeout;
    const samePage = () => location.origin === origin && !location.username && !location.password;
    // A cut through a surrogate pair would produce invalid Unicode in the report.
    const compact = (s, n) => String(s || "").replace(/\s+/g, " ").trim().slice(0, n)
        .replace(/[\uD800-\uDFFF]/gu, "");
    const visible = el => {
        const box = el.getBoundingClientRect();
        const style = getComputedStyle(el);
        return box.width > 0 && box.height > 0 && style.visibility === "visible" && style.opacity !== "0";
    };
    const fail = message => { throw new Error(message); };
    function query(selector) {
        try {
            return document.querySelectorAll(selector);
        } catch {
            fail("Invalid CSS selector");
        }
    }
    function matchingElement(nodes, step) {
        if (nodes.length > 1) fail("Selector matched multiple elements");
        const el = nodes[0];
        if (!el || !visible(el)) return;
        if (step.action !== "expect" || el.innerText?.includes(step.text)) return el;
    }
    async function find(step) {
        for (;;) {
            if (!samePage()) fail("The page changed origin");
            const nodes = query(step.selector);
            if (step.action === "count") {
                if (nodes.length === step.count) return;
            } else {
                const el = matchingElement(nodes, step);
                if (el) return el;
            }
            if (performance.now() >= deadline) fail("Timed out waiting for " + step.action);
            await delay(45);
        }
    }
    function click(el) {
        const link = el.closest("a[href]");
        if (link && new URL(link.href, location.href).origin !== origin) fail("Link leaves the selected origin");
        el.click();
    }
    function check(el, checked) {
        if (!el.matches('input[type="checkbox"]')) fail("Expected a checkbox");
        if (el.checked !== checked) el.click();
        if (el.checked !== checked) fail("Checkbox state did not change");
    }
    function fill(el, value) {
        const text = el.tagName === "TEXTAREA";
        const input = el.tagName === "INPUT" && ["text", "search", "url", "email", "tel", "number"].includes(el.type);
        if (el.readOnly || !(text || input)) fail("Expected an editable text field");
        el.focus();
        const proto = text ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(proto, "value").set.call(el, value);
    }
    function select(el, value) {
        if (el.tagName !== "SELECT" || !Array.from(el.options).some(o => o.value === value && !o.disabled))
            fail("Expected an enabled option");
        el.value = value;
    }
    async function perform(step) {
        const el = await find(step);
        if (["count", "wait", "expect"].includes(step.action)) return;
        if (el.matches(":disabled") || el.getAttribute("aria-disabled") === "true") fail("Control is disabled");
        el.scrollIntoView({ block: "nearest", inline: "nearest" });
        switch (step.action) {
            case "scroll": return;
            case "click": return click(el);
            case "check": return check(el, step.checked);
            case "select": select(el, step.value); break;
            case "fill": fill(el, step.value); break;
            default: fail("Unsupported action");
        }
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
    }

    let completed = 0;
    let error = null;
    try {
        for (const step of steps) {
            if (performance.now() > deadline) fail("Step deadline exceeded");
            await perform(step);
            completed++;
            await delay(20);
        }
    } catch (e) {
        error = "Step " + (completed + 1) + " · " + compact(e.message, 160);
    }
    // Allow layout and event handlers to settle before asking for the PNG.
    await delay(80);
    if (!samePage()) return;
    const report = { ok: error === null, completed, error };
    try {
        report.title = compact(document.title, 256);
        report.path = location.pathname.slice(0, 512);
        report.text = compact(document.body?.innerText, 4096);
        report.viewport = [innerWidth, innerHeight];
        report.elements = [];
        const controls = document.querySelectorAll('a[href],button,input,select,textarea,[role],[contenteditable]');
        for (const el of controls) {
            if (report.elements.length >= 48) break;
            if (!visible(el)) continue;
            const rect = el.getBoundingClientRect();
            const label = el.getAttribute("aria-label") || el.labels?.[0]?.innerText ||
                (el.matches("a,button") ? el.innerText : el.getAttribute("placeholder"));
            report.elements.push({
                tag: el.localName, id: compact(el.id, 128), label: compact(label, 160),
                role: compact(el.getAttribute("role") || el.type, 48),
                checked: el.matches("input[type=checkbox],input[type=radio]") ? el.checked : undefined,
                disabled: el.matches(":disabled"), rect: [rect.x, rect.y, rect.width, rect.height].map(Math.round)
            });
        }
        report.resources = performance.getEntriesByType("resource").slice(-24).map(r => {
            const u = new URL(r.name, location.href);
            return { path: u.origin === origin ? u.pathname.slice(0, 160) : "(external)",
                type: r.initiatorType, ms: Math.round(r.duration) };
        });
    } catch {
        report.ok = false;
        report.error = error || "Could not inspect the page";
    }
    writeMessage(send, marker, JSON.stringify(report));
}
