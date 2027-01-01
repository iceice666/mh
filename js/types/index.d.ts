// The interface for plugins of mh, version 1.
//
// The specification is `plans/plugins.md`. This file must say the same as
// `plugins/js-host/src/glue.js` and `bridge.rs`. Everything that crosses the border is
// JSON.

declare module "mh" {
  export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

  export interface Manifest {
    /** The name in logs, and the order of event handlers. Two plugins cannot share it. */
    name: string;
    /** The version of this interface. */
    api: 1;
    /** What the plugin uses with `ctx.require`. */
    requires?: (keyof Services)[];
    /** Must fit the user's profile grant. Omitted capabilities are denied. */
    permissions?: Permissions;
  }

  export interface Permissions {
    /** Exact HTTP(S) origins without paths or trailing slashes, for fetch. */
    network?: string[];
    /** Host-defined authenticated GET operations, independent of network. */
    secrets?: string[];
    /** Exact tool names for cx.call. The caller's own restrictions still apply. */
    tools?: string[];
    /** Observe these events across sessions. Interceptions can reject. */
    events?: (keyof Interceptions | keyof Notifications)[];
    /** Installed plugins only: register agents, rewrite events, approve calls. */
    agents?: boolean;
    rewrite?: boolean;
    approve?: boolean;
  }

  /**
   * What `apply` gets. Everything that is registered goes away with the plugin, so a plugin
   * does not have to clean up.
   */
  export interface Context {
    /** The host supplies credentials and fixes the URL and headers. No key access. */
    readonly secrets: {
      /** Returns parsed JSON, never raw headers. No redirects or request overrides. */
      request(alias: string): Promise<Json>;
    };
    /** Throws when `name` is not in `requires` of the manifest. */
    require<K extends keyof Services>(name: K): Services[K];

    /**
     * A handler that throws, or that takes too long, stops the tool call or the turn.
     * Handlers with a smaller `priority` run first. The default is 0, and the question to
     * the user has 1000.
     */
    on<K extends keyof Interceptions>(
      event: K,
      handler: (event: Interceptions[K]) => MaybePromise<Interceptions[K] | Decision>,
      options?: { priority?: number },
    ): void;
    on<K extends keyof Notifications>(
      event: K,
      handler: (event: Notifications[K]) => MaybePromise<void>,
      options?: { priority?: number },
    ): void;

    /**
     * Runs `undo` when the plugin is unloaded, for at most one second. It does not run
     * after the plugin was stopped because it broke a limit.
     */
    effect(undo: () => MaybePromise<void>): void;

    /** Runs a task next to everything else. An error is only logged. */
    spawn(task: () => MaybePromise<void>): void;
  }

  export interface Services {
    "tools.registry": ToolRegistry;
    "agent.registry": AgentRegistry;
    "ui.registry": UiRegistry;
  }

  export interface ToolRegistry {
    /** Throws when there is already a tool with this name. */
    register<Args = any>(tool: Tool<Args>): void;
  }

  export interface Tool<Args = any> {
    name: string;
    /** For the model. */
    description: string;
    /** A JSON Schema. mh does not check the arguments against it. */
    parameters: { [key: string]: Json };
    /**
     * Whether a call changes something, and so needs an approval. `"files"` is for a tool
     * that changes only files below the working directory of the session: the user can
     * allow all such calls at once. The default is `true`.
     */
    sideEffect?: boolean | "files";
    /**
     * The model gets a string as it is, and everything else as JSON. When this throws, the
     * model gets the message as an error.
     */
    run(args: Args, cx: ToolContext): MaybePromise<unknown>;
  }

  export interface ToolContext {
    session: string;
    agent: string;
    /** The working directory of the session. */
    cwd: string;
    /**
     * Calls another tool, with the usual approvals, and gives its output. It throws when the
     * call fails or is rejected. The time of the call does not count for the limit of `run`.
     */
    call(name: string, args?: { [key: string]: Json }): Promise<string>;
  }

  export interface AgentRegistry {
    /** Throws when there is already an agent with this id. */
    register(agent: Agent): void;
  }

  export interface Agent {
    id: string;
    description: string;
    systemPrompt: string;
    /** Like `openai/gpt-5`. Without it, the agent uses the default model. */
    model?: string;
    /** The names of the tools that it can use. Without it, the agent can use all. */
    tools?: string[];
  }

  export interface UiRegistry {
    addCommand(command: Command): Item<Omit<Command, "run">>;
    addStatusItem(item: StatusItem): Item<Omit<StatusItem, "run">>;
    addPanel(panel: Panel): Item<Omit<Panel, "run">>;
  }

