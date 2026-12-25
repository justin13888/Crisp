import { describe, expect, test } from "bun:test";
import {
  beginSignIn,
  forgetSignIn,
  type PendingSignIn,
  type PendingStorage,
  pendingSignIn,
  type RedeemServer,
  redeemSignIn,
  returnedSignIn,
  returnFailureMessage,
  signInFailureMessage,
} from "./oidcSignIn";

const URL = "https://crisp.example";

/** Session storage in memory. */
function memory(): PendingStorage & { entries: Map<string, string> } {
  const entries = new Map<string, string>();
  return {
    entries,
    getItem: (key) => entries.get(key) ?? null,
    setItem: (key, value) => {
      entries.set(key, value);
    },
    removeItem: (key) => {
      entries.delete(key);
    },
  };
}

/** A failure as crisp-wasm throws it for a server problem. */
function serverFailure(message: string, code?: string, status = 403): Error {
  const error = new Error(message);
  error.name = "CrispFailure";
  return Object.assign(error, { code, status });
}

/** The address bar at `hash`, and what replaced it. */
function browserAt(hash: string) {
  const replaced: unknown[] = [];
  return {
    location: { hash, pathname: "/settings", search: "?x=1" },
    history: {
      state: { idx: 3 },
      replaceState: (state: unknown, _title: string, url?: unknown) => {
        replaced.push([state, url]);
      },
    },
    replaced,
  };
}

/** Starts a sign-in as `ada`; the storage it is kept in. */
async function started() {
  const storage = memory();
  const returnTo: string[] = [];
  const server = {
    oidcStart: async (page: string) => {
      returnTo.push(page);
      return { authorization_url: "https://id.example/go", verifier: "v" };
    },
  };
  const page = await beginSignIn(
    server,
    storage,
    "https://app.example",
    URL,
    "ada",
  );
  return { storage, page, returnTo };
}

describe("the round trip", () => {
  test("starting keeps what the return needs and names the page to open", async () => {
    const { storage, page, returnTo } = await started();
    expect(page).toBe("https://id.example/go");
    expect(returnTo).toEqual(["https://app.example/settings"]);
    expect(pendingSignIn(storage)).toEqual({
      url: URL,
      username: "ada",
      verifier: "v",
    });
    const { location, history, replaced } = browserAt("");
    expect(returnedSignIn(storage, location, history)).toBeNull();
    expect(replaced).toEqual([]);
  });

  test("a returned code leaves the address bar and survives a reload", async () => {
    const { storage } = await started();
    const { location, history, replaced } = browserAt("#oidc_code=c1");
    const back = { url: URL, username: "ada", verifier: "v", code: "c1" };
    expect(returnedSignIn(storage, location, history)).toEqual(back);
    expect(replaced).toEqual([[{ idx: 3 }, "/settings?x=1"]]);
    const later = browserAt("");
    expect(returnedSignIn(storage, later.location, later.history)).toEqual(
      back,
    );
    forgetSignIn(storage);
    expect(returnedSignIn(storage, later.location, later.history)).toBeNull();
  });

  test("a returned error replaces an earlier code", async () => {
    const { storage } = await started();
    const first = browserAt("#oidc_code=c1");
    returnedSignIn(storage, first.location, first.history);
    const { location, history } = browserAt("#oidc_error=denied");
    const back = returnedSignIn(storage, location, history);
    expect(back?.error).toBe("denied");
    expect(back?.code).toBeUndefined();
  });

  test("a code no sign-in here asked for is dropped", () => {
    const storage = memory();
    const { location, history, replaced } = browserAt("#oidc_code=planted");
    expect(returnedSignIn(storage, location, history)).toBeNull();
    expect(replaced).toHaveLength(1);
    expect(storage.entries.size).toBe(0);
  });

  test("another fragment is left alone", async () => {
    const { storage } = await started();
    const { location, history, replaced } = browserAt("#server-title");
    expect(returnedSignIn(storage, location, history)).toBeNull();
    expect(replaced).toEqual([]);
  });

  test("unreadable storage reads as no sign-in", () => {
    const storage = memory();
    for (const text of ["{", "null", "[]", '{"url":1}', '{"url":"u"}']) {
      storage.setItem("crisp.oidcSignIn", text);
      expect(pendingSignIn(storage)).toBeNull();
    }
  });
});

describe("redeemSignIn", () => {
  const signer = {
    signLogin: (audience: string, nonce: string) =>
      new Uint8Array([audience.length, nonce.length]),
  };
  const pending: PendingSignIn = {
    url: URL,
    username: "ada",
    verifier: "v",
    code: "c",
  };

  /** Redeems against a server whose registration behaves as given. */
  function redeem(register: () => Promise<string>, from = pending) {
    const calls: string[] = [];
    const server: RedeemServer = {
      oidcRegister: (profile, code, verifier) => {
        calls.push(`register:${profile.join()}:${code}:${verifier}`);
        return register();
      },
      challenge: async (username) => {
        calls.push(`challenge:${username}`);
        return { nonce: "n1", audience: "usr1server" };
      },
      oidcLogin: async (nonce, signature, code, verifier) => {
        calls.push(`login:${nonce}:${signature.join()}:${code}:${verifier}`);
        return { user_id: "usr1ada", token: "fresh", expires_at: 99 };
      },
    };
    const session = redeemSignIn(server, signer, new Uint8Array([7]), from);
    return { session, calls };
  }

  test("registers and signs in with the same code", async () => {
    const { session, calls } = redeem(async () => "usr1ada");
    expect((await session).token).toBe("fresh");
    expect(calls).toEqual([
      "register:7:c:v",
      "challenge:ada",
      "login:n1:10,2:c:v",
    ]);
  });

  test("an account that exists is signed in to", async () => {
    const { session, calls } = redeem(async () => {
      throw serverFailure("taken", "conflict", 409);
    });
    expect((await session).token).toBe("fresh");
    expect(calls).toHaveLength(3);
  });

  test("any other refusal ends the sign-in", async () => {
    const refusal = serverFailure("gone", "oidc-required");
    const { session, calls } = redeem(async () => {
      throw refusal;
    });
    await expect(session).rejects.toBe(refusal);
    expect(calls).toHaveLength(1);
  });

  test("without a code nothing is sent", async () => {
    const { code: _, ...unreturned } = pending;
    const { session, calls } = redeem(async () => "usr1ada", unreturned);
    await expect(session).rejects.toThrow("expired");
    expect(calls).toEqual([]);
  });
});

describe("failure messages", () => {
  test("each way back without a code has its own words", () => {
    const messages = ["denied", "unavailable", "failed"].map(
      returnFailureMessage,
    );
    expect(new Set(messages).size).toBe(3);
    expect(returnFailureMessage("<script>")).toBe(
      returnFailureMessage("failed"),
    );
  });

  test("a refused sign-in says what to do", () => {
    expect(signInFailureMessage(serverFailure("x", "oidc-required"))).toContain(
      "expired",
    );
    expect(signInFailureMessage(serverFailure("x", "forbidden"))).toContain(
      "another person",
    );
    expect(signInFailureMessage(serverFailure("bad", "unauthorized"))).toBe(
      "bad",
    );
    expect(signInFailureMessage(new Error("offline"))).toBe("offline");
  });
});
