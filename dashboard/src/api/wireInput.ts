import type { z } from "zod";

export type WireInput<Schema extends z.ZodType, Response extends z.input<Schema>> = Response;
