import React from "react";
import ReactDOM from "react-dom/client";
import { installStaleChunkReload } from "./app/staleChunkReload";
import { HandoffPage } from "./handoff/HandoffPage";

const { pathname, search, hash } = window.location;
if (pathname === "/handoff" || pathname.startsWith("/handoff/")) {
  document.title = "도움 요청 · AgentDesk";
  const id = search || hash ? undefined : /^\/handoff\/([A-Za-z0-9_-]{21}[AQgw])$/.exec(pathname)?.[1];
  ReactDOM.createRoot(document.getElementById("root")!).render(
    <React.StrictMode><HandoffPage id={id} /></React.StrictMode>,
  );
} else {
  const policy = document.querySelector<HTMLMetaElement>('meta[name="referrer"]');
  if (policy) policy.content = "strict-origin-when-cross-origin";
  const fonts = document.querySelector<HTMLTemplateElement>("#dashboard-fonts");
  if (fonts) document.head.append(fonts.content);
  installStaleChunkReload();
  void import("./dashboardEntry");
}
