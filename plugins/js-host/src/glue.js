// What a plugin sees: the globals and `ctx`. `host` comes from `bridge.js` of js-engine,
// the other side of `host.now` and `host.later` is in `bridge.rs`.
(host) => {
  "use strict";
  const REJECT = Symbol.for("mh.reject");
  const APPROVE = Symbol.for("mh.approve");
  const { stringify } = JSON;

  const toText = (value) => (typeof value === "string" ? value : (stringify(value) ?? ""));
  const check = (run, what) => {
    if (typeof run !== "function") throw new TypeError(`${what} must be a function`);
  };

  // Gives a function to the host, together with what it belongs to.
  const give = (name, data, run) => {
    const id = host.keep(run);
    try {
      return host.now(name, { ...data, run: id });
    } catch (error) {
      host.forget(id);
      throw error;
    }
  };

  const levels = ["debug", "log", "info", "warn", "error"];
  const write = (level) => [level, (...values) => host.log(level, values)];

  class Headers {
    #all;
    constructor(pairs) {
      this.#all = new Map(pairs);
    }
    get(name) {
      return this.#all.get(String(name).toLowerCase()) ?? null;
    }
    has(name) {
      return this.#all.has(String(name).toLowerCase());
    }
    [Symbol.iterator]() {
      return this.#all.entries();
    }
  }

  const fetch = async (url, { method = "GET", headers = {}, body = null } = {}) => {
    if (body !== null && typeof body !== "string") {
      throw new TypeError("the body of fetch must be a string");
    }
    const pairs = Symbol.iterator in headers ? [...headers] : Object.entries(headers);
    const request = {
      url: String(url),
      method,
      headers: pairs.map(([name, value]) => [name, String(value)]),
      body,
    };
    const response = await host.later("fetch", request);
    return {
      ok: response.status >= 200 && response.status < 300,
      status: response.status,
      statusText: response.statusText,
      url: response.url,
      headers: new Headers(response.headers),
      text: async () => response.body,
      json: async () => JSON.parse(response.body),
    };
  };

  Object.assign(globalThis, {
    console: Object.fromEntries(levels.map(write)),
    setTimeout: host.setTimeout,
    clearTimeout: host.clearTimeout,
    fetch,
  });

  // An item of the window. The same function handles all of a panel's actions.
  const contribute = (kind, { run, ...item }) => {
    const add = (id) => host.now("ui.add", { kind, item, run: id });
    const answer = async (action) => {
      const text = await run(action);
      return text == null ? null : toText(text);
    };
    const id =
      run === undefined ? add(null) : give("ui.add", { kind, item }, answer);
    return {
      update: (changes) => {
        const next = { ...item, ...changes };
        host.now("ui.update", { id, kind, item: next, hasRun: run !== undefined });
        item = next;
      },
      remove: () => void host.now("ui.remove", { id }),
    };
  };

  const services = {
    "tools.registry": {
      register: (tool) => {
        const { name, description, parameters, sideEffect = true } = tool;
        check(tool.run, "`run` of a tool");
        const run = async ({ args, cx }, { call }) =>
          toText(await tool.run(args, { ...cx, call: (name, args) => call(name, args ?? {}) }));
        give("tools.register", { name, description, parameters, sideEffect }, run);
      },
    },
    "agent.registry": {
      register: (agent) => void host.now("agents.register", agent),
    },
    "ui.registry": {
      addCommand: (command) => {
        check(command.run, "`run` of a command");
        return contribute("command", command);
      },
      addStatusItem: (item) => {
        if (item.run !== undefined) check(item.run, "`run` of a status item");
        return contribute("statusItem", item);
      },
      addPanel: (panel) => {
        if (panel.run !== undefined) check(panel.run, "`run` of a panel");
        return contribute("panel", panel);
      },
    },
  };

  // What a handler can change. Only that goes back, and only when it is different: a
  // number like 1.0 does not survive the way through JavaScript, and an approval belongs
  // to the exact call.
  const interceptions = {
    "tool.before": {
      save: (event) => stringify(event.call),
      changes: (event, saved) => (stringify(event.call) === saved ? null : event.call),
    },
    "context.build": {
      save: (event) => new Map(event.messages.map((message, i) => [stringify(message), i])),
      changes: (event, saved) =>
        event.messages.map((message) => saved.get(stringify(message)) ?? message),
    },
  };

  const intercept = (handler, { save, changes }) => async (event) => {
    const saved = save(event);
    const result = await handler(event);
    const reason = result?.[REJECT];
    if (reason !== undefined) return { reject: reason };
    const approved = result?.[APPROVE];
    const changed = approved ?? result;
    if (changed === null || typeof changed !== "object") {
      throw new TypeError("a handler must return the event, reject(reason) or approve(event)");
    }
    return { approve: approved !== undefined, changes: changes(changed, saved) };
  };

  let plugin;
  let manifest;

  const ctx = {
    secrets: {
      request: async (alias) => host.later("secrets.request", alias),
    },
    require: (name) => {
      if (!manifest.requires?.includes(name)) {
        throw new Error(`\`${name}\` is not in \`requires\` of the manifest`);
      }
      return services[name];
    },
    on: (event, handler, { priority = 0 } = {}) => {
      check(handler, "a handler");
      const kind = interceptions[event];
      const run = kind ? intercept(handler, kind) : async (event) => void (await handler(event));
      give("on", { event, priority }, run);
    },
    effect: (undo) => {
      check(undo, "an effect");
      give("effect", {}, async () => void (await undo()));
    },
    spawn: (task) => {
      check(task, "a task");
      const failed = (error) => host.log("error", ["a task failed:", error]);
      Promise.resolve().then(task).catch(failed);
    },
  };

  host.define("evaluate", async (entry) => {
    plugin = await import(entry);
    manifest = plugin.manifest;
    if (typeof plugin.default !== "function") {
      throw new Error("there is no default export with the function `apply`");
    }
    return manifest;
  });
  host.define("apply", async () => void (await plugin.default(ctx)));
}
