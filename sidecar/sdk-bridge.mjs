// Botabot <-> Claude Agent SDK bridge.
//
// Botabot spawns this script with the session config in $BOTABOT_CONFIG and
// talks to it with the same newline-delimited JSON it uses for `claude -p
// --input-format stream-json`:
//   stdin:  {type:"user", message:{...}}               -> next prompt
//           {type:"control_request", request:{subtype:"interrupt"}}
//           {type:"control_response", response:{request_id, response}}  -> permission answer
//   stdout: every SDKMessage from query(), verbatim, plus
//           {type:"control_request", request_id, request:{subtype:"can_use_tool", ...}}
// so the Rust side parses both backends with one translator.

import { createInterface } from "node:readline";
import { randomUUID } from "node:crypto";
import { query } from "@anthropic-ai/claude-agent-sdk";

const config = JSON.parse(process.env.BOTABOT_CONFIG ?? "{}");
const emit = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

// --- prompt queue exposed to the SDK as an async iterable -------------------
const queue = [];
let wake = null;
let closed = false;
async function* prompts() {
  while (true) {
    while (queue.length) yield queue.shift();
    if (closed) return;
    await new Promise((r) => (wake = r));
    wake = null;
  }
}
const push = (msg) => { queue.push(msg); wake?.(); };

// --- permission prompts round-trip through Botabot --------------------------
const pending = new Map();
const canUseTool = (toolName, input, { signal, suggestions }) =>
  new Promise((resolve) => {
    const request_id = randomUUID();
    pending.set(request_id, resolve);
    signal?.addEventListener("abort", () => {
      pending.delete(request_id);
      resolve({ behavior: "deny", message: "aborted" });
    });
    emit({
      type: "control_request",
      request_id,
      request: { subtype: "can_use_tool", tool_name: toolName, input, permission_suggestions: suggestions },
    });
  });

const options = {
  cwd: process.cwd(),
  canUseTool,
  permissionMode: config.permission_mode
    ? { Default: "default", AcceptEdits: "acceptEdits", Plan: "plan", BypassPermissions: "bypassPermissions" }[config.permission_mode]
    : "default",
  // Load the user's normal settings, CLAUDE.md, etc. like the CLI does.
  settingSources: ["user", "project", "local"],
  systemPrompt: { type: "preset", preset: "claude_code" },
};
if (config.model?.trim()) options.model = config.model.trim();
if (config.resume) options.resume = config.resume;
if (options.permissionMode === "bypassPermissions") options.allowDangerouslySkipPermissions = true;

const q = query({ prompt: prompts(), options });

// --- stdin commands ---------------------------------------------------------
const rl = createInterface({ input: process.stdin });
rl.on("line", async (line) => {
  if (!line.trim()) return;
  let msg;
  try { msg = JSON.parse(line); } catch { return; }
  if (msg.type === "user") {
    push({ type: "user", message: msg.message, parent_tool_use_id: null, session_id: "" });
  } else if (msg.type === "control_response") {
    const { request_id, response } = msg.response ?? {};
    const resolve = pending.get(request_id);
    if (resolve) { pending.delete(request_id); resolve(response); }
  } else if (msg.type === "control_request" && msg.request?.subtype === "interrupt") {
    try { await q.interrupt(); } catch (e) { emit({ type: "system", subtype: "bridge_error", message: String(e) }); }
  }
});
rl.on("close", () => { closed = true; wake?.(); });

// --- pump SDK messages to stdout -------------------------------------------
try {
  for await (const message of q) emit(message);
} catch (e) {
  emit({ type: "system", subtype: "bridge_error", message: String(e?.stack ?? e) });
  process.exitCode = 1;
}
