fix: Cap File Finder parallel scoring threads to at most 8 (scaled by index size) to avoid per-keystroke thread oversubscription on high-core machines.
