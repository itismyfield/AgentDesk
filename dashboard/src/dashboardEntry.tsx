import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { BrowserRouter } from "react-router";
import App from "./App";
import { HomeVisitBoundary } from "./contexts/HomeVisit";
import { DashboardAuthGate } from "./app/DashboardAuthGate";
import { onCredentialChange } from "./api/authState";
import { clearDashboardResponseStorage } from "./app/responseStorage";
import { queryClient } from "./app/queryClient";
import { ToastProvider } from "./components/common/overlay/ToastProvider";
import {
  DEFAULT_ACCENT_PRESET,
  applyThemeAccentDataset,
  readStoredAccentPreset,
  readStoredThemePreference,
  resolveThemePreference,
} from "./app/themePreferences";
import "./styles/main.css";
import "./styles/agentdesk-ui-kit-bridge.css";
import "./styles/main.components.css";

const prefersDarkScheme = window.matchMedia("(prefers-color-scheme: dark)").matches;
const initialThemePreference = readStoredThemePreference(window.localStorage, "dark");
const initialAccentPreset = readStoredAccentPreset(window.localStorage, DEFAULT_ACCENT_PRESET);

onCredentialChange(() => {
  clearDashboardResponseStorage();
  void queryClient.cancelQueries();
  queryClient.clear();
});

applyThemeAccentDataset(
  document.documentElement,
  resolveThemePreference(initialThemePreference, prefersDarkScheme),
  initialAccentPreset,
);

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <QueryClientProvider client={queryClient}>
      <BrowserRouter>
        <ToastProvider>
          <DashboardAuthGate><HomeVisitBoundary><App /></HomeVisitBoundary></DashboardAuthGate>
        </ToastProvider>
      </BrowserRouter>
    </QueryClientProvider>
  </React.StrictMode>,
);
