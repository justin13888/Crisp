import { describe, expect, test } from "bun:test";
import type { Session } from "./crisp";
import {
  type DeletionServer,
  deleteAccountFailureMessage,
  deleteAccountFreshly,
  FORBIDDEN,
  logIn,
  REAUTHENTICATION_REQUIRED,
  registerAndLogIn,
  unpublishFailureMessage,
} from "./serverAccount";

/** A failure as crisp-wasm throws it for a server problem. */
function serverFailure(message: string, code?: string, status = 403): Error {
  const error = new Error(message);
  error.name = "CrispFailure";
  return Object.assign(error, { code, status });
}

/** A fake server that records every call in order. */
function fakeServer(
  deleteAccount: () => Promise<void> = async () => {},
  logout: () => Promise<void> = async () => {},
) {
  const calls: string[] = [];
  const server: DeletionServer = {
    challenge: async (username) => {
      calls.push(`challenge:${username}`);
      return { nonce: "n1", audience: "usr1server" };
    },
    login: async (nonce, signature): Promise<Session> => {
      calls.push(`login:${nonce}:${signature.join(",")}`);
      return { user_id: "usr1ada", token: "fresh", expires_at: 99 };
    },
    setToken: (token) => {
      calls.push(`token:${token}`);
    },
    deleteAccount: () => {
      calls.push("deleteAccount");
      return deleteAccount();
    },
    logout: () => {
      calls.push("logout");
      return logout();
    },
  };
  return { server, calls };
}

const signer = {
  signLogin: (audience: string, nonce: string) =>
    new Uint8Array([audience.length, nonce.length]),
};

describe("logIn", () => {
  test("answers a fresh challenge with the key file's signature", async () => {
    const { server, calls } = fakeServer();
    const session = await logIn(server, signer, "ada");
    expect(session.token).toBe("fresh");
    expect(calls).toEqual(["challenge:ada", "login:n1:10,2"]);
  });
});

describe("registerAndLogIn", () => {
  const profile = new Uint8Array([7]);

  test("signs in to an account that exists, and stops at any other refusal", async () => {
    for (const [status, signsIn] of [
      [200, true],
      [409, true],
      [403, false],
    ] as const) {
      const { server, calls } = fakeServer();
      const registration = {
        ...server,
        register: async () => {
          if (status !== 200) throw serverFailure("no", undefined, status);
          return "usr1ada";
        },
      };
      const done = registerAndLogIn(registration, signer, profile, "ada");
      if (signsIn) expect((await done).token).toBe("fresh");
      else await expect(done).rejects.toThrow("no");
      expect(calls.length > 0).toBe(signsIn);
    }
  });
});

describe("deleteAccountFreshly", () => {
  test("signs in again and deletes with the new session", async () => {
    const { server, calls } = fakeServer();
    await deleteAccountFreshly(server, signer, "ada");
    expect(calls).toEqual([
      "challenge:ada",
      "login:n1:10,2",
      "token:fresh",
      "deleteAccount",
    ]);
  });

  test("a refused deletion logs the new session out and rejects with the server's failure", async () => {
    const refusal = serverFailure("too old", REAUTHENTICATION_REQUIRED);
    const { server, calls } = fakeServer(async () => {
      throw refusal;
    });
    await expect(deleteAccountFreshly(server, signer, "ada")).rejects.toBe(
      refusal,
    );
    expect(calls).toEqual([
      "challenge:ada",
      "login:n1:10,2",
      "token:fresh",
      "deleteAccount",
      "logout",
    ]);
  });

  test("a failed logout after a refused deletion still rejects with the deletion's failure", async () => {
    const refusal = serverFailure("unavailable", "service-unavailable", 503);
    const { server, calls } = fakeServer(
      async () => {
        throw refusal;
      },
      async () => {
        throw new Error("offline");
      },
    );
    await expect(deleteAccountFreshly(server, signer, "ada")).rejects.toBe(
      refusal,
    );
    expect(calls.at(-1)).toBe("logout");
  });
});

describe("failure messages", () => {
  test("an unpublish of another account's revisions names the publisher", () => {
    expect(unpublishFailureMessage(serverFailure("x", FORBIDDEN))).toContain(
      "another account published",
    );
  });

  test("an unpublish of what is gone says so", () => {
    const missing = serverFailure("no bundle", "not-found", 404);
    expect(unpublishFailureMessage(missing)).toBe(
      "the server no longer has it.",
    );
  });

  test("a stale-session refusal asks for a retry", () => {
    const stale = serverFailure("too old", REAUTHENTICATION_REQUIRED);
    expect(deleteAccountFailureMessage(stale)).toContain("newer sign-in");
    expect(deleteAccountFailureMessage(stale, true)).toContain("Sign out");
  });

  test("anything else is the failure's own message", () => {
    const down = serverFailure("unavailable", "service-unavailable", 503);
    expect(unpublishFailureMessage(down)).toBe("unavailable");
    expect(deleteAccountFailureMessage(new Error("offline"))).toBe("offline");
  });
});
