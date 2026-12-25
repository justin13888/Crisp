import { afterAll, afterEach, describe, expect, mock, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import type { DeviceView, WaitingDeviceView } from "../../generated/crisp";
import * as servers from "../../lib/servers";

// React DOM decides whether a DOM exists when it is first imported, so the
// DOM is registered before the dynamic imports below.
GlobalRegistrator.register({ url: "http://localhost/" });
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

// `DevicesCard` reaches the server through `useServer().client()`; a fake
// one records its calls and answers from `devices` and `waiting`.
let context: Record<string, unknown> = {};
let calls: string[] = [];
let devices: DeviceView[] = [];
let waiting: WaitingDeviceView | null = null;
let refuse: { status: number } | null = null;

mock.module("../../lib/servers", () => ({
  ...servers,
  useServer: () => context,
}));

const React = await import("react");
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { DevicesCard } = await import("./DevicesCard");

const LAPTOP: DeviceView = {
  id: "ab".repeat(32),
  name: "crisp-mcp on laptop",
  approved_at: 1_700_000_000,
  last_used_at: null,
};

/** Answers `value`, or fails as the engine does when `refuse` is set. */
function answer<T>(call: string, value: T): Promise<T> {
  calls.push(call);
  if (!refuse) return Promise.resolve(value);
  const failure = Object.assign(new Error("refused"), refuse);
  failure.name = "CrispFailure";
  return Promise.reject(failure);
}

const crispServer = {
  devices: () => answer("devices", devices),
  reviewDevice: (code: string) => answer(`review ${code}`, waiting),
  approveDevice: (code: string, id: string) =>
    answer(`approve ${code} ${id}`, LAPTOP),
  removeDevice: (id: string) => answer(`remove ${id}`, undefined),
};

/** Signed in as Ada on a server with a provider, unless overridden. */
function signedIn(overrides: Record<string, unknown> = {}) {
  calls = [];
  devices = [];
  waiting = null;
  refuse = null;
  context = {
    status: "online",
    username: "ada",
    info: { oidc_sign_in: true },
    client: async () => crispServer,
    sessionEnded: async () => {
      calls.push("session ended");
    },
    ...overrides,
  };
}

const mounted: { unmount: () => void }[] = [];

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount());
});

/** Lets pending answers settle and render. */
async function settle() {
  for (let turn = 0; turn < 3; turn++) await act(async () => {});
}

async function render(): Promise<HTMLElement> {
  const host = document.createElement("div");
  document.body.replaceChildren(host);
  const root = createRoot(host);
  mounted.push(root);
  await act(async () => {
    root.render(React.createElement(DevicesCard));
  });
  await settle();
  return host;
}

async function click(host: HTMLElement, name: string) {
  const buttons = [...host.querySelectorAll("button")];
  const button = buttons.find(
    (b) => (b.getAttribute("aria-label") ?? b.textContent) === name,
  );
  if (!button) throw new Error(`no button ${name}`);
  await act(async () => button.click());
  await settle();
}

/** Types `code` as a person does and submits it. */
async function enter(host: HTMLElement, code: string) {
  const input = host.querySelector("input");
  if (!input) throw new Error("no code field");
  const { set } =
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value") ?? {};
  await act(async () => {
    set?.call(input, code);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click(host, "Check code");
}

describe("DevicesCard", () => {
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });

  test("shows nothing and asks nothing where there are no devices", async () => {
    for (const elsewhere of [
      { info: { oidc_sign_in: false } },
      { username: null },
      { status: "offline" },
    ]) {
      signedIn(elsewhere);
      expect((await render()).textContent).toBe("");
      expect(calls).toEqual([]);
    }
  });

  test("lists each device with its name and last use", async () => {
    signedIn();
    const desk = {
      ...LAPTOP,
      id: "cd",
      name: "desk",
      last_used_at: Math.floor(Date.now() / 1000) - 120,
    };
    devices = [desk, LAPTOP];
    const host = await render();
    const items = [...host.querySelectorAll("li")].map((li) => li.textContent);
    expect(items[0]).toContain("desk");
    expect(items[0]).toContain("Last used 2 min ago");
    expect(items[1]).toContain("crisp-mcp on laptop");
    expect(items[1]).toContain("Not used yet");
  });

  test("approves the device it showed, by name and fingerprint", async () => {
    signedIn();
    waiting = { ...LAPTOP, expires_at: 1_700_000_900 };
    const host = await render();
    expect(host.textContent).toContain("No devices approved yet.");
    await enter(host, "bcdf-ghjk");
    const review = host.querySelector("[data-testid=device-review]");
    expect(review?.textContent).toContain(LAPTOP.name);
    expect(review?.textContent).toContain(LAPTOP.id);
    expect(calls).not.toContain(`approve bcdf-ghjk ${LAPTOP.id}`);
    await click(host, "Approve device");
    expect(calls.at(-1)).toBe(`approve bcdf-ghjk ${LAPTOP.id}`);
    expect(host.querySelector("li")?.textContent).toContain(LAPTOP.name);
    expect(host.querySelector("input")?.value).toBe("");
  });

  test("cancelling approves nothing", async () => {
    signedIn();
    waiting = { ...LAPTOP, expires_at: 1_700_000_900 };
    const host = await render();
    await enter(host, "BCDF-GHJK");
    await click(host, "Cancel");
    expect(host.querySelector("[data-testid=device-review]")).toBeNull();
    expect(calls).toEqual(["devices", "review BCDF-GHJK"]);
  });

  test("explains a code no device waits with, and any other failure", async () => {
    signedIn();
    const host = await render();
    refuse = { status: 404 };
    await enter(host, "XXXX-XXXX");
    const alert = () => host.querySelector("[role=alert]")?.textContent;
    expect(alert()).toContain("No device is waiting with that code");
    refuse = { status: 429 };
    await enter(host, "XXXX-XXXX");
    expect(alert()).toContain("refused");
  });

  test("removes a device, and keeps it listed when that fails", async () => {
    signedIn();
    devices = [LAPTOP];
    const host = await render();
    refuse = { status: 503 };
    await click(host, `Remove ${LAPTOP.name}`);
    expect(host.querySelector("[role=alert]")?.textContent).toContain(
      "It can still sign in",
    );
    expect(host.querySelectorAll("li")).toHaveLength(1);
    refuse = null;
    await click(host, `Remove ${LAPTOP.name}`);
    expect(calls.at(-1)).toBe(`remove ${LAPTOP.id}`);
    expect(host.querySelectorAll("li")).toHaveLength(0);
  });

  test("a device already removed elsewhere is removed here too", async () => {
    signedIn();
    devices = [LAPTOP];
    const host = await render();
    refuse = { status: 404 };
    await click(host, `Remove ${LAPTOP.name}`);
    expect(host.querySelectorAll("li")).toHaveLength(0);
    expect(host.querySelector("[role=alert]")).toBeNull();
  });

  test("forgets a session the server ended, and reports other failures", async () => {
    signedIn();
    refuse = { status: 401 };
    await render();
    expect(calls).toEqual(["devices", "session ended"]);
    signedIn();
    refuse = { status: 503 };
    const host = await render();
    expect(host.querySelector("[role=alert]")?.textContent).toContain(
      "Couldn’t read your devices (refused)",
    );
  });
});
