import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { machineResourcesSchema, type MachineResources } from "../../api/machineResources";
import { SettingsMachineResources, meaningfulAvailableBytes, resourceBytes } from "./SettingsMachineResources";

const now = 1_000_000;
const gib = 1024 ** 3;
const resources: MachineResources = {
  schema: 1, observed_at_ms: now, expires_at_ms: now + 30_000, sample_interval_ms: 5_000,
  cpu: { model: "Example CPU", physical_cores: 8, logical_cores: 16, usage_percent: 42.5 },
  memory: { total_bytes: 32 * gib, used_bytes: 16 * gib, available_bytes: 16 * gib },
  disks: [{ name: "Data", mount_point: "/data", kind: "SSD", total_bytes: 1024 * gib, used_bytes: 512 * gib, available_bytes: 512 * gib }],
  gpus: [{ name: "Example GPU", usage_percent: 75, memory_used_bytes: 8 * gib, memory_total_bytes: 16 * gib, shared_memory: false }],
};
const render = (data = resources, stale = false) => renderToStaticMarkup(
  <SettingsMachineResources resources={data} now={now} stale={stale} tr={(_ko, en) => en} />,
);

it("shows CPU, GPU, memory and disk capacity with measured utilization", () => {
  const html = render();
  for (const text of ["Example CPU", "8 cores", "16 logical processors", "42.5%", "Example GPU", "75.0%", "16 GiB / 32 GiB", "8 GiB / 16 GiB", "512 GiB / 1 TiB"])
    expect(html).toContain(text);
});

it("shows a trend per resource and Ethernet throughput from persisted samples", () => {
  const network = { interface: "Ethernet", wired: true, received_bytes_per_sec: 2 * gib, transmitted_bytes_per_sec: gib };
  const current = { ...resources, network };
  const prior = { ...current, observed_at_ms: now - 5_000,
    cpu: { ...current.cpu, usage_percent: 20 }, network: { ...network, received_bytes_per_sec: gib } };
  const html = renderToStaticMarkup(<SettingsMachineResources resources={current} history={[prior]}
    now={now} stale={false} tr={(_ko, en) => en} />);
  for (const kind of ["cpu", "memory", "gpu", "disk", "network"])
    expect(html).toContain(`data-testid="machine-trend-${kind}"`);
  expect(html).toContain("Ethernet");
  expect(html).toContain("Receive");
  expect(html).toContain("Send");
  expect(html).toContain("2 GiB/s");
  expect(html).toContain('data-series="secondary"');
  expect(html).not.toMatch(/(?:stroke|fill)="#/);
});

it("does not label expired or disconnected measurements as live utilization", () => {
  for (const html of [render(resources, true), render({ ...resources, expires_at_ms: now }), render({ ...resources, observed_at_ms: now + 60_000 })]) {
    expect(html).toContain("Sample expired");
    expect(html).not.toContain("42.5%");
    expect(html).not.toContain("75.0%");
    expect(html).toContain("Example CPU");
  }
});

it("keeps missing GPU utilization unknown and labels shared memory without VRAM capacity", () => {
  const html = render({ ...resources, gpus: [{ name: "Integrated GPU", usage_percent: null, memory_used_bytes: gib, memory_total_bytes: null, shared_memory: true }] });
  expect(html).toContain("Shared memory used");
  expect(html).not.toContain("VRAM");
  const gpuMeter = html.match(/<div[^>]*aria-label="GPU utilization"[^>]*>/)?.[0];
  expect(gpuMeter).toBeDefined();
  expect(gpuMeter).not.toContain('role="meter"');
  expect(gpuMeter).not.toContain("aria-valuenow");
});

it("rejects invalid telemetry without treating it as zero and formats bytes consistently", () => {
  expect(machineResourcesSchema.safeParse({ ...resources, cpu: { ...resources.cpu, usage_percent: -1 } }).success).toBe(false);
  expect(resourceBytes(null)).toBe("—");
  expect(resourceBytes(Number.NaN)).toBe("—");
  expect(resourceBytes(16 * gib)).toBe("16 GiB");
});

it("flags high CPU and memory and hides an available figure that only repeats total minus used", () => {
  const busy = { ...resources, cpu: { ...resources.cpu, usage_percent: 99.1 }, memory: { total_bytes: 32 * gib, used_bytes: 31 * gib, available_bytes: gib } };
  const html = render(busy);
  expect(html.match(/data-level="high"/g)).toHaveLength(2);
  expect(html).toContain("High");
  expect(html).not.toContain("Available");
  expect(meaningfulAvailableBytes(busy.memory)).toBeNull();
  expect(meaningfulAvailableBytes({ total_bytes: 32 * gib, used_bytes: 20 * gib, available_bytes: 18 * gib })).toBe(18 * gib);
  expect(render({ ...resources, memory: { total_bytes: 32 * gib, used_bytes: 20 * gib, available_bytes: 18 * gib } })).toContain("Available");
});
