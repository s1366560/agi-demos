/** Structured REPL output only; selection is made by the declared tool contract. */
export type ToolResultMediaStoreV2 = "device" | "conversation_tool_media";
export type ReplMediaReferenceV2 = Readonly<{
  store: ToolResultMediaStoreV2;
  kind: "image" | "audio";
  artifactId: string;
  mimeType: string;
  sizeBytes: number;
}>;
export type ReplOutputEntryV2 =
  | Readonly<{ kind: "text"; text: string }>
  | ReplMediaReferenceV2
  | Readonly<{ kind: "unavailable"; reason: "media_size_limit" }>;
export type ReplOutputPresentationV2 = Readonly<{
  kind: "repl_output";
  entries: readonly ReplOutputEntryV2[];
}>;
export type ToolResultMediaV2 = Readonly<{
  store: ToolResultMediaStoreV2;
  artifactId: string;
  mimeType: string;
  bytes: Uint8Array;
}>;

const MAX_ENTRIES = 256;
const MAX_TEXT = 32768;
const MAX_MEDIA = 10 * 1024 * 1024;
const MAX_CELL_MEDIA = 32 * 1024 * 1024;
const imageTypes = new Set(["image/png", "image/jpeg", "image/webp"]);
const audioTypes = new Set([
  "audio/wav",
  "audio/x-wav",
  "audio/mpeg",
  "audio/ogg",
]);
function record(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}
function media(value: unknown): ReplMediaReferenceV2 | null {
  const item = record(value);
  if (
    !item ||
    (item.store !== "device" && item.store !== "conversation_tool_media") ||
    (item.kind !== "image" && item.kind !== "audio") ||
    typeof item.artifactId !== "string" ||
    !/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,255}$/u.test(item.artifactId) ||
    typeof item.mimeType !== "string" ||
    !(item.kind === "image" ? imageTypes : audioTypes).has(item.mimeType) ||
    typeof item.sizeBytes !== "number" ||
    !Number.isSafeInteger(item.sizeBytes) ||
    item.sizeBytes < 1
  )
    return null;
  return Object.freeze({
    store: item.store,
    kind: item.kind,
    artifactId: item.artifactId,
    mimeType: item.mimeType,
    sizeBytes: item.sizeBytes,
  });
}
export function validateReplOutputPresentationV2(
  value: unknown,
): ReplOutputPresentationV2 | null {
  const source = record(value);
  if (
    source?.kind !== "repl_output" ||
    !Array.isArray(source.entries) ||
    source.entries.length > MAX_ENTRIES
  )
    return null;
  const entries: ReplOutputEntryV2[] = [];
  let textBudget = MAX_TEXT;
  let mediaBytes = 0;
  for (const input of source.entries) {
    const item = record(input);
    if (item?.kind === "text" && typeof item.text === "string") {
      const text = item.text.slice(0, textBudget);
      textBudget -= text.length;
      entries.push(Object.freeze({ kind: "text", text }));
    } else if (
      item?.kind === "unavailable" &&
      item.reason === "media_size_limit"
    ) {
      entries.push(
        Object.freeze({ kind: "unavailable", reason: "media_size_limit" }),
      );
    } else {
      const reference = media(item);
      if (!reference) return null;
      if (
        reference.sizeBytes > MAX_MEDIA ||
        mediaBytes + reference.sizeBytes > MAX_CELL_MEDIA
      ) {
        entries.push(
          Object.freeze({ kind: "unavailable", reason: "media_size_limit" }),
        );
      } else {
        mediaBytes += reference.sizeBytes;
        entries.push(reference);
      }
    }
  }
  return Object.freeze({
    kind: "repl_output",
    entries: Object.freeze(entries),
  });
}
