feature: An extension's own program can show what a file is made of as a tree, and croft opens or extracts the files in it (#3095). docs/EXTENSIONS.md has the requests it answers.
fix: An extension's program that was unpacked a moment ago no longer fails to start with "Text file busy".
fix: Extracting a file from an archive takes it from the archive it was chosen in, also when another tab came to the front while croft asked where to
fix: Opening a file as a table, document or archive in a tab with several cursors no longer keeps those cursors, which could crash croft at the next key
