import type { ReactNode } from "react";
import { createComponentImplementation } from "@a2ui/react";
import { Catalog, type ComponentApi } from "@a2ui/web_core";
import { basicCatalog } from "@a2ui/web_core/catalogs/basic/v1";
import { CommonSchemas } from "@a2ui/web_core/v1_0";
// A2UI 0.17 reads zod 3 internals, so component APIs use the v3 build; data inside the blocks uses the app's zod.
import { z } from "zod/v3";
import { AreaBarsBlock, DeployTimelineBlock, StatTilesBlock } from "./ReleaseNoteBlocks";
import { DemoVideoBlock, VerificationCaptureBlock } from "./VerificationCaptureBlock";

/** The catalogId the release-note generator puts in `createSurface`. */
export const RELEASE_NOTES_CATALOG_ID = "https://agentdesk.local/a2ui/catalogs/release-notes/v1/catalog.json";

// Each takes one data binding and nothing else, so the model can place a block but never write its numbers.
// The schema is typed as A2UI's own ComponentApi: inferring props across the two zod builds runs tsc out of memory,
// and the blocks validate their data themselves.
function bindingComponent(name: string, prop: string, Block: (props: { value: unknown }) => ReactNode) {
  const binding = CommonSchemas.DataBinding as unknown as z.ZodTypeAny;
  const api: ComponentApi = { name, schema: z.object({ [prop]: binding }) as unknown as ComponentApi["schema"] };
  return createComponentImplementation(api, ({ props }) => <Block value={(props as Record<string, unknown>)[prop]} />);
}

const StatTiles = bindingComponent("StatTiles", "stats", ({ value }) => <StatTilesBlock stats={value} />);
const DeployTimeline = bindingComponent("DeployTimeline", "timeline", ({ value }) => <DeployTimelineBlock timeline={value} />);
const AreaBars = bindingComponent("AreaBars", "areas", ({ value }) => <AreaBarsBlock areas={value} />);
const VerificationCapture = bindingComponent("VerificationCapture", "capture", VerificationCaptureBlock);
const DemoVideo = bindingComponent("DemoVideo", "video", DemoVideoBlock);

// A surface names one catalog, so the basic components and ours ship together.
// `basicCatalog` carries the custom-element implementations; `BASIC_COMPONENTS` is API-only and renders nothing.
export const releaseNotesCatalog = new Catalog(
  RELEASE_NOTES_CATALOG_ID,
  "1.0",
  [...basicCatalog.components.values(), StatTiles, DeployTimeline, AreaBars, VerificationCapture, DemoVideo],
  [...basicCatalog.functions.values()],
);
