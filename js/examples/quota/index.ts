// Configure the usage alias in the host profile first. See plans/plugins.md.
import type { Context, Manifest } from "mh";

export const manifest: Manifest = {
  name: "quota",
  api: 1,
  requires: ["ui.registry"],
  permissions: { secrets: ["usage"] },
};

export default async function apply(ctx: Context) {
  const ui = ctx.require("ui.registry");
  const status = ui.addStatusItem({ text: "Quota: …", run: refresh });

  // Example response: {"percentUsed": 42}. Never display arbitrary response text.
  async function refresh() {
    try {
      const data = await ctx.secrets.request("usage");
      const used = data && typeof data === "object" && !Array.isArray(data) && data.percentUsed;
      if (typeof used !== "number" || !Number.isFinite(used)) throw new Error();
      status.update({ text: `Quota: ${used}% used` });
    } catch {
      status.update({ text: "Quota unavailable" });
    }
  }

  await refresh();
}
