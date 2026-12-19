import { z } from "zod";

export const routingDecisionTraceSchema = z.object({
  policy_name: z.string(),
  hit_policy: z.string(),
  matched_rule_ids: z.array(z.string()),
  inputs: z.object({
    eligible_candidates: z.int().nonnegative().nullish(),
    target_instance_id: z.string().nullish(),
  }).catchall(z.unknown()),
});

export type RoutingDecisionTrace = z.infer<typeof routingDecisionTraceSchema>;
