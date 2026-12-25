import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  mock,
  spyOn,
  test,
} from "bun:test";
import "fake-indexeddb/auto";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import type {
  BundleSummary,
  ComplianceReport,
  Engine,
  RemoteRecipe,
} from "../lib/crisp";
import * as crisp from "../lib/crisp";
import type { ServerContextValue } from "../lib/servers";
import * as servers from "../lib/servers";
import { getStore } from "../lib/store";

// React DOM decides whether a DOM exists when it is first imported, so the
// DOM is registered before the dynamic imports below.
GlobalRegistrator.register({ url: "http://localhost/" });
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let context: Record<string, unknown> = {};

mock.module("../lib/servers", () => ({
  ...servers,
  useServer: () => context,
}));
mock.module("../hooks/useEngine", () => ({
  useEngine: () => ({ engine: null }),
}));

const React = await import("react");
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { MemoryRouter } = await import("react-router-dom");
const { Browse } = await import("./Browse");

const mounted: { unmount: () => void }[] = [];

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount());
});

async function render() {
  const host = document.createElement("div");
  document.body.replaceChildren(host);
  const root = createRoot(host);
  mounted.push(root);
  const again = () =>
    act(async () => {
      root.render(
        React.createElement(MemoryRouter, null, React.createElement(Browse)),
      );
    });
  await again();
  return { host, again };
}

/** An online server whose browse call behaves as given. */
function online(
  username: string | null,
  readsNeedAccount: boolean,
  browse: () => Promise<{ recipes: never[] }>,
) {
  const calls: string[] = [];
  const client: () => Promise<unknown> = async () => ({
    browse: () => {
      calls.push("browse");
      return browse();
    },
    free: () => {},
  });
  const sessionEnded: ServerContextValue["sessionEnded"] = async () => {
    calls.push("sessionEnded");
    context = { ...context, username: null };
  };
  context = {
    url: "https://crisp.example",
    status: "online",
    username,
    info: { reads_need_account: readsNeedAccount },
    client,
    sessionEnded,
  };
  return calls;
}

const nothing = async () => ({ recipes: [] });

/** The server's answer to a session it no longer knows. */
async function refused(): Promise<never> {
  const error = new Error("unauthorized");
  error.name = "CrispFailure";
  throw Object.assign(error, { status: 401 });
}

const prompt = (host: HTMLElement) =>
  host.querySelector("[data-testid=browse-sign-in]");

afterAll(async () => {
  await GlobalRegistrator.unregister();
});

describe("Browse on a server that keeps its recipes to accounts", () => {
  test("asks a signed-out cook to sign in, and loads nothing", async () => {
    const calls = online(null, true, nothing);
    const { host } = await render();
    expect(prompt(host)?.textContent).toContain("https://crisp.example");
    expect(prompt(host)?.querySelector("a")?.getAttribute("href")).toBe(
      "/settings",
    );
    expect(calls).toEqual([]);
  });

  test("a signed-in cook browses", async () => {
    const calls = online("ada", true, nothing);
    const { host } = await render();
    expect(prompt(host)).toBeNull();
    expect(calls).toEqual(["browse"]);
  });

  test("a session the server ended asks to sign in, not a load error", async () => {
    const calls = online("ada", true, refused);
    const { host, again } = await render();
    await again();
    expect(calls).toEqual(["browse", "sessionEnded"]);
    expect(prompt(host)).not.toBeNull();
    expect(host.querySelector("[role=alert]")).toBeNull();
  });

  test("a public server is browsed signed out", async () => {
    const calls = online(null, false, nothing);
    const { host } = await render();
    expect(prompt(host)).toBeNull();
    expect(calls).toEqual(["browse"]);
  });
});

/** A published file: its bytes are one number, which the fake engine reads. */
interface Published {
  docId: string;
  /** The key the server stores the file under. */
  key: string;
  modifiedAt: number;
  /** Each recipe's id and revision. */
  recipes: { id: string; revision: string }[];
}

const BOOK_1: Published = {
  docId: "rbk1book",
  key: "hash-of-edition-1",
  modifiedAt: 100,
  recipes: [
    { id: "rcp1soup", revision: "rev1soup-a" },
    { id: "rcp1cake", revision: "rev1cake-a" },
  ],
};
const BOOK_2: Published = {
  docId: "rbk1book",
  key: "hash-of-edition-2",
  modifiedAt: 200,
  recipes: [
    { id: "rcp1soup", revision: "rev1soup-b" },
    { id: "rcp1cake", revision: "rev1cake-b" },
  ],
};
const RECIPE_1: Published = {
  docId: "rcp1stew",
  key: "rev1stew-a",
  modifiedAt: 100,
  recipes: [{ id: "rcp1stew", revision: "rev1stew-a" }],
};
const RECIPE_2: Published = {
  docId: "rcp1stew",
  key: "rev1stew-b",
  modifiedAt: 200,
  recipes: [{ id: "rcp1stew", revision: "rev1stew-b" }],
};
const FILES = [BOOK_1, BOOK_2, RECIPE_1, RECIPE_2];
const bytesOf = (file: Published) => new Uint8Array([FILES.indexOf(file)]);

