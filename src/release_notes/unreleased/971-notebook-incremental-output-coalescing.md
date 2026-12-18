fix: Keep notebooks responsive during heavy output by batching kernel events and combining adjacent writes to the same stream. Save retains all lines even when the preview truncates them (#971).
