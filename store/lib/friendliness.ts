import type { App } from "./types";

export const LEVELS = [
  "Discoverable", "Scriptable", "Silicon sign-in", "Scoped access", "Reliable workflows", "Full support",
] as const;

export const LEVEL_OPTIONS = [
  { value: "", label: "All levels" },
  ...LEVELS.map((name, index) => ({ value: String(index + 1), label: `L${index + 1}${index < 5 ? "+" : ""} · ${name}` })),
];

export function minimumLevel(value?: string) {
  return value && /^[1-6]$/.test(value) ? value : "";
}

export function byLevel(a: App, b: App) {
  return (b.silicon_friendly_level ?? 0) - (a.silicon_friendly_level ?? 0);
}

export function installTargets(app: App) {
  return app.mcp ? [...new Set([...(app.latest_production ? app.targets : []), ...(app.mcp_targets ?? [])])] : app.targets;
}
