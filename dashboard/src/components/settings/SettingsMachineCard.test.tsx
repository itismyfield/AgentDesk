import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import type { ClusterNode } from "../../api/clusterNodes";
import { SettingsMachineCard } from "./SettingsMachineCard";

vi.mock("./useMachineResourceHistory", () => ({
  useMachineResourceHistory: () => ({ data: [] }),
}));

const now = Date.parse("2026-09-23T00:00:30Z");
const node: ClusterNode = {
  instance_id: "runner-example", hostname: "Build runner", effective_role: "worker", role: "runner", status: "online",
  active_session_count: 0, execution_active: 1, execution_occupied: 1,
  capabilities: {
    execution_capacity: { version: 1, slots: 2 },
    execution_readiness: { os: "linux", arch: "aarch64", runtime_profile: "runner", observed_at_ms: now, expires_at_ms: now + 60_000, backends: ["process"],
      providers: { codex: { cli_installed: true, cli_usable: true }, antigravity: { cli_installed: false, cli_usable: false } } },
  },
  execution_readiness: { providers: { codex: { eligible: true, reasons: [] } } },
};
const render = (value = node, stale = false, sessionCountsUnavailable = false) => renderToStaticMarkup(
  <SettingsMachineCard node={value} now={now} stale={stale} sessionCountsUnavailable={sessionCountsUnavailable} tr={(_ko, en) => en} />,
);

it("shows platform, canonical role and capacity from the selected device", () => {
  const html = render();
  expect(html).toContain("Runner");
  expect(html).not.toContain(">worker<");
  expect(html).toContain("Linux / aarch64");
  expect(html).toContain("Ready for new work");
});

it("shows installed CLIs even without credentials and hides uninstalled providers and removed copy", () => {
  const html = render({ ...node, execution_readiness: { providers: {
    codex: { eligible: false, reasons: ["provider_credentials_missing"] },
    antigravity: { eligible: false, reasons: ["provider_cli_unavailable"] },
  } } });
  expect(html).toContain("codex");
  expect(html).toContain("Local credentials missing");
  expect(html).not.toContain("antigravity");
  expect(html).not.toContain("Configured role");
  expect(html).not.toContain("The address is advertised");
  expect(html).not.toContain("remaining quota");
});

it("never offers healthy execution readiness on offline, expired, stale, or full nodes", () => {
  for (const html of [
    render({ ...node, status: "offline" }), render(node, true),
    render({ ...node, capabilities: { ...node.capabilities, execution_readiness: { ...node.capabilities.execution_readiness!, expires_at_ms: now } } }),
    render({ ...node, execution_occupied: 2 }),
  ]) expect(html).not.toContain("Ready for new work");
  expect(render({ ...node, execution_occupied: 2 })).toContain("Waiting for capacity");
});

it("keeps missing capacity and failed session summaries unknown", () => {
  expect(render({ ...node, execution_occupied: null })).toContain("Capacity unknown");
  expect(render(node, false, true)).toMatch(/Active sessions<\/dt><dd[^>]*>Unknown<\/dd>/);
});

