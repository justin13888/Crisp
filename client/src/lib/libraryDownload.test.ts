import {
  afterAll,
  beforeEach,
  describe,
  expect,
  mock,
  setSystemTime,
  test,
} from "bun:test";
import * as crisp from "./crisp";
import type { BundleSummary, ComplianceReport, Engine } from "./crisp";
import { getStore } from "./store";

// Storing a server's copy over the one held here. A fake engine stands in
// for the WASM module so each test chooses the revision and report it reads.

let verdict: { revision: string; report: ComplianceReport };

const bundle = {
  verify: () => verdict.report,
  summary: () =>
    ({
      doc_id: "rcp1a",
      kind: "recipe",
      title: "Recipe",
      recipes: [{ revision: verdict.revision }],
      modified_at: 7,
    }) as unknown as BundleSummary,
  free: () => {},
};

const fakeEngine = {
  Bundle: {
    open: (bytes: Uint8Array) => {
      if (bytes.length === 0) throw new Error("not CBOR");
      return bundle;
    },
  },
} as unknown as Engine;

mock.module("./crisp", () => ({
  ...crisp,
  loadEngine: async () => fakeEngine,
  preferredLanguages: () => ["en"],
}));

const {
  addDownload,
  addFile,
  heldCopies,
  markAccountDeleted,
  markPublished,
  markUnpublished,
  publications,
} = await import("./library");

function report(overrides: Partial<ComplianceReport> = {}): ComplianceReport {
  return {
    crisp_report: 1,
    compliant: true,
    class: "structural",
    format_version: 1,
    trust: "author-signed",
    verified_at: 0,
    checks: [],
    ...overrides,
  };
}

const BYTES = new Uint8Array([1, 2, 3]);

beforeEach(async () => {
  const store = await getStore();
  for (const record of await store.bundles.all()) {
    await store.bundles.delete(record.docId);
  }
  verdict = { revision: "rev1a", report: report() };
});

afterAll(() => {
  setSystemTime();
});

describe("addDownload", () => {
  const DOWNLOADED = new Uint8Array([4, 5, 6]);
  const held = async () => (await getStore()).bundles.get("rcp1a");

  /** Makes the next stored or downloaded file `revision`. */
  const next = (revision: string) => {
    verdict = { ...verdict, revision };
  };

  test("stores a new document as published, whatever its trust", async () => {
    expect((await addDownload(DOWNLOADED)).kind).toBe("stored");
    expect(await held()).toMatchObject({
      revision: "rev1a",
      published: true,
      revisionPublished: true,
    });
  });

  test("replaces a downloaded copy without asking", async () => {
    await addDownload(BYTES);
    next("rev1b");
    expect((await addDownload(DOWNLOADED)).kind).toBe("stored");
    expect(await held()).toMatchObject({
      revision: "rev1b",
      bytes: DOWNLOADED,
    });
  });

  test("replaces a copy this device published without asking", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    next("rev1b");
    expect((await addDownload(DOWNLOADED)).kind).toBe("stored");
  });

  test("keeps an unpublished edit of a published document, and says so", async () => {
    await addDownload(BYTES);
    next("rev1b");
    await addFile(BYTES);
    expect((await held())?.published).toBe(true);

    next("rev1c");
    expect(await addDownload(DOWNLOADED)).toMatchObject({
      kind: "unpublished",
      held: { revision: "rev1b" },
    });
    expect(await held()).toMatchObject({ revision: "rev1b", bytes: BYTES });
  });

  test("keeps a copy whose record does not say it was published", async () => {
    await addDownload(BYTES);
    const record = await held();
    if (!record) throw new Error("not stored");
    delete record.revisionPublished;
    await (await getStore()).bundles.put(record);
    expect((await addDownload(DOWNLOADED)).kind).toBe("unpublished");
  });

  test("agreement replaces the copy asked about, not a later edit", async () => {
    setSystemTime(new Date(1_000));
    await addFile(BYTES);
    setSystemTime(new Date(2_000));
    next("rev1b");
    await addFile(BYTES);

    next("rev1c");
    expect((await addDownload(DOWNLOADED, 1_000)).kind).toBe("unpublished");
    expect((await held())?.revision).toBe("rev1b");
    expect((await addDownload(DOWNLOADED, 2_000)).kind).toBe("stored");
    expect((await held())?.revision).toBe("rev1c");
  });

  test("a copy unpublished everywhere is asked about again", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    await markUnpublished("rcp1a", "https://a.example", "ada");
    expect((await addDownload(DOWNLOADED)).kind).toBe("unpublished");
  });

  test("a revision withdrawn from its only server is asked about, though an older one is elsewhere", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://b.example", "ada");
    next("rev1b");
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    await markUnpublished("rcp1a", "https://a.example", "ada");
    expect(await held()).toMatchObject({
      published: true,
      revisionPublished: false,
    });
    next("rev1c");
    expect((await addDownload(DOWNLOADED)).kind).toBe("unpublished");
  });

  test("removing only the held revision is asked about; removing another is not", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    await markUnpublished("rcp1a", "https://a.example", "ada", "rev1z");
    expect((await held())?.revisionPublished).toBe(true);
    await markUnpublished("rcp1a", "https://a.example", "ada", "rev1a");
    const record = await held();
    expect(record).toMatchObject({ published: true, revisionPublished: false });
    expect(publications(record?.publishedTo)).toHaveLength(1);
    expect((await addDownload(DOWNLOADED)).kind).toBe("unpublished");
  });

  test("deleting an account withdraws only what it published", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    await markAccountDeleted("https://a.example", "bob");
    await markAccountDeleted("https://b.example", "ada");
    expect((await held())?.revisionPublished).toBe(true);
    await markAccountDeleted("https://a.example", "ada");
    expect(await held()).toMatchObject({
      published: false,
      publishedTo: [],
      revisionPublished: false,
    });
  });

  test("publishing an edit to the same server marks the edit published", async () => {
    await addFile(BYTES);
    await markPublished("rcp1a", "https://a.example", "ada");
    next("rev1b");
    await addFile(BYTES);
    expect((await held())?.revisionPublished).toBe(false);
    await markPublished("rcp1a", "https://a.example", "ada");
    const record = await held();
    expect(record?.revisionPublished).toBe(true);
    expect(publications(record?.publishedTo)).toHaveLength(1);
  });

  test("refuses a download that does not verify", async () => {
    verdict = { ...verdict, report: report({ compliant: false }) };
    await expect(addDownload(DOWNLOADED)).rejects.toThrow("does not verify");
    expect(await held()).toBeUndefined();
  });
});

describe("heldCopies", () => {
  test("reads each file's revisions and last edit, skipping unreadable ones", async () => {
    const { entry } = await addFile(BYTES);
    await (await getStore()).bundles.put({
      ...entry.record,
      docId: "rcp1broken",
      bytes: new Uint8Array(),
    });
    expect([...(await heldCopies())]).toEqual([
      ["rcp1a", { revisions: ["rev1a"], modifiedAt: 7 }],
    ]);
  });
});
