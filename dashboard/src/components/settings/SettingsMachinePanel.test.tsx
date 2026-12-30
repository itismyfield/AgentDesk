// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SettingsMachinePanel } from "./SettingsMachinePanel";

vi.mock("./useMachineResourceHistory", () => ({
  useMachineResourceHistory: () => ({ data: [] }),
}));

const observed = Date.now() - 5_000;
const evidence = (ms: number, version: string, present: boolean) => ({
  observed_at_ms: ms, expires_at_ms: ms + 120_000,
  providers: { codex: { cli_installed: true, cli_usable: true, version, credential_present: present,
    failure: present ? null : "credentials_missing" } },
});
const runner = {
  instance_id: "runner-example", hostname: "Build runner", effective_role: "worker", role: "runner", status: "online",
  active_session_count: 0,
  capabilities: {
    execution_readiness: { os: "linux", arch: "aarch64", runtime_profile: "runner", backends: ["process"], boot_id: "runner-boot",
      observed_at_ms: observed, expires_at_ms: observed + 120_000, providers: { codex: { cli_installed: true, cli_usable: true } } },
  },
  execution_readiness: { providers: { codex: { eligible: true, reasons: [] } } },
  provider_readiness: evidence(observed, "1.0.0", true),
};
const listing = { cluster: { enabled: true, local_instance_id: "leader" }, nodes: [
  runner, { ...runner, instance_id: "offline", status: "offline", hostname: "Offline runner" },
] };
const join = { status: "ready", hub_instance_id: "hub", hub_tailnet_origin: "https://node-a.tail1234.ts.net",
  postgres: { host: "127.0.0.1", port: 15433, database: "cluster_data" },
  postgres_tunnel: {
    open_command: "ssh -N -L '127.0.0.1:15433:localhost:15433' <alias>",
    autostart_command: "register -DatabaseLocalPort 15433 -DatabaseRemotePort 15433 <alias>",
  },
  trusted_forward_origin: "https://node-a.tail1234.ts.net" };
const privateValue = "fixture-do-not-render";

let client: QueryClient;
let container: HTMLDivElement;
let root: Root;
let probes: Array<{ url: string; signal: AbortSignal; resolve: (response: Response) => void }>;
let reads: string[];
let joinReplies: unknown[];

async function until(check: () => unknown) {
  for (let round = 0; round < 400 && !check(); round += 1) {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)); });
  }
  expect(check()).toBeTruthy();
}

const card = (index: number) => container.querySelectorAll<HTMLElement>("article")[index];
const text = (index: number) => card(index)?.textContent ?? "";
const named = (scope: ParentNode, label: string) => [...scope.querySelectorAll("button")].find((item) => item.textContent?.trim() === label)!;
const recheck = (index: number) => [...card(index).querySelectorAll("button")].find((item) => /^(?:Recheck|Checking…)$/.test(item.textContent ?? ""))!;
const click = (target: HTMLElement) => act(async () => { target.click(); });
const answer = (body: unknown, status = 200) => act(async () => { probes.at(-1)!.resolve(Response.json(body, { status })); });

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  probes = [];
  reads = [];
  joinReplies = [{ ...join, db_password: privateValue }, join];
  vi.stubGlobal("fetch", vi.fn((url: string, init: RequestInit) => {
    expect(new Headers(init.headers).has("authorization")).toBe(false);
    expect(init.body).toBeUndefined();
    if (init.method === "POST") {
      expect(new Headers(init.headers).get("x-agentdesk-probe-boot")).toBe("runner-boot");
      return new Promise<Response>((resolve) => { probes.push({ url, signal: init.signal!, resolve }); });
    }
    reads.push(url);
    if (url.endsWith("/cluster/join-instructions")) return Promise.resolve(Response.json(joinReplies.shift()));
    return Promise.resolve(Response.json(url.endsWith("/nodes") ? listing : { sessions: [] }));
  }));
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => { root.render(<QueryClientProvider client={client}><SettingsMachinePanel isKo={false} /></QueryClientProvider>); });
  await until(() => card(1));
});