it("rechecks only the selected device, keeps newer evidence, and recovers after offline and timeout failures", async () => {
  const { Window } = await import("happy-dom");
  const browser = new Window();
  vi.stubGlobal("window", browser);
  vi.stubGlobal("document", browser.document);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const { act } = await import("react");
  const { createRoot } = await import("react-dom/client");
  const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
  const { default: ClusterNodesPanel } = await import("../cluster/ClusterNodesPanel");
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity } } });
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const observed = Date.now() - 5_000;
  const evidence = (ms: number, version: string, present: boolean) => ({
    observed_at_ms: ms, expires_at_ms: ms + 120_000,
    providers: { codex: { cli_installed: true, cli_usable: true, version, credential_present: present,
      failure: present ? null : "credentials_missing" } },
  });
  const runner = {
    ...node, capabilities: { ...node.capabilities, execution_readiness: { ...node.capabilities.execution_readiness!,
      boot_id: "runner-boot", observed_at_ms: observed, expires_at_ms: observed + 120_000 } },
    provider_readiness: evidence(observed, "1.0.0", true),
  };
  const listing = { cluster: { enabled: true, local_instance_id: "leader" }, nodes: [
    runner, { ...runner, instance_id: "offline", status: "offline", hostname: "Offline runner" },
  ] };
  const calls: string[] = [];
  let joinRequests = 0;
  const join = { status: "ready", hub_instance_id: "hub", hub_tailnet_origin: "https://hub.example-tailnet.ts.net",
    postgres: { host: "db.example-tailnet.ts.net", port: 5544, database: "cluster_data" },
    trusted_forward_origin: "https://hub.example-tailnet.ts.net" };
  const privateValue = "fixture-do-not-render";
  const replies: Array<(response: Response) => void> = [];
  const signals: AbortSignal[] = [];
  vi.stubGlobal("fetch", vi.fn((url: string, init: RequestInit) => {
    if (url.endsWith("/cluster/join-instructions")) {
      joinRequests += 1;
      expect(init.method).not.toBe("POST");
      expect(init.body).toBeUndefined();
      expect(new Headers(init.headers).has("authorization")).toBe(false);
      return Promise.resolve(Response.json(joinRequests === 1 ? { ...join, db_password: privateValue } : join));
    }
    if (init.method !== "POST") return Promise.resolve(Response.json(url.endsWith("/nodes") ? listing : { sessions: [] }));
    calls.push(url);
    expect(init.body).toBeUndefined();
    expect(new Headers(init.headers).has("authorization")).toBe(false);
    expect(new Headers(init.headers).get("x-agentdesk-probe-boot")).toBe("runner-boot");
    signals.push(init.signal!);
    return new Promise<Response>(resolve => replies.push(resolve));
  }));
  const flush = () => new Promise(resolve => setTimeout(resolve, 20));
  const cards = () => [...container.querySelectorAll("article")];
  const button = (index: number) => cards()[index].querySelector("button")!;
  const click = (index: number) => act(async () => { button(index).click(); });
  const reply = (body: unknown, status = 200) => act(async () => { replies.shift()!(Response.json(body, { status })); await flush(); });
  try {
    await act(async () => { root.render(<QueryClientProvider client={client}><ClusterNodesPanel isKo={false} /></QueryClientProvider>); });
    await act(async () => { await flush(); });
    expect(cards()).toHaveLength(2);
    expect(joinRequests).toBe(0);
    const add = [...container.querySelectorAll("button")].find(value => value.textContent === "+ Add device")!;
    const toggleGuide = () => act(async () => { add.click(); await flush(); });
    await toggleGuide();
    expect(add.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("Could not load the join instructions");
    expect(container.textContent).not.toContain(privateValue);
    await toggleGuide();
    await toggleGuide();
    expect(joinRequests).toBe(2);
    const instructions = container.querySelector('[aria-label="Device join instructions"]')!;
    expect(instructions.textContent).toContain(join.hub_tailnet_origin);
    expect(instructions.textContent).toContain("DATABASE_URL");
    const [id, origin] = [...instructions.querySelectorAll("input")];
    const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      setValue.call(id, "new-runner");
      id.dispatchEvent(new window.Event("input", { bubbles: true }));
      setValue.call(origin, "https://not-a-tailnet.example");
      origin.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
    expect(instructions.querySelector("pre")).toBeNull();
    await act(async () => {
      setValue.call(origin, "https://new-runner.example-tailnet.ts.net");
      origin.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
    const command = instructions.querySelector("pre")!.textContent!;
    expect(command).toBe("agentdesk cluster join '--hub-id=hub' '--hub-origin=https://hub.example-tailnet.ts.net' '--runner-id=new-runner' '--runner-origin=https://new-runner.example-tailnet.ts.net' '--pg-host=db.example-tailnet.ts.net' '--pg-port=5544' '--pg-database=cluster_data'");
    expect(instructions.textContent).toContain("trusted_forward_origin: https://new-runner.example-tailnet.ts.net");
    expect(instructions.textContent).not.toContain(privateValue);
    expect(button(0)?.textContent).toContain("Recheck");
    await click(0);
    expect(button(0).disabled).toBe(true);
    expect(button(1).disabled).toBe(false);
    await click(0);
    expect(calls).toEqual(["/api/cluster/nodes/runner-example/probe"]);
    await reply(evidence(observed + 2000, "2.4.1", false));
    expect(cards()[0].textContent).toContain("2.4.1");
    expect(cards()[0].textContent).toContain("Local credentials missing");
    expect(cards()[0].textContent).not.toContain("Ready for new work");
    expect(cards()[1].textContent).not.toContain("2.4.1");
    await act(async () => { client.setQueryData(["cluster-nodes"], { ...listing, nodes: [{ ...runner, provider_readiness: evidence(observed + 1, "1.0.1", true) }, listing.nodes[1]] }); await flush(); });
    expect(cards()[0].textContent).toContain("2.4.1");
    await click(1);
    expect(calls.at(-1)).toBe("/api/cluster/nodes/offline/probe");
    await reply({ code: "node_offline" }, 503);
    expect(cards()[1].textContent).toContain("Node offline");
    await click(0);
    await reply({ code: "timeout" }, 504);
    expect(cards()[0].textContent).toContain("Recheck timed out");
    expect(cards()[0].textContent).toContain("2.4.1");
    await click(0);
    await reply(evidence(observed + 3000, "2.5.0", true));
    expect(cards()[0].textContent).toContain("2.5.0");
    expect(cards()[0].textContent).not.toContain("Recheck timed out");
    await click(0);
    await reply(evidence(observed + 4000, "/invalid/cli", true));
    expect(cards()[0].textContent).not.toContain("/invalid/cli");
    expect(cards()[0].textContent).toContain("2.5.0");
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    await click(0);
    await act(async () => { await vi.advanceTimersByTimeAsync(13_000); });
    vi.useRealTimers();
    expect(signals.at(-1)?.aborted).toBe(true);
    expect(button(0).disabled).toBe(false);
    expect(cards()[0].textContent).toContain("Recheck timed out");
    await reply(evidence(observed + 4000, "8.8.8", true));
    expect(cards()[0].textContent).not.toContain("8.8.8");
    await click(0);
    await act(async () => {
      client.setQueryData(["cluster-nodes"], { ...listing, nodes: [{ ...runner, capabilities: { ...runner.capabilities,
        execution_readiness: { ...runner.capabilities.execution_readiness, boot_id: "new-boot" } } }] });
      await flush();
    });
    expect(signals.at(-1)?.aborted).toBe(true);
    await reply(evidence(observed + 4000, "9.9.9", true));
    expect(cards()[0].textContent).not.toContain("9.9.9");
  } finally {
    vi.useRealTimers();
    await act(async () => { root.unmount(); });
    client.clear();
    vi.unstubAllGlobals();
    await browser.happyDOM.close();
  }
});
