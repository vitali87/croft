feature: The navigator's edit and note fences now use single-character markers («EDIT file:r:c-r:c», «NOTE file:row», «END»), which weak local models keep intact.
fix: The navigator reports a malformed fence line, an unclosed edit (reverted) and an unclosed note (dropped) instead of silently treating them as plain text.
