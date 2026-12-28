fix: Two croft windows that start the same CodeQL query in the same second no longer share one results folder, so each window's history entry gets its own result (#3296).
fix: How a CodeQL query ended is always shown, even when another croft window has rewritten the query history meanwhile, and a run that can't make its results folder says so instead of starting (#3296).
