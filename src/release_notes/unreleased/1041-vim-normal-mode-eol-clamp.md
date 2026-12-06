---
category: fixed
issue: 1041
---
Clamp the Vim Normal- and Visual-mode cursor to the last character of the line on `$`, `l`, vertical moves, and deletions, with a sticky end-of-line goal for `j`/`k`, while keeping `d$`/`c$`/`y$` inclusive and `$d0`/`$d^` exclusive.
