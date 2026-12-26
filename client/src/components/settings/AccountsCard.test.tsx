import { afterAll, afterEach, describe, expect, mock, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import type { AccountView, SuspensionOutcome } from "../../generated/crisp";
import * as servers from "../../lib/servers";

GlobalRegistrator.register({ url: "http://localhost/" });
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

// `AccountsCard` reaches the server through `useServer().client()`; a fake
// one records its calls and answers from `accounts` and `outcome`.
let context: Record<string, unknown> = {};
let calls: string[] = [];
let accounts: AccountView[] = [];
let outcome: SuspensionOutcome = { sessions_ended: 0, taken_down: [] };
let refuse: { status: number } | null = null;
let unreadable = false;

mock.module("../../lib/servers", () => ({
  ...servers,
  useServer: () => context,
}));

const React = await import("react");
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { AccountsCard } = await import("./AccountsCard");

/** An account named `username`, never seen and not suspended. */
function account(
  username: string,
  overrides: Partial<AccountView> = {},
): AccountView {
  return {
    usr_id: `usr1${username}`,
    username,
    last_sign_in_at: null,
    login: null,
    suspension: null,
    ...overrides,
  };
}

/** Fails as the engine does when the server answers `status`. */
function failure(status: number): Error {
  const error = Object.assign(new Error("refused"), { status });
  error.name = "CrispFailure";
  return error;
}

/** Answers `value`, or fails when `refuse` is set. */
function answer<T>(call: string, value: T): Promise<T> {
  calls.push(call);
  return refuse
    ? Promise.reject(failure(refuse.status))
    : Promise.resolve(value);
}

const crispServer = {
  // A list is still read while an action is refused.
  accounts: (limit: number, offset: number) => {
    calls.push(`accounts ${limit} ${offset}`);
    if (unreadable) return Promise.reject(failure(503));
    return Promise.resolve(accounts.slice(offset, offset + limit));
  },
  suspendAccount: (id: string, reason: string, takeDownAll: boolean) =>
    answer(`suspend ${id} ${reason} ${takeDownAll}`, outcome),
  unsuspendAccount: (id: string) => answer(`unsuspend ${id}`, undefined),
};

/** Signed in as the administrator Ada, unless overridden. */
function signedIn(overrides: Record<string, unknown> = {}) {
  calls = [];
  accounts = [account("ada"), account("bob")];
  outcome = { sessions_ended: 0, taken_down: [] };
  refuse = null;
  unreadable = false;
  context = {
    status: "online",
    username: "ada",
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
    root.render(React.createElement(AccountsCard));
  });
  await settle();
  return host;
}

/** The names of the buttons shown, as a screen reader says them. */
function buttons(host: HTMLElement): (string | null)[] {
  return [...host.querySelectorAll("button")].map(
    (b) => b.getAttribute("aria-label") ?? b.textContent,
  );
}

async function click(host: HTMLElement, name: string) {
  const at = buttons(host).indexOf(name);
  const button = host.querySelectorAll("button")[at];
  if (!button) throw new Error(`no button ${name}`);
  await act(async () => button.click());
  await settle();
}

const text = (host: HTMLElement, selector: string) =>
  host.querySelector(selector)?.textContent ?? null;

const rows = (host: HTMLElement) =>
  [...host.querySelectorAll("[data-testid=account]")].map((r) => r.textContent);