  export interface Command {
    /**
     * A name that stays the same, like `my-plugin.count`. With it, the user can give the
     * command another shortcut in the settings of the window.
     */
    name?: string;
    title: string;
    /** Like `secondary-shift-l`. `secondary` is Command on macOS and Ctrl elsewhere. */
    shortcut?: string;
    /** The user sees the string that it returns, or the message of an error. */
    run(action: Action): MaybePromise<string | void>;
  }

  export interface StatusItem {
    text: string;
    /** What a click does. */
    run?(action: Action): MaybePromise<string | void>;
  }

  export interface Panel {
    title: string;
    /** Up to 256 components, from top to bottom. An update replaces the whole list. */
    children: Component[];
    /** Required when the panel has buttons. */
    run?(action: Action): MaybePromise<string | void>;
  }

  export type Component =
    | { type: "heading"; text: string }
    | { type: "text"; text: string }
    | { type: "divider" }
    | { type: "button"; label: string; action: { id: string; payload?: Json } };

  export interface Action {
    /** The id of the button action, or "run" for a command or a status item. */
    id: string;
    /** The data of the button action, or null when omitted. */
    payload: Json;
    /** The session that the user looks at. */
    session: string | null;
  }

  export interface Item<T> {
    update(changes: Partial<T>): void;
    remove(): void;
  }

  /** The handler returns the event, `reject(reason)`, or `approve(event)`. */
  export interface Interceptions {
    /** A tool is about to run. Only changes of `call.name` and `call.args` count. */
    "tool.before": ToolBefore;
    /** A model is about to be called. Only changes of `messages` count. */
    "context.build": ContextBuild;
  }

  export interface Notifications {
    "tool.after": ToolAfter;
  }

  interface ToolEvent {
    session: string;
    agent: string;
    turn: string;
    /** The call that made this one. `null` means that the model did. */
    parent: string | null;
    call: { readonly id: string; name: string; args: any };
  }

  export interface ToolBefore extends ToolEvent {
    readonly sideEffect: boolean | "files";
    /** Whether an earlier handler approved the call as it is now. */
    readonly approved: boolean;
    /** How much the user of the session wants to be asked. */
    readonly mode: "ask" | "accept_edits" | "full" | "plan";
    /** The calls that the user allowed for this session and for its directory. */
    readonly rules: readonly Rule[];
  }

  /** Allows the calls of a tool. */
  export interface Rule {
    tool: string;
    /** Only for `shell`: the command begins with these words. */
    prefix?: string;
  }

  export interface ToolAfter extends ToolEvent {
    output: { content: string; isError: boolean };
  }

  export interface ContextBuild {
    session: string;
    agent: string;
    turn: string;
    /** The working directory of the session. */
    cwd: string;
    /** `ask`, `accept_edits`, `full` or `plan`. */
    mode: string;
    /** Add at the end. A change of an earlier message makes the prompt cache useless. */
    messages: Message[];
  }

  /** In the form of the session log. */
  export type Message =
    | { role: "user"; text: string; images?: { media_type: string; data: string }[] }
    | { role: "assistant"; origin?: Json; content: Block[] }
    | { role: "tool_result"; call: string; content: string; is_error?: boolean };

  export type Block =
    | { type: "text"; text: string; phase?: string }
    | { type: "tool_call"; id: string; name: string; arguments: string }
    | { type: "reasoning"; data: Json };

  export interface Decision {
    readonly decision: unique symbol;
  }

  /** The handlers after this one do not run. The model or the user sees the reason. */
  export function reject(reason: string): Decision;
  /** Only effective for installed plugins with the approve permission. */
  export function approve(event: ToolBefore): Decision;

  type MaybePromise<T> = T | Promise<T>;
}

// The globals. There are no files and no processes: use `cx.call` with a tool.

declare const console: Record<
  "debug" | "log" | "info" | "warn" | "error",
  (...values: unknown[]) => void
>;

declare function setTimeout<A extends unknown[]>(
  run: (...args: A) => void,
  delay?: number,
  ...args: A
): number;
declare function clearTimeout(id: number): void;

/** Requires a network origin grant. No redirects. Response text is at most 16 MB. */
declare function fetch(
  url: string,
  options?: {
    method?: string;
    headers?: Record<string, string | number> | Iterable<[string, string | number]>;
    body?: string;
  },
): Promise<FetchResponse>;

interface FetchResponse {
  readonly ok: boolean;
  readonly status: number;
  readonly statusText: string;
  readonly url: string;
  readonly headers: {
    get(name: string): string | null;
    has(name: string): boolean;
    [Symbol.iterator](): Iterator<[string, string]>;
  };
  text(): Promise<string>;
  json(): Promise<any>;
}
