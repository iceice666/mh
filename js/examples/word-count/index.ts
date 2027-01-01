import { reject, type Component, type Context, type Manifest } from "mh";

export const manifest: Manifest = {
  name: "word-count",
  api: 1,
  permissions: { events: ["tool.before"] },
  requires: ["tools.registry", "ui.registry"],
};

export default async function apply(ctx: Context) {
  const ui = ctx.require("ui.registry");
  const status = ui.addStatusItem({ text: "0 words" });
  let total = 0;

  const children = (): Component[] => [
    { type: "heading", text: `${total} words` },
    { type: "text", text: "Counted across all sessions since the last reset." },
    { type: "divider" },
    { type: "button", label: "Reset count", action: { id: "reset" } },
  ];
  const panel = ui.addPanel({
    title: "Word count",
    children: children(),
    run: ({ id }) => {
      if (id === "reset") setTotal(0);
    },
  });

  function setTotal(words: number) {
    total = words;
    status.update({ text: `${total} words` });
    panel.update({ children: children() });
  }

  ctx.require("tools.registry").register({
    name: "word_count",
    description: "Count words in a string",
    parameters: {
      type: "object",
      properties: { text: { type: "string" } },
      required: ["text"],
    },
    sideEffect: false,
    run: async ({ text }: { text: string }) => {
      const words = text.split(/\s+/).filter(Boolean).length;
      setTotal(total + words);
      return words;
    },
  });

  ctx.on("tool.before", (event) => {
    if (event.call.name === "word_count" && event.call.args.text.length > 100_000) {
      return reject("the text is too long");
    }
    return event;
  });

  ui.addCommand({
    title: "Forget the counted words",
    run: () => setTotal(0),
  });
}
