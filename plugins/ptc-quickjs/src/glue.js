// What a script sees: `tools` and `console`. `host` comes from `bridge.js` of js-engine.
(host) => {
  "use strict";
  const { stringify } = JSON;
  const evaluate = globalThis.eval;
  const log = (...values) => host.log("info", values);
  globalThis.console = { debug: log, log, info: log, warn: log, error: log };

  host.define("run", async ({ code, names }, cx) => {
    // One call after the other, like the calls of a model.
    let last = Promise.resolve();
    const call = (name) => (args = {}) => {
      const result = last.then(() => cx.call(name, args));
      last = result.catch(() => {});
      return result;
    };
    globalThis.tools = Object.fromEntries(names.map((name) => [name, call(name)]));
    // In one line with the start of the script, so that the lines in errors are right.
    const value = await evaluate(`(async () => {${code}\n})`)();
    return typeof value === "string" ? value : (stringify(value) ?? null);
  });
}
