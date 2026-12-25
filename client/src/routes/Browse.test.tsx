import { afterAll, afterEach, describe, expect, mock, test } from "bun:test";
import "fake-indexeddb/auto";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import type { ServerContextValue } from "../lib/servers";
import * as servers from "../lib/servers";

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

describe("Browse on a server that keeps its recipes to accounts", () => {
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });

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
