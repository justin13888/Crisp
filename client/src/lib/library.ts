/**
 * The local library: every recipe is one atomic `.crisp` file, stored as-is
 * in IndexedDB together with its last verification report. Import, save,
 * export, and delete all move whole files.
 */

import {
  type Bundle,
  type BundleSummary,
  type ComplianceReport,
  loadEngine,
  nowSeconds,
  preferredLanguages,
} from "./crisp";
import { isRecord } from "./isRecord";
import { createLogger } from "./log";
import { type TrustedServer, trustedServers } from "./pins";
import { type BundleRecord, getStore } from "./store";

const log = createLogger("library");

/** The file extension and media type of a Crisp file. */
export const CRISP_EXTENSION = ".crisp";
/** The media type of a Crisp file. */
export const CRISP_MEDIA_TYPE = "application/crisp+cbor";

/** A stored file, opened and verified. */
export interface LibraryEntry {
  /** The stored record. */
  record: BundleRecord;
  /** A fresh summary in the reader's language. */
  summary: BundleSummary;
  /** A fresh verification report. */
  report: ComplianceReport;
}

/** What happened to an imported file. */
export interface ImportResult {
  /** The stored entry. */
  entry: LibraryEntry;
  /** Whether it replaced an existing copy of the same document. */
  replaced: boolean;
}

/** The failure code of an endorsement its server revoked (spec §8.8). */
export const REVOKED = "E.SIG.REVOKED";

/** Whether `report` says the endorsing server withdrew its endorsement. */
export function endorsementWithdrawn(report: ComplianceReport): boolean {
  return report.checks.some(
    (check) => check.status === "fail" && check.code === REVOKED,
  );
}

/**
 * Verifies an opened file against every pinned server key, then — when it
 * is endorsed — against each server's own keys and held revocations, so a
 * server can withdraw only the endorsements its own keys made (spec §8.8).
 */
export function verifyTrusted(
  bundle: Pick<Bundle, "verify" | "verifyWithRevocations">,
  servers: TrustedServer[],
  now: number,
): ComplianceReport {
  const report = bundle.verify(
    servers.flatMap((server) => server.keys),
    now,
  );
  if (report.trust !== "endorsed") return report;
  for (const { keys, revocations } of servers) {
    if (revocations.length === 0) continue;
    const checked = bundle.verifyWithRevocations(keys, revocations, now);
    if (endorsementWithdrawn(checked)) return checked;
  }
  return report;
}

/** Opens and verifies file bytes against what this device trusts. */
export async function inspect(bytes: Uint8Array): Promise<{
  bundle: Bundle;
  summary: BundleSummary;
  report: ComplianceReport;
}> {
  const engine = await loadEngine();
  const bundle = engine.Bundle.open(bytes);
  const report = verifyTrusted(bundle, await trustedServers(), nowSeconds());
  const summary = bundle.summary(preferredLanguages());
  if (endorsementWithdrawn(report)) {
    log.info("endorsement.withdrawn", { docId: summary.doc_id });
  }
  return { bundle, summary, report };
}

/** Opens and verifies bytes to store; refuses a file that is not compliant. */
async function admit(
  bytes: Uint8Array,
): Promise<Pick<LibraryEntry, "summary" | "report">> {
  const { bundle, summary, report } = await inspect(bytes);
  bundle.free();
  if (!report.compliant) {
    const failed = report.checks.find((c) => c.status === "fail");
    throw new Error(
      `This file does not verify${failed?.detail ? `: ${failed.detail}` : "."}`,
    );
  }
  return { summary, report };
}

/** Stores an admitted file over `existing`, the copy held of its document. */
async function storeAdmitted(
  bytes: Uint8Array,
  { summary, report }: Pick<LibraryEntry, "summary" | "report">,
  existing: BundleRecord | undefined,
  revisionPublished: boolean,
): Promise<ImportResult> {
  const now = Date.now();
  const record: BundleRecord = {
    docId: summary.doc_id,
    kind: summary.kind === "book" ? "book" : "recipe",
    title: summary.title,
    revision: summary.recipes[0]?.revision ?? "",
    bytes,
    report,
    published: revisionPublished || (existing?.published ?? false),
    publishedTo: existing?.publishedTo,
    revisionPublished,
    importedAt: existing?.importedAt ?? now,
    updatedAt: now,
  };
  await (await getStore()).bundles.put(record);
  log.info("stored", {
    docId: record.docId,
    revision: record.revision,
    trust: report.trust,
    revisionPublished,
    replaced: Boolean(existing),
    replacedRevision: existing?.revision,
  });
  return { entry: { record, summary, report }, replaced: Boolean(existing) };
}