afterEach(async () => {
  vi.useRealTimers();
  await act(async () => { root.unmount(); });
  client.clear();
  container.remove();
  vi.unstubAllGlobals();
});

it("lists machines on one line and reads sessions only after one is opened", async () => {
  expect(container.textContent).toContain("1 of 2 offline");
  expect(text(0)).toContain("Build runner");
  expect(text(0)).not.toContain("Linux / aarch64");
  expect(reads.every((url) => url.endsWith("/nodes"))).toBe(true);
  await click(card(0).querySelector("button")!);
  expect(text(0)).toContain("Linux / aarch64");
  expect(text(1)).not.toContain("Linux / aarch64");
  await until(() => reads.some((url) => !url.endsWith("/nodes")));
});

it("shows which engine each session runs on", async () => {
  await click(card(0).querySelector("button")!);
  await until(() => client.getQueryState(["cluster-node-sessions"])?.status === "success");
  const session = { instance_id: runner.instance_id, provider: "claude", status: "idle" };
  await act(async () => { client.setQueryData(["cluster-node-sessions"], { sessions: [
    { ...session, id: "1", session_key: "job-a", backend: "rex" }, { ...session, id: "2", session_key: "job-b", backend: "herdr_core" },
  ] }); });
  await until(() => text(0).includes("job-b"));
  expect(text(0)).toMatch(/job-a[^]*rex[^]*job-b[^]*herdr_core/);
});

