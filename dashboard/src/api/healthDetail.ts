import { z } from "zod";
const healthStatusSchema = z.enum(["healthy", "degraded", "unhealthy"]);
export const dashboardHealthProviderSchema = z.looseObject({
  "name": z.string(),
  "connected": z.boolean(),
  "active_turns": z.number(),
  "queue_depth": z.number(),
  "sessions": z.number(),
  "restart_pending": z.boolean(),
  "last_turn_at": z.string().nullable(),
});
export const dashboardHealthDetailSchema = z.looseObject({
  "status": healthStatusSchema,
  "version": z.string(),
  "deferred_hooks": z.number(),
  "queue_depth": z.number(),
  "watcher_count": z.number(),
  "recovery_duration": z.number(),
  "degraded_reasons": z.array(z.string()),
  "uptime_secs": z.number().optional(),
  "global_active": z.number().optional(),
  "global_finalizing": z.number().optional(),
  "db": z.boolean(),
  "dashboard": z.boolean(),
  "startup_degraded_reasons": z.array(z.json()),
  "providers": z.array(dashboardHealthProviderSchema).optional(),
});