/**
 * Stores `.crisp` bytes in the library. The file must open and be
 * structurally compliant; anything else is refused with the report.
 */
export async function addFile(bytes: Uint8Array): Promise<ImportResult> {
  const admitted = await admit(bytes);
  const existing = await (await getStore()).bundles.get(
    admitted.summary.doc_id,
  );
  const endorsed = admitted.report.trust === "endorsed";
  return storeAdmitted(bytes, admitted, existing, endorsed);
}

/** What came of storing a downloaded file. */
export type DownloadResult =
  | { kind: "stored"; entry: LibraryEntry }
  /** Nothing was stored: `held` would be lost, and the cook has to agree. */
  | { kind: "unpublished"; held: BundleRecord };

/**
 * Stores a file downloaded from a server. A held copy that is not known to
 * be published is replaced only when `agreed` is its `updatedAt`, so the
 * cook's agreement covers the copy they were asked about and no later edit.
 */
export async function addDownload(
  bytes: Uint8Array,
  agreed: number | null = null,
): Promise<DownloadResult> {
  const admitted = await admit(bytes);
  const held = await (await getStore()).bundles.get(admitted.summary.doc_id);
  if (held && !held.revisionPublished && held.updatedAt !== agreed) {
    log.info("download.held-unpublished", {
      docId: held.docId,
      held: held.revision,
      offered: admitted.summary.recipes[0]?.revision,
    });
    return { kind: "unpublished", held };
  }
  const { entry } = await storeAdmitted(bytes, admitted, held, true);
  return { kind: "stored", entry };
}

/** What this device holds of a document, to compare with a server's copy. */
export interface HeldCopy {
  /** The revision of each recipe in the file. */
  revisions: string[];
  /** When the file was last edited (epoch seconds). */
  modifiedAt: number;
}

/** The comparable part of a file's summary. */
export function heldCopy(
  summary: Pick<BundleSummary, "recipes" | "modified_at">,
): HeldCopy {
  return {
    revisions: summary.recipes.map((recipe) => recipe.revision),
    modifiedAt: summary.modified_at,
  };
}

/** Every readable stored file's {@link HeldCopy}, by document id. */
export async function heldCopies(): Promise<Map<string, HeldCopy>> {
  const engine = await loadEngine();
  const copies = new Map<string, HeldCopy>();
  for (const record of await (await getStore()).bundles.all()) {
    try {
      const bundle = engine.Bundle.open(record.bytes);
      try {
        const summary = bundle.summary(preferredLanguages());
        copies.set(record.docId, heldCopy(summary));
      } finally {
        bundle.free();
      }
    } catch (error: unknown) {
      log.warn("unreadable", { docId: record.docId, error: String(error) });
    }
  }
  return copies;
}

/** Every stored file, newest first, opened and re-verified. */
export async function listEntries(): Promise<LibraryEntry[]> {
  const store = await getStore();
  const records = await store.bundles.all();
  const entries: LibraryEntry[] = [];
  for (const record of records) {
    try {
      const { bundle, summary, report } = await inspect(record.bytes);
      bundle.free();
      entries.push({ record, summary, report });
    } catch (error: unknown) {
      log.warn("unreadable", { docId: record.docId, error: String(error) });
    }
  }
  return entries;
}

/** Opens one stored file. The caller frees the returned bundle. */
export async function openEntry(
  docId: string,
): Promise<(LibraryEntry & { bundle: Bundle }) | null> {
  const store = await getStore();
  const record = await store.bundles.get(docId);
  if (!record) return null;
  const { bundle, summary, report } = await inspect(record.bytes);
  return { record, summary, report, bundle };
}

/** Removes a file, returning it so the removal can be undone. */
export async function removeEntry(docId: string): Promise<BundleRecord | null> {
  const store = await getStore();
  const record = (await store.bundles.get(docId)) ?? null;
  await store.bundles.delete(docId);
  log.info("removed", { docId });
  return record;
}

