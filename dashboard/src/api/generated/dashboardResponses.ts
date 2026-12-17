import type { ServerResponseContract } from "./server";
import type { RuntimeResponseContract } from "./runtime";
import type { EngineResponseContract } from "./engine";

export type * from "./server";
export type * from "./runtime";
export type * from "./engine";
export * from "./dashboardResponseSchemas";

export type DashboardResponseContract = ServerResponseContract & RuntimeResponseContract & EngineResponseContract;
