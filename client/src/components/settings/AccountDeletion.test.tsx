import { afterAll, afterEach, describe, expect, mock, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import * as identity from "../../lib/identity";
import type { IdentityStatus } from "../../lib/identity";
import * as servers from "../../lib/servers";
import type { ServerContextValue } from "../../lib/servers";
import { getStore } from "../../lib/store";

// React DOM decides whether a DOM exists when it is first imported, so the
// DOM is registered before the dynamic imports below.
GlobalRegistrator.register({ url: "http://localhost/" });
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

// Fake server and identity contexts stand in for the providers, so each
// test chooses whether the identity is unlocked and how deletion goes.
let context: Partial<ServerContextValue> = {};
let status: IdentityStatus = "unlocked";
let calls: string[] = [];

mock.module("../../lib/servers", () => ({
  ...servers,
  useServer: () => context,
}));
mock.module("../../lib/identity", () => ({
  ...identity,
  useIdentity: () => ({ status }),
}));
mock.module("./PassphraseFields", () => ({
  UnlockForm: ({ prompt }: { prompt: string }) => prompt,
}));

const React = await import("react");
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { AccountDeletion } = await import("./AccountDeletion");

function signedIn(
  deletion: () => Promise<void> = async () => {},
  identityStatus: IdentityStatus = "unlocked",
) {
  calls = [];
  status = identityStatus;
  context = {
    url: "https://crisp.example",
    username: "ada",
    deleteAccount: () => {
      calls.push("deleteAccount");
      return deletion();
    },
  };
}

// Roots mounted by the current test, unmounted after it so none stays
// subscribed to the shared i18n instance and re-renders against another
// file's mocked context when a later test changes the locale.
const mounted: { unmount: () => void }[] = [];

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount());
});

async function render(): Promise<HTMLElement> {
  const host = document.createElement("div");
  document.body.replaceChildren(host);
  const root = createRoot(host);
  mounted.push(root);
  await act(async () => {
    root.render(React.createElement(AccountDeletion, { username: "ada" }));
  });
  return host;
}

function button(host: HTMLElement, label: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === label,
  );
  if (!found) throw new Error(`no button labelled ${label}`);
  return found;
}

async function click(target: HTMLButtonElement) {
  await act(async () => {
    target.click();
  });
  await act(async () => {});
}

const held = async () => (await getStore()).bundles.get("rcp1");

/** Holds a recipe published only by the account under test. */
async function holdPublished() {
  await (await getStore()).bundles.put({
    docId: "rcp1",
    kind: "recipe",
    title: "Recipe",
    revision: "rev1",
    bytes: new Uint8Array([1]),
    report: null,
    published: true,
    publishedTo: [{ url: "https://crisp.example", username: "ada" }],
    revisionPublished: true,
    importedAt: 0,
    updatedAt: 0,
  });
}

describe("AccountDeletion", () => {
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });

  test("asks before deleting, and says what stays", async () => {
    signedIn();
    const host = await render();
    await click(button(host, "Delete account"));
    expect(calls).toEqual([]);
    const dialog = host.querySelector("[role=alertdialog]")?.textContent;
    expect(dialog).toContain("Delete ada from https://crisp.example");
    expect(dialog).toContain("Your library on this device");
    await click(button(host, "Cancel"));
    button(host, "Delete account");
  });

  test("deletes after confirming with an unlocked identity", async () => {
    signedIn();
    const host = await render();
    await click(button(host, "Delete account"));
    await click(button(host, "Sign in again and delete"));
    expect(calls).toEqual(["deleteAccount"]);
    expect(host.querySelector("[role=alert]")).toBeNull();
  });

  test("what the account published is no longer held as published", async () => {
    signedIn();
    await holdPublished();
    const host = await render();
    await click(button(host, "Delete account"));
    await click(button(host, "Sign in again and delete"));
    // The IndexedDB write settles after `click`'s flush.
    for (let i = 0; i < 20 && (await held())?.published; i++) {
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 0));
      });
    }
    expect(await held()).toMatchObject({
      published: false,
      publishedTo: [],
      revisionPublished: false,
    });
  });

  test("a locked identity is asked to unlock instead", async () => {
    signedIn(async () => {}, "locked");
    const host = await render();
    await click(button(host, "Delete account"));
    expect(host.textContent).toContain("Unlock your identity");
    expect(() => button(host, "Sign in again and delete")).toThrow();
  });

  test("behind a provider the session at hand is enough", async () => {
    signedIn(async () => {}, "locked");
    context = {
      ...context,
      info: { oidc_sign_in: true } as ServerContextValue["info"],
    };
    const host = await render();
    await click(button(host, "Delete account"));
    await click(button(host, "Delete for good"));
    expect(calls).toEqual(["deleteAccount"]);
  });

  test("says why when the server refuses, and allows a retry", async () => {
    await holdPublished();
    signedIn(async () => {
      const error = new Error("too old");
      error.name = "CrispFailure";
      throw Object.assign(error, {
        code: "reauthentication-required",
        status: 403,
      });
    });
    const host = await render();
    await click(button(host, "Delete account"));
    await click(button(host, "Sign in again and delete"));
    const alert = host.querySelector("[role=alert]")?.textContent;
    expect(alert).toContain("Couldn’t delete the account");
    expect(alert).toContain("newer sign-in");
    expect((await held())?.revisionPublished).toBe(true);
    expect(button(host, "Sign in again and delete").disabled).toBe(false);
  });
});
