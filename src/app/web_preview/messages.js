// TGK 0.2 truncates console entries at 1024 UTF-16 units. Keep short
// messages intact. Longer ones carry a zero-based number and a final flag.
function writeMessage(write, marker, text) {
    "use strict";
    if (marker.length + text.length <= 1024) {
        write(marker + text);
        return;
    }
    let start = 0;
    let index = 0;
    while (start < text.length) {
        let end = Math.min(text.length, start + 896);
        const last = text.charCodeAt(end - 1);
        if (end < text.length && last >= 0xD800 && last <= 0xDBFF) end--;
        const flag = end === text.length ? '=' : '+';
        write(marker + flag + index + ':' + text.slice(start, end));
        start = end;
        index++;
    }
}