describe("AccountsCard", () => {
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });

  test("asks nothing while signed out or offline", async () => {
    for (const elsewhere of [{ username: null }, { status: "offline" }]) {
      signedIn(elsewhere);
      expect((await render()).textContent).toBe("");
      expect(calls).toEqual([]);
    }
  });

  test("shows nothing to a session the server refuses the list", async () => {
    for (const status of [403, 503, 401]) {
      signedIn({
        client: async () => ({
          accounts: () => Promise.reject(failure(status)),
        }),
      });
      expect((await render()).textContent).toBe("");
      expect(calls).toEqual(status === 401 ? ["session ended"] : []);
    }
  });

  test("lists each account, its last sign-in, and its suspension", async () => {
    signedIn();
    const now = Math.floor(Date.now() / 1000);
    accounts = [
      account("ada", { last_sign_in_at: now - 120 }),
      account("bob"),
      account("eve", { suspension: { reason: "spam", since: now - 7200 } }),
    ];
    const host = await render();
    const [ada, bob, eve] = rows(host);
    expect(ada).toContain("usr1ada");
    expect(ada).toContain("Last sign-in: 2 min ago");
    expect(bob).toContain("Last sign-in: unknown");
    expect(bob).not.toContain("Suspended");
    expect(eve).toContain("Suspended (Spam): 2 h ago");
    // An administrator cannot lock themselves out.
    expect(ada).toContain("You");
    expect(buttons(host)).toEqual(["Suspend bob", "Unsuspend eve"]);
  });

  test("shows the accounts of one login together", async () => {
    signedIn();
    const login = { issuer: "https://id.example", subject: "42" };
    const other = { issuer: "https://old.example", subject: "42" };
    accounts = [
      account("ann", { login }),
      account("zoe", { login }),
      account("bob", { login: other }),
      account("eve"),
    ];
    const host = await render();
    const items = [...host.querySelectorAll("li")].map((li) => li.textContent);
    expect(items).toHaveLength(3);
    expect(items[0]).toContain("Provider user 42.");
    expect(items[0]).toContain("2 accounts share this login: suspend each");
    expect(items[0]).toContain("zoe");
    expect(items[1]).toContain("Provider user 42.");
    expect(items[1]).not.toContain("share");
    expect(items[2]).not.toContain("Provider user");
  });

  test("suspends with a reason and says how many sessions ended", async () => {
    signedIn();
    outcome = { sessions_ended: 2, taken_down: ["rcp1x"] };
    const host = await render();
    await click(host, "Suspend bob");
    expect(text(host, "form")).toContain("Suspend bob?");
    expect(calls).toEqual(["accounts 200 0"]);

    const select = host.querySelector("select");
    const { set } =
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value") ??
      {};
    await act(async () => {
      set?.call(select, "harassment");
      select?.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await act(async () => host.querySelector("input")?.click());
    await click(host, "Suspend account");
    expect(calls.at(-1)).toBe("suspend usr1bob harassment true");
    expect(text(host, "[role=status]")).toBe(
      "bob is suspended. 2 sessions ended. 1 document taken down.",
    );
    expect(rows(host)[1]).toContain("Suspended (Harassment): just now");
    // Told beside the account itself.
    expect(rows(host)[1]).toContain("2 sessions ended.");
    expect(host.querySelector("form")).toBeNull();
  });

  test("keeps recipes up unless asked, and unsuspends", async () => {
    signedIn();
    outcome = { sessions_ended: 1, taken_down: [] };
    const host = await render();
    await click(host, "Suspend bob");
    await click(host, "Suspend account");
    expect(calls.at(-1)).toBe("suspend usr1bob other false");
    expect(text(host, "[role=status]")).toBe(
      "bob is suspended. 1 session ended.",
    );
    await click(host, "Unsuspend bob");
    expect(calls.at(-1)).toBe("unsuspend usr1bob");
    expect(text(host, "[role=status]")).toBe("bob can sign in again.");
    expect(rows(host)[1]).not.toContain("Suspended");
    expect(host.querySelector("form")).toBeNull();
  });

  test("cancelling suspends nobody", async () => {
    signedIn();
    const host = await render();
    await click(host, "Suspend bob");
    await click(host, "Cancel");
    expect(host.querySelector("form")).toBeNull();
    expect(calls).toEqual(["accounts 200 0"]);
  });

  test("a failure is told and changes nothing", async () => {
    signedIn();
    const host = await render();
    await click(host, "Suspend bob");
    refuse = { status: 503 };
    await click(host, "Suspend account");
    expect(text(host, "[role=alert]")).toContain("refused");
    expect(rows(host)[1]).not.toContain("Suspended (");
    expect(calls).toHaveLength(2);
    refuse = { status: 401 };
    await click(host, "Suspend account");
    expect(calls.at(-1)).toBe("session ended");
  });

  test("reads the list again when the account changed elsewhere", async () => {
    signedIn();
    const host = await render();
    await click(host, "Suspend bob");
    refuse = { status: 409 };
    const suspension = { reason: "spam", since: 1 } as const;
    accounts = [account("ada"), account("bob", { suspension })];
    await click(host, "Suspend account");
    expect(text(host, "[role=alert]")).toContain("refused");
    expect(rows(host)[1]).toContain("Suspended (Spam)");
  });

  test("tells a failure whose account the list no longer shows", async () => {
    const page = Array.from({ length: 200 }, (_, n) => account(`cook${n}`));
    for (const [status, now] of [
      [404, [account("ada")]], // Deleted.
      [409, [...page, account("bob")]], // Past the first page.
    ] as const) {
      signedIn();
      const host = await render();
      await click(host, "Suspend bob");
      refuse = { status };
      accounts = [...now];
      await click(host, "Suspend account");
      expect(rows(host).join()).not.toContain("bob");
      expect(host.querySelectorAll("[role=alert]")).toHaveLength(1);
      expect(text(host, "[role=alert]")).toContain("refused");
    }
  });

  test("says when the next page may go on with the last login", async () => {
    signedIn();
    const further = "Further accounts may share this login";
    const login = { issuer: "https://id.example", subject: "42" };
    accounts = [
      account("ann", { login: { ...login, subject: "7" } }),
      ...Array.from({ length: 198 }, (_, n) => account(`cook${n}`)),
      account("yan", { login }),
      account("zoe", { login }),
    ];
    const host = await render();
    const logins = () =>
      [...host.querySelectorAll("li")]
        .map((li) => li.textContent ?? "")
        .filter((item) => item.includes("Provider user"));
    expect(logins()[0]).not.toContain(further);
    expect(logins()[1]).toContain(further);
    expect(logins()[1]).not.toContain("suspend each one");
    await click(host, "Show more accounts");
    expect(logins()[1]).toContain("2 accounts share this login");
    expect(host.textContent).not.toContain(further);
  });

  test("reads further pages on request, each account once", async () => {
    signedIn();
    accounts = Array.from({ length: 201 }, (_, n) => account(`cook${n}`));
    const host = await render();
    expect(rows(host)).toHaveLength(200);
    unreadable = true;
    await click(host, "Show more accounts");
    expect(text(host, "[role=alert]")).toContain("refused");
    expect(rows(host)).toHaveLength(200);
    unreadable = false;
    // A new account moves the last one shown to the next page.
    accounts = [account("aaa"), ...accounts];
    await click(host, "Show more accounts");
    expect(calls.at(-1)).toBe("accounts 200 200");
    expect(rows(host)).toHaveLength(201);
    expect(buttons(host)).not.toContain("Show more accounts");
  });
});