it("builds the join command only from a verified hub and a valid origin", async () => {
  const joinReads = () => reads.filter((url) => url.endsWith("/cluster/join-instructions")).length;
  expect(joinReads()).toBe(0);
  const add = named(container, "Add device");
  await click(add);
  expect(add.getAttribute("aria-expanded")).toBe("true");
  await until(() => container.textContent?.includes("Could not load the join instructions"));
  expect(container.textContent).not.toContain(privateValue);
  await click(add);
  await click(add);
  await until(() => container.querySelector('[aria-label="Device join instructions"] input'));
  expect(joinReads()).toBe(2);
  const instructions = container.querySelector<HTMLElement>('[aria-label="Device join instructions"]')!;
  expect(instructions.textContent).toContain(join.hub_tailnet_origin);
  expect(instructions.textContent).toContain("DATABASE_URL");
  const [id, origin, port] = [...instructions.querySelectorAll("input")];
  const type = (input: HTMLInputElement, value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await type(id, "new-runner");
  await type(origin, "https://not-a-tailnet.example");
  expect(instructions.querySelector("pre")).toBeNull();
  await type(origin, "https://100.64.0.11");
  const commands = [...instructions.querySelectorAll("pre")].map((pre) => pre.textContent);
  expect(commands.slice(0, 3)).toEqual([join.postgres_tunnel.open_command, "agentdesk cluster join '--hub-id=hub' '--hub-origin=https://node-a.tail1234.ts.net' '--runner-id=new-runner' '--runner-origin=https://100.64.0.11' '--pg-host=127.0.0.1' '--pg-port=15433' '--pg-database=cluster_data' --pg-tunnel", join.postgres_tunnel.autostart_command]);
  expect(instructions.textContent).toContain("trusted_forward_origin: https://100.64.0.11");
  expect(instructions.textContent).not.toContain(privateValue);
  expect(port).toBeDefined();
  await type(port, "65536");
  expect(instructions.textContent).not.toContain("agentdesk cluster join");
  await type(port, "15434");
  joinReplies.push(join);
  await act(async () => { await client.refetchQueries({ queryKey: ["cluster-join-instructions"] }); });
  await until(() => instructions.textContent?.includes("agentdesk cluster join"));
  expect(instructions.textContent).toContain("ssh -N -L '127.0.0.1:15434:localhost:15433' <alias>");
  expect(instructions.textContent).toContain("'--pg-port=15434'");
  expect(instructions.textContent).toContain("-DatabaseLocalPort 15434 -DatabaseRemotePort 15433");
  await act(async () => { client.setQueryData(["cluster-join-instructions"], { ...join, postgres_tunnel: null,
    postgres: { ...join.postgres, host: "shared-db", port: 5432 } }); });
  await until(() => instructions.textContent?.includes("'--pg-port=5432'"));
  expect(instructions.querySelectorAll("input")).toHaveLength(2);
  expect(instructions.textContent).not.toContain("--pg-tunnel");
});

it("rechecks only the selected device, keeps newer evidence, and recovers after offline and timeout failures", async () => {
  await click(card(0).querySelector("button")!);
  await click(card(1).querySelector("button")!);

  await click(recheck(0));
  expect(recheck(0).disabled).toBe(true);
  expect(recheck(1).disabled).toBe(false);
  await click(recheck(0));
  expect(probes.map((probe) => probe.url)).toEqual(["/api/cluster/nodes/runner-example/probe"]);
  await answer(evidence(observed + 2000, "2.4.1", false));
  await until(() => text(0).includes("2.4.1"));
  expect(text(0)).toContain("Local credentials missing");
  expect(text(0)).not.toContain("Ready for new work");
  expect(text(1)).not.toContain("2.4.1");

  await act(async () => { client.setQueryData(["cluster-nodes"], { ...listing, nodes: [
    { ...runner, hostname: "Renamed runner", provider_readiness: evidence(observed + 1, "1.0.1", true) }, listing.nodes[1],
  ] }); });
  await until(() => container.textContent?.includes("Renamed runner"));
  const renamed = [...container.querySelectorAll("article")].findIndex((item) => item.textContent?.includes("Renamed runner"));
  const other = 1 - renamed;
  expect(text(renamed)).toContain("2.4.1");
  expect(text(renamed)).not.toContain("1.0.1");

  await click(recheck(other));
  expect(probes.at(-1)!.url).toBe("/api/cluster/nodes/offline/probe");
  await answer({ code: "node_offline" }, 503);
  await until(() => text(other).includes("Node offline"));

  await click(recheck(renamed));
  await answer({ code: "timeout" }, 504);
  await until(() => text(renamed).includes("Recheck timed out"));
  expect(text(renamed)).toContain("2.4.1");

  await click(recheck(renamed));
  await answer(evidence(observed + 3000, "2.5.0", true));
  await until(() => text(renamed).includes("2.5.0"));
  expect(text(renamed)).not.toContain("Recheck timed out");

  await click(recheck(renamed));
  await answer(evidence(observed + 4000, "/invalid/cli", true));
  await until(() => !recheck(renamed).disabled);
  expect(text(renamed)).not.toContain("/invalid/cli");
  expect(text(renamed)).toContain("2.5.0");
});

it("gives up on a silent device and ignores answers that arrive too late", async () => {
  await click(card(0).querySelector("button")!);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  await click(recheck(0));
  await act(async () => { await vi.advanceTimersByTimeAsync(13_000); });
  vi.useRealTimers();
  expect(probes.at(-1)!.signal.aborted).toBe(true);
  expect(recheck(0).disabled).toBe(false);
  expect(text(0)).toContain("Recheck timed out");
  await answer(evidence(observed + 4000, "8.8.8", true));
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(text(0)).not.toContain("8.8.8");

  await click(recheck(0));
  const restarted = { ...runner, capabilities: { ...runner.capabilities,
    execution_readiness: { ...runner.capabilities.execution_readiness, boot_id: "new-boot" } } };
  await act(async () => { client.setQueryData(["cluster-nodes"], { ...listing, nodes: [restarted] }); });
  await until(() => probes.at(-1)!.signal.aborted);
  await answer(evidence(observed + 4000, "9.9.9", true));
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
  expect(text(0)).not.toContain("9.9.9");
});
