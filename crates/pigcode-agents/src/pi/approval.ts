// Loaded by Pi's own extension runtime in supervised sessions. No credentials,
// file I/O or network requests are needed to forward a tool decision.
export default function register(api) {
  api.on("session_start", (_event, context) => {
    context.ui.notify("pigcode:approval-ready", "info");
  });
  api.on("tool_call", async (event, context) => {
    let approved = false;
    try {
      approved = await context.ui.confirm(
        "pigcode:tool-call",
        JSON.stringify({ name: event.toolName, input: event.input, id: event.toolCallId })
      );
    } catch {
      // Fail closed if the host disconnected or the request was cancelled.
    }
    if (!approved) return { block: true, reason: "用户未授权此操作" };
  });
}
