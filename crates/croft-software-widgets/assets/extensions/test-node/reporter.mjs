// Use node:test's structured events. TAP loses the file of a passing
// test and reports a failing suite again after the failing leaf.
export default async function* report(events) {
  const parents = [];
  const prefix = process.env.CROFT_NODE_TEST_PREFIX || "croft:node ";
  let atLineStart = true;
  for await (const { type, data } of events) {
    if (type === "test:stdout" || type === "test:stderr") {
      const msg = data.message;
      if (msg && msg.length > 0) {
        atLineStart = msg.endsWith("\n");
        yield msg;
      }
    } else if (type === "test:start") {
      parents[data.nesting] = data.name;
    } else if (type === "test:pass" || type === "test:fail") {
      const error = data.details?.error;
      if (data.details?.type === "suite" || error?.failureType === "subtestsFailed") continue;
      const failed = type === "test:fail";
      const message = error?.cause?.stack ?? error?.stack ?? error?.message;
      const row = {
        file: data.file,
        name: [...parents.slice(0, data.nesting), data.name].join("::"),
        status: data.skip || data.todo ? "skip" : failed ? "fail" : "pass",
        message,
      };
      yield (atLineStart ? "" : "\n") + prefix + JSON.stringify(row) + "\n";
      atLineStart = true;
    }
  }
}
