// The JavaScript half of the bridge. All functions of the program stay in here, and Rust
// holds only the four functions that this returns: the engine aborts the whole process
// when a value of JavaScript outlives it.
(function (raw, glue) {
  "use strict";
  // The program can replace these later.
  const { parse, stringify } = JSON;
  const { resolve, reject } = Promise;
  const functions = new Map();
  const pending = new Map();
  const timers = new Map();
  let last = 0;

  const toJson = (value) => stringify(value) ?? "null";

  const describe = (error) => {
    try {
      if (error instanceof Error) {
        const name = error.name === "Error" ? "" : `${error.name}: `;
        return { message: `${name}${error.message}`, stack: String(error.stack ?? "") };
      }
      return { message: String(error), stack: "" };
    } catch {
      return { message: "an error that cannot be shown", stack: "" };
    }
  };

  const show = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) {
      const { message, stack } = describe(value);
      return stack ? `${message}\n${stack}` : message;
    }
    try {
      return stringify(value) ?? String(value);
    } catch {
      return String(value);
    }
  };

  const log = (level, values) => raw("log", 0, level, toJson(values.map(show).join(" ")));

  // A promise for the answer to a message.
  const ask = (kind, call, name, args) =>
    new Promise((resolve, reject) => {
      const id = ++last;
      pending.set(id, { call, resolve, reject });
      raw(kind, id, name, toJson(kind === "call" ? [call, args] : args));
    });

  const host = {
    define: (name, run) => void functions.set(name, run),
    // Returns a new name for a function.
    keep: (run) => {
      const name = `#${++last}`;
      functions.set(name, run);
      return name;
    },
    forget: (name) => void functions.delete(name),
    // The host answers at once.
    now: (name, args) => {
      const answer = parse(raw("now", 0, name, toJson(args)));
      if ("error" in answer) throw new Error(answer.error);
      return answer.ok;
    },
    later: (name, args) => ask("later", 0, name, args),
    log,
    setTimeout: (run, delay = 0, ...args) => {
      if (typeof run !== "function") throw new TypeError("setTimeout needs a function");
      const id = ++last;
      timers.set(id, () => run(...args));
      raw("timer", id, "", toJson(Math.max(0, Number(delay) || 0)));
      return id;
    },
    clearTimeout: (id) => void timers.delete(id),
  };
  glue(host);

  return {
    invoke(call, name, json) {
      const cx = { call: (tool, args) => ask("call", call, tool, args) };
      const done = (value) => raw("done", call, "ok", toJson(value));
      const failed = (error) => raw("done", call, "error", toJson(describe(error)));
      let result;
      try {
        result = resolve.call(Promise, functions.get(name)(parse(json), cx));
      } catch (error) {
        result = reject.call(Promise, error);
      }
      // `done` throws when the value has no JSON.
      result.then(done).catch(failed);
    },
    answer(id, isOk, json) {
      const waiting = pending.get(id);
      if (!waiting) return;
      pending.delete(id);
      if (isOk) waiting.resolve(parse(json));
      else waiting.reject(new Error(parse(json)));
    },
    fire(id) {
      const run = timers.get(id);
      if (!run) return;
      timers.delete(id);
      const failed = (error) => log("error", ["in setTimeout:", error]);
      try {
        resolve.call(Promise, run()).catch(failed);
      } catch (error) {
        failed(error);
      }
    },
    // The host does not wait for this call any more, so nobody answers its questions.
    cancel(call) {
      for (const [id, waiting] of pending) {
        if (waiting.call !== call) continue;
        pending.delete(id);
        waiting.reject(new Error("the call has ended"));
      }
    },
  };
})
