// Synchronous, one request per process. Never replay a possibly applied write.
import {spawnSync} from "node:child_process";
import {mkdtempSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";

function invoke(args: string[], input?: unknown) {
  const cmd = JSON.parse(process.env.FOUNDRY_CLI_COMMAND || "[]");
  if (!Array.isArray(cmd) || !cmd.length || !cmd.every(k => typeof k === "string")) {
    throw new Error("Missing host command");
  }
  const proc = spawnSync(cmd[0], [...cmd.slice(1), ...args], {
    input: input === undefined ? "" : JSON.stringify(input),
    encoding: "utf8", maxBuffer: 16 * 1024 * 1024
  });
  if (proc.error || proc.signal || proc.status === null) throw new Error("No reliable host response");
  let value;
  try { value = JSON.parse(proc.stdout); }
  catch { throw new Error("Host response is not JSON"); }
  if (proc.status !== 0 || value?.ok === false) {
    const reason = value?.reason ?? value?.error ?? "unknown";
    const name = args[0] === "forge" ? "ForgeError" : "ItemWriteError";
    throw Object.assign(new Error("Host refused the operation"), {name, reason, status: proc.status});
  }
  return value;
}

export const input = (key: string) => process.env["INPUTS_" + key.toUpperCase().replaceAll("-", "_")] ?? "";
export const runId = () => process.env.WORKFLOW_ID ?? "";
export const artifactsDir = () => process.env.ARTIFACTS_DIR ?? "";
export const repository = () => JSON.parse(process.env.FOUNDRY_RUN_REPOSITORY || "{}").repo;
export function emit(data: unknown) {
  const body = JSON.stringify(data);
  if (!body) throw new TypeError("Expected serializable output");
  process.stdout.write(body + "\n");
}
export function refuse(message: string): never {
  console.error(message);
  process.exit(1);
}
function workflow(...args: string[]) { return invoke(["workflow", ...args, "--json"]); }
export function item() {
  try { return workflow("runs", "--item-of", runId()); }
  catch (err) {
    if (err?.reason === "not_found") return null;
    throw err;
  }
}
export function items(opts: Record<string,unknown> = {}) {
  const args = ["workflow", "items", "--json"];
  for (const key of ["since","until","limit","after"]) {
    if (opts[key] != null) args.push("--"+key, String(opts[key]));
  }
  return invoke(args);
}
export const runResult = (id: string) => workflow("result", id, "--project-of", runId());
export function notice(text: string, labels: Record<string,string> = {}) {
  return invoke(["workflow","notice","--json","--stdin"],[text,Object.entries(labels)]);
}
export function linkItem({kind,from,to}: {kind:string,from?:string,to?:string}) {
  if (Boolean(from) === Boolean(to)) throw new Error("Choose exactly one link direction");
  return workflow("link","--item-of",runId(),"--kind",kind,from?"--from":"--to",from || to!);
}
export const recordChange = (ref: string) => workflow("change","--item-of",runId(),"--change",ref);
export const recordLanding = (branch: string) => workflow("landing","--item-of",runId(),"--branch",branch);
export function forge(operation: string, data: object) {
  const dir = mkdtempSync(join(tmpdir(),"foundry-call-"));
  try {
    const file = join(dir,"request.json");
    writeFileSync(file, JSON.stringify(data), {flag:"wx",mode:0o600});
    const reply = invoke(["forge", operation, "--json", "--data-file", file]);
    if (reply.result?.op !== operation) throw new Error("Unexpected forge response");
    return reply.result.value;
  } finally { rmSync(dir,{recursive:true,force:true}); }
}