/** A server and account this device published a document as. */
export interface Publication {
  /** The server's base URL. */
  url: string;
  /** The account's username on that server. */
  username: string;
}

/** Narrows a stored `publishedTo` to the publications it lists. */
export function publications(value: unknown): Publication[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((p: unknown) =>
    isRecord(p) &&
    typeof p["url"] === "string" &&
    typeof p["username"] === "string"
      ? [{ url: p["url"], username: p["username"] }]
      : [],
  );
}

/** Whether `publishedTo` says this device published to `url` as `username`. */
export function publishedHere(
  publishedTo: unknown,
  url: string,
  username: string,
): boolean {
  return publications(publishedTo).some(
    (p) => p.url === url && p.username === username,
  );
}

/** Records that this device published the held copy to `url` as `username`. */
export async function markPublished(
  docId: string,
  url: string,
  username: string,
): Promise<void> {
  const store = await getStore();
  const record = await store.bundles.get(docId);
  if (!record) return;
  const known = publishedHere(record.publishedTo, url, username);
  if (known && record.revisionPublished) return;
  const listed = publications(record.publishedTo);
  await store.bundles.put({
    ...record,
    published: true,
    publishedTo: known ? listed : [...listed, { url, username }],
    revisionPublished: true,
    updatedAt: Date.now(),
  });
  log.info("published.recorded", { docId, url, username });
}

/**
 * Records that `url` no longer offers `revision` of what `username` published
 * of a document, or any of it for `null`. Only a full removal drops the
 * publication. Another server may hold only an older revision, so a held copy
 * that was withdrawn is no longer known to be published. Its bytes stay.
 */
export async function markUnpublished(
  docId: string,
  url: string,
  username: string,
  revision: string | null = null,
): Promise<void> {
  const store = await getStore();
  const record = await store.bundles.get(docId);
  if (!record) return;
  const remaining = publications(record.publishedTo).filter(
    (p) => revision !== null || p.url !== url || p.username !== username,
  );
  const withdrawn = revision === null || revision === record.revision;
  await store.bundles.put({
    ...record,
    published: remaining.length > 0,
    publishedTo: remaining,
    revisionPublished: !withdrawn && record.revisionPublished === true,
    updatedAt: Date.now(),
  });
  log.info("unpublished", { docId, url, username, revision, withdrawn });
}

/** Records that `username`'s account on `url` and all it published are gone. */
export async function markAccountDeleted(
  url: string,
  username: string,
): Promise<void> {
  for (const record of await (await getStore()).bundles.all()) {
    if (!publishedHere(record.publishedTo, url, username)) continue;
    await markUnpublished(record.docId, url, username);
  }
}

/** Puts a removed file back. */
export async function restoreEntry(record: BundleRecord): Promise<void> {
  const store = await getStore();
  await store.bundles.put(record);
  log.info("restored", { docId: record.docId });
}

/** A safe file name for a recipe title. */
export function fileName(title: string): string {
  const slug = title
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
  return `${slug || "recipe"}${CRISP_EXTENSION}`;
}

/**
 * Hands a file to the user: the share sheet where the platform can share
 * files (phones), otherwise a download.
 */
export async function exportFile(
  bytes: Uint8Array,
  name: string,
  mediaType: string = CRISP_MEDIA_TYPE,
): Promise<"shared" | "downloaded" | "cancelled"> {
  const blob = new Blob([bytes.slice().buffer], { type: mediaType });
  const file = new File([blob], name, { type: mediaType });
  if (
    typeof navigator.canShare === "function" &&
    navigator.canShare({ files: [file] })
  ) {
    try {
      await navigator.share({ files: [file], title: name });
      return "shared";
    } catch (error: unknown) {
      if (error instanceof DOMException && error.name === "AbortError") {
        return "cancelled";
      }
      log.warn("share.failed", { error: String(error) });
    }
  }
  const url = URL.createObjectURL(blob);
  try {
    const link = document.createElement("a");
    link.href = url;
    link.download = name;
    document.body.append(link);
    link.click();
    link.remove();
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
  }
  return "downloaded";
}

/** Reads a picked or dropped file's bytes. */
export async function readFile(file: Blob): Promise<Uint8Array> {
  return new Uint8Array(await file.arrayBuffer());
}
