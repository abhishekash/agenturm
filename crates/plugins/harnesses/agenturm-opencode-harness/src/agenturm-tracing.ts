// Managed by Agenturm. Observe prompt admission without reading prompt contents.
import { Plugin } from "@opencode/plugin";

export default Plugin.define({
  id: "agenturm-local-tracing",
  async setup(ctx) {
    await ctx.session.hook("prompt", ({ sessionID }) => {
      void exportSpan("opencode", "opencode.prompt.admission", sessionID, Date.now());
    });
  },
});
