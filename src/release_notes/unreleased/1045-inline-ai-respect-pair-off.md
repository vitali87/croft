---
category: fixed
issue: 1045
---
Ignore deactivated `croft pair --off` records when resolving the inline suggestions backend, include the sanitized endpoint URL in inline-suggestion request errors, and back off for 60 seconds after connection-refused errors until toggled.
