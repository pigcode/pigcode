// The SDK is installed independently on the target host. Keep it out of the
// Rust process and never search the repository being edited for JS modules.
import { createRequire } from "node:module";
import { createInterface } from "node:readline";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const [manifest, home, mode] = process.argv.slice(1);
const out = (item) => process.stdout.write(JSON.stringify(item) + "\n");
const apiKey = process.env.CURSOR_API_KEY;
delete process.env.CURSOR_API_KEY;
process.env.HOME = home;
process.env.USERPROFILE = home;
process.env.XDG_CONFIG_HOME = join(home, ".config");
process.env.CURSOR_CONFIG_DIR = join(home, ".cursor");
process.chdir(home);
console.log = console.info = console.warn = () => {};

async function main() {
  const info = JSON.parse(readFileSync(manifest, "utf8"));
  if (info.name !== "@cursor/sdk" || !info.version.startsWith("1.")) throw new Error("SDK");
  const require = createRequire(manifest);
  const { Agent, Cursor } = require("@cursor/sdk");
  if (typeof Agent.create !== "function" || typeof Agent.resume !== "function" ||
      typeof Cursor.models.list !== "function") throw new Error("SDK");
  if (mode === "login") {
    await Cursor.auth.login({
      openBrowser: false,
      apiKeyName: "Pigcode - Grok Build",
      onLoginUrl(url) { process.stdout.write(url + "\n"); },
    });
    if ((await Cursor.auth.status()).status !== "logged-in") throw new Error("Login");
    return;
  }

  const loggedIn = Boolean(apiKey) || (await Cursor.auth.status()).status === "logged-in";
  out({ type: "ready", version: info.version, loggedIn });
  if (mode === "status" || !loggedIn) return;

  const credential = apiKey ? { apiKey } : {};
  if (mode === "models") {
    const list = await Cursor.models.list(credential);
    out({ type: "models", models: list.map(({ id, displayName }) => ({ id, displayName })) });
    return;
  }

  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  let agent, run;
  async function execute(prompt) {
    try {
      run = await agent.send(prompt);
      for await (const event of run.stream()) {
        if (event.agent_id && event.agent_id !== agent.agentId) continue;
        if (event.type === "assistant") {
          for (const block of event.message.content) {
            if (block.type === "text") out({ type: "text", text: block.text });
          }
        } else if (event.type === "thinking") {
          out({ type: "reasoning", text: event.text });
        } else if (event.type === "tool_call") {
          out({ type: "tool", id: event.call_id, status: event.status, name: event.name,
            args: event.args, result: event.result });
        }
      }
      const result = await run.wait();
      out({ type: "end", status: result.status, result: result.result, usage: result.usage });
    } catch {
      out({ type: "failed" });
    } finally {
      run = undefined;
    }
  }
  for await (const line of input) {
    const request = JSON.parse(line);
    if (request.action === "open") {
      const review = request.mode !== "full";
      const options = {
        ...credential,
        ...(request.model ? { model: { id: request.model } } : {}),
        mode: request.plan ? "plan" : "agent",
        local: {
          cwd: request.cwd,
          settingSources: review ? ["user", "team", "mdm"] : ["user", "team", "mdm", "project"],
          autoReview: review,
          sandboxOptions: { enabled: review },
        },
      };
      agent = request.resume ? await Agent.resume(request.resume, options) : await Agent.create(options);
      out({ type: "opened", id: agent.agentId });
    } else if (request.action === "prompt" && agent && !run) {
      void execute(request.prompt);
    } else if (request.action === "cancel") {
      if (run) await run.cancel();
      out({ type: "cancelled" });
    } else {
      break;
    }
  }
  agent?.close();
}

try {
  await main();
} catch {
  // Never relay arbitrary SDK diagnostics, login tokens or request bodies.
  if (mode !== "login") out({ type: "failed" });
  process.exitCode = 1;
}
