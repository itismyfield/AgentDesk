import type { ReactNode } from "react";
import { createComponentImplementation } from "@a2ui/react";
import { Catalog, type ComponentApi } from "@a2ui/web_core";
import { basicCatalog } from "@a2ui/web_core/catalogs/basic/v1";
import { CommonSchemas } from "@a2ui/web_core/v1_0";
import { z } from "zod/v3";
import { AreaBarsBlock, DeployTimelineBlock, StatTilesBlock } from "./ReleaseNoteBlocks";
import { DemoVideoBlock, VerificationCaptureBlock } from "./VerificationCaptureBlock";

export const RELEASE_NOTES_CATALOG_ID = "https://agentdesk.local/a2ui/catalogs/release-notes/v1/catalog.json";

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

export const releaseNotesCatalog = new Catalog(
  RELEASE_NOTES_CATALOG_ID,
  "1.0",
  [...basicCatalog.components.values(), StatTiles, DeployTimeline, AreaBars, VerificationCapture, DemoVideo],
  [...basicCatalog.functions.values()],
);