const report: ComplianceReport = {
  crisp_report: 1,
  compliant: true,
  class: "structural",
  format_version: 1,
  trust: "author-signed",
  verified_at: 0,
  checks: [],
};

const fakeEngine = {
  Bundle: {
    open: (bytes: Uint8Array) => {
      const file = FILES[bytes[0] ?? -1];
      if (!file) throw new Error("not a file");
      return {
        verify: () => report,
        summary: () =>
          ({
            doc_id: file.docId,
            kind: file.docId.startsWith("rbk") ? "book" : "recipe",
            title: file.key,
            recipes: file.recipes,
            modified_at: file.modifiedAt,
          }) as unknown as BundleSummary,
        free: () => {},
      };
    },
  },
} as unknown as Engine;

/** The rows a server lists for a file: one per recipe, by its own revision. */
const rows = (file: Published): RemoteRecipe[] =>
  file.recipes.map(({ id, revision }) => ({
    doc_id: file.docId,
    recipe_id: id,
    revision,
    title: id,
    authors: [],
    tags: [],
    allergens: [],
    language: "en",
    modified_at: file.modifiedAt,
  }));

/**
 * An online server that lists `listed` and stores `stored`, oldest first,
 * each found by its key or as the latest of its document.
 */
function serving(listed: Published, stored: Published[]) {
  context = {
    url: "https://crisp.example",
    status: "online",
    username: null,
    info: { reads_need_account: false },
    client: async () => ({
      browse: async () => ({ recipes: rows(listed) }),
      download: async (docId: string, revision?: string | null) => {
        const file = stored.findLast(
          (f) => f.docId === docId && (revision == null || f.key === revision),
        );
        return file ? bytesOf(file) : null;
      },
      free: () => {},
    }),
    sessionEnded: async () => {},
  };
}

const cards = (host: HTMLElement) => [
  ...host.querySelectorAll<HTMLElement>("article.result-card"),
];

/** Presses the save or update button of a listed recipe. */
async function press(card: HTMLElement | undefined, label: string) {
  const button = card?.querySelector("button");
  expect(button?.textContent).toBe(label);
  await act(async () => button?.click());
  // The button is disabled, or gone, until the file is stored or refused.
  while (card?.querySelector("button")?.disabled) {
    await act(() => Bun.sleep(1));
  }
}

const held = async (file: Published) =>
  (await getStore()).bundles.get(file.docId);

describe("saving from Browse", () => {
  const engine = spyOn(crisp, "loadEngine");
  const languages = spyOn(crisp, "preferredLanguages");

  beforeEach(async () => {
    engine.mockImplementation(async () => fakeEngine);
    languages.mockImplementation(() => ["en"]);
    const { bundles } = await getStore();
    for (const record of await bundles.all())
      await bundles.delete(record.docId);
  });

  afterAll(() => {
    engine.mockRestore();
    languages.mockRestore();
  });

  test("any recipe of a book saves the whole book, then updates it", async () => {
    serving(BOOK_1, [BOOK_1]);
    const first = await render();
    await press(cards(first.host)[1], "Save to library");
    expect(await held(BOOK_1)).toMatchObject({
      kind: "book",
      bytes: bytesOf(BOOK_1),
    });
    for (const card of cards(first.host)) {
      expect(card.textContent).toContain("In your library");
      expect(card.querySelector("button")).toBeNull();
    }

    serving(BOOK_2, [BOOK_1, BOOK_2]);
    const second = await render();
    await press(cards(second.host)[1], "Update");
    expect((await held(BOOK_2))?.bytes).toEqual(bytesOf(BOOK_2));
    for (const card of cards(second.host)) {
      expect(card.querySelector("button")).toBeNull();
    }
  });

  test("a book the server no longer has is reported gone", async () => {
    serving(BOOK_1, []);
    const { host } = await render();
    await press(cards(host)[0], "Save to library");
    expect(host.querySelector("[role=alert]")?.textContent).toBe(
      "The server no longer has this recipe.",
    );
    expect(await held(BOOK_1)).toBeUndefined();
  });

  test("a recipe saves the revision listed, not the latest", async () => {
    serving(RECIPE_1, [RECIPE_1, RECIPE_2]);
    const { host } = await render();
    await press(cards(host)[0], "Save to library");
    expect((await held(RECIPE_1))?.bytes).toEqual(bytesOf(RECIPE_1));
  });

  test("a withdrawn recipe revision is not swapped for another", async () => {
    serving(RECIPE_1, [RECIPE_2]);
    const { host } = await render();
    await press(cards(host)[0], "Save to library");
    expect(host.querySelector("[role=alert]")).not.toBeNull();
    expect(await held(RECIPE_1)).toBeUndefined();
  });
});
