feature: `croft extension bundle <id>` writes an extension from croft's index to one file, and `croft extension install <file>` adds it on a machine with no internet, after checking croft's signature (#3095).
fix: Adding an extension from croft's index downloads in the background, so croft stays responsive; its row shows … until it is in (#3095).
fix: croft no longer offers to uninstall an extension from its index or its bundled catalog whose manifest you have edited since adding it (#3095).
fix: Allowing an extension to run now holds for the version you allowed: when its manifest changes, croft asks again, in every profile (#3095).
