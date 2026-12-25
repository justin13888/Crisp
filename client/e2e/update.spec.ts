import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { expect, type Page, test } from "@playwright/test";
import {
  generateIdentity,
  getRecord,
  type OpenedFile,
  openFile,
  sealFile,
  waitForDatabase,
} from "./helpers";

// A recipe revised on another device reaches this one through Browse. The
// files are sealed by the real engine; the server is faked at the network,
// on the page's own origin, where a production build looks for it.

const PASSPHRASE = "correct horse battery staple";
const SOURCE = fileURLToPath(
  new URL("../../spec/compliance/valid/minimal.crisp", import.meta.url),
);
const PUBLISHED_AT = 1_750_000_000;

const SERVER_INFO = {
  api_versions: ["v1"],
  core_version: "0.1.0",
  format_version: { current: 1, min_supported: 1, max_supported: 1 },
  platform_keys: [
    {
      usr_id: "usr1platform",
      ed25519: "11".repeat(32),
      ml_dsa_65: "22".repeat(1952),
    },
  ],
  key_set_signatures: [],
  oidc_sign_in: false,
  reads_need_account: false,
};

/** One revision as the fake server holds it. */
interface Revision extends OpenedFile {
  bytes: Uint8Array;
  modifiedAt: number;
}

/** Serves the last revision published; returns how to publish one. */
async function fakeServer(page: Page, origin: string) {
  let latest: Revision | null = null;
  await page.route(`${origin}/api/v1/**`, async (route) => {
    const path = new URL(route.request().url()).pathname.replace("/api/v1", "");
    if (path === "/server-info") {
      await route.fulfill({ json: SERVER_INFO });
    } else if (path === "/recipes" && latest) {
      const row = {
        doc_id: latest.docId,
        recipe_id: latest.docId,
        recipe_revision: latest.revision,
        title: latest.title,
        language: "en",
        summary: null,
        authors: [],
        tags: [],
        cuisine: [],
        course: [],
        diet: [],
        allergens: [],
        license: "CC-BY-4.0",
        created_at: PUBLISHED_AT,
        modified_at: latest.modifiedAt,
      };
      await route.fulfill({ json: { recipes: [row], limit: 20, offset: 0 } });
    } else if (
      latest &&
      path === `/bundles/${latest.docId}/${latest.revision}`
    ) {
      await route.fulfill({
        contentType: "application/crisp+cbor",
        body: Buffer.from(latest.bytes),
      });
    } else {
      await route.fulfill({ status: 404, json: { status: 404 } });
    }
  });
  return (revision: Revision) => {
    latest = revision;
  };
}

/** Opens the app beside a server; returns how to seal and publish on it. */
async function setUp(page: Page, origin: string) {
  const publish = await fakeServer(page, origin);
  await page.goto("/");
  await waitForDatabase(page);
  const { wrappedKey } = await generateIdentity(page, PASSPHRASE);
  const seal = async (source: Uint8Array, title: string, at: number) => {
    const key = { wrappedKey, passphrase: PASSPHRASE };
    const bytes = await sealFile(page, key, source, title, at);
    return { ...(await openFile(page, bytes)), bytes, modifiedAt: at };
  };
  const first = await seal(
    new Uint8Array(await readFile(SOURCE)),
    "First Soup",
    PUBLISHED_AT,
  );
  publish(first);
  return { publish, seal, first };
}

/** The held revision of a document. */
const heldRevision = async (page: Page, docId: string) =>
  (await getRecord(page, "bundles", docId))?.revision;

test("a second revision is offered as an update and opens", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(90_000);
  const { publish, seal, first } = await setUp(page, baseURL ?? "");

  await page.goto("/browse");
  const card = page.locator("article.result-card");
  await card.getByRole("button", { name: "Save to library" }).click();
  await expect(card).toContainText("In your library");
  await expect(card.getByRole("button")).toHaveCount(0);

  const second = await seal(first.bytes, "Second Soup", PUBLISHED_AT + 60);
  expect(second.docId).toBe(first.docId);
  publish(second);
  await page.reload();
  await expect(card).toContainText("Second Soup");
  await card.getByRole("button", { name: "Update" }).click();
  await expect(card.getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("dialog")).toHaveCount(0);

  await card.getByRole("link", { name: "Open" }).click();
  await expect(
    page.getByRole("heading", { level: 1, name: "Second Soup" }),
  ).toBeVisible();
});

test("an update asks before it replaces an unpublished revision", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(90_000);
  const { publish, seal, first } = await setUp(page, baseURL ?? "");

  // Edited here and never published, then revised elsewhere.
  const local = await seal(first.bytes, "My Soup", PUBLISHED_AT + 30);
  await page.goto("/");
  await page.getByTestId("crisp-file-input").setInputFiles({
    name: "mine.crisp",
    mimeType: "application/crisp+cbor",
    buffer: Buffer.from(local.bytes),
  });
  await expect(page.locator("article.recipe-card")).toHaveCount(1);
  const second = await seal(first.bytes, "Second Soup", PUBLISHED_AT + 60);
  publish(second);

  await page.goto("/browse");
  const card = page.locator("article.result-card");
  const dialog = page.getByRole("dialog");
  await card.getByRole("button", { name: "Update" }).click();
  await expect(dialog).toContainText("“My Soup”");
  await expect(dialog).toContainText("can’t be recovered");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  expect(await heldRevision(page, first.docId)).toBe(local.revision);

  await card.getByRole("button", { name: "Update" }).click();
  await dialog.getByRole("button", { name: "Replace my copy" }).click();
  await expect(card.getByRole("button")).toHaveCount(0);
  expect(await heldRevision(page, first.docId)).toBe(second.revision);
});
