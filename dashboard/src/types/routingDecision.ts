import { z } from "zod";

export const routingDecisionTraceSchema = z.object({
  policy_name: z.string(),
  hit_policy: z.string(),
  matched_rule_ids: z.array(z.string()),
  inputs: z.object({ eligible_candidates: z.number().int().positive() }),
});

export type RoutingDecisionTrace = z.infer<typeof routingDecisionTraceSchema>;
