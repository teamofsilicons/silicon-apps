/** Where a form or a link may send the visitor back to. */

/** Only a local path that starts with one slash, so a form can never send the visitor to another site. */
export function localPath(value: unknown, fallback = "/"): string {
  if (typeof value !== "string") return fallback;
  const trimmed = value.trim();
  if (!trimmed.startsWith("/") || trimmed.startsWith("//") || /[\\\r\n\t]/.test(trimmed) || trimmed.length > 2000) return fallback;
  return trimmed;
}
