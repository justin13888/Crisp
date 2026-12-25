/**
 * The connection to a Crisp server: its pinned endorsement keys, the
 * signed-in session, and publishing. Everything works offline without one;
 * a server only adds publishing, browsing, and endorsement.
 */

import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import type { AccountUsageView } from "../generated/crisp";
import { i18n } from "../i18n";
import {
  type CrispServer,
  errorMessage,
  loadEngine,
  nowSeconds,
  type ServerInfoView,
} from "./crisp";
import { useIdentity } from "./identity";
import { createLogger } from "./log";
import {
  heldRevocations,
  pinAfter,
  pinnedKeys,
  revocationsAfter,
} from "./pins";
import {
  beginSignIn,
  forgetSignIn,
  type PendingSignIn,
  pendingSignIn,
  redeemSignIn,
  returnedSignIn,
} from "./oidcSignIn";
import {
  deleteAccountFreshly,
  endSessionsEverywhere,
  registerAndLogIn,
} from "./serverAccount";
import { getStore, type ServerRecord } from "./store";

const log = createLogger("server");

/** The default server, used until the cook picks another. */
export const DEFAULT_SERVER_URL = "http://localhost:8080";

/** The local setting naming the active server. */
const ACTIVE_KEY = "crisp.activeServer";

export {
  endSessionsEverywhere,
  publishFailureMessage,
  QUOTA_EXCEEDED,
  STORAGE_FULL,
} from "./serverAccount";

/** Where the connection stands. */
export type ServerStatus = "idle" | "connecting" | "online" | "offline";

/** Everything the server context offers. */
export interface ServerContextValue {
  /** The active server's base URL. */
  url: string;
  /** Connection status. */
  status: ServerStatus;
  /** The last server info read, when online. */
  info: ServerInfoView | null;
  /** The last connection problem. */
  error: string | null;
  /**
   * Set when the server's keys changed in a way no pinned key vouched for
   * (spec §8.5), so the cook has to decide whether to trust them.
   */
  keyMismatch: boolean;
  /** The signed-in username, if any. */
  username: string | null;
  /** Switches to (and probes) another server. */
  connect(url: string): Promise<void>;
  /** Re-probes the active server. */
  refresh(): Promise<void>;
  /**
   * Replaces the pin with the server's current keys after a mismatch: the
   * cook's own decision, after checking the new key out of band.
   */
  trustCurrentKeys(): Promise<void>;
  /**
   * Registers (if needed) and signs in with the unlocked identity. On a
   * server that signs in through a provider this leaves for its page, and
   * `returned` is set once the browser is back.
   */
  signIn(username: string): Promise<void>;
  /** The sign-in to this server that came back from its provider. */
  returned: PendingSignIn | null;
  /** Finishes `returned` with the unlocked identity. */
  finishSignIn(): Promise<void>;
  /** Forgets this device's session after the server refused it. */
  sessionEnded(): Promise<void>;
  /** Ends the session. */
  signOut(): Promise<void>;
  /**
   * Ends every session of the account on the server, then this device's.
   * Throws, keeping this device signed in, when the server did not end them.
   */
  signOutEverywhere(): Promise<void>;
  /** Publishes an author-signed file; returns the endorsed bytes. */
  publish(bundle: Uint8Array): Promise<Uint8Array>;
  /** What the signed-in account stores on the server, against its quotas. */
  usage(): Promise<AccountUsageView>;
  /**
   * Removes what the signed-in account published of a document: exactly
   * `revision`, or every revision it published for `null`.
   */
  unpublish(docId: string, revision: string | null): Promise<void>;
  /**
   * Signs in again with the unlocked key file (behind a provider, uses the
   * session at hand), deletes the account and everything it published on
   * the server, then clears this device's session. The local library is
   * untouched.
   */
  deleteAccount(): Promise<void>;
  /** A client for the active server, carrying the session. */
  client(): Promise<CrispServer>;
}

const ServerContext = createContext<ServerContextValue | null>(null);

/** Provides the server connection to the app. */
export function ServerProvider({ children }: { children: ReactNode }) {
  const identity = useIdentity();
  const [url, setUrl] = useState(
    () => localStorage.getItem(ACTIVE_KEY) ?? DEFAULT_SERVER_URL,
  );
  const [record, setRecord] = useState<ServerRecord | null>(null);
  const [status, setStatus] = useState<ServerStatus>("idle");
  const [info, setInfo] = useState<ServerInfoView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [keyMismatch, setKeyMismatch] = useState(false);
  const [returned, setReturned] = useState(() =>
    returnedSignIn(sessionStorage, window.location, window.history),
  );

  const client = useCallback(async () => {
    const engine = await loadEngine();
    const server = new engine.CrispServer(url);
    server.setToken(record?.token ?? null);
    return server;
  }, [url, record]);

  const probe = useCallback(async (target: string) => {
    setStatus("connecting");
    setError(null);
    const store = await getStore();
    const stored = (await store.servers.get(target)) ?? null;
    setRecord(stored);
    try {
      const engine = await loadEngine();
      const server = new engine.CrispServer(target);
      const fresh = await server.info();
      const pinned = pinnedKeys(stored);
      const outcome = engine.updatePin(pinned, fresh);
      const keys = pinAfter(pinned, outcome);
      if (keys === null) {
        log.warn("keys.mismatch", {
          url: target,
          reason: outcome.kind === "rejected" ? outcome.reason : "",
        });
        setKeyMismatch(true);
      } else {
        if (outcome.kind === "updated") {
          log.info("keys.pinned", {
            url: target,
            keys: keys.length,
            firstContact: pinned.length === 0,
          });
        }
        setKeyMismatch(false);
      }
      // Revocations are checked against the pin that stands, so a refused
      // key change still lets the current pinned key withdraw endorsements.
      const held = heldRevocations(stored);
      const revocations = await revocationsAfter(
        target,
        keys ?? pinned,
        held,
        () => server.revocations(),
        engine.acceptRevocations,
      );
      if (keys !== null || revocations.length > held.length) {
        const next: ServerRecord = {
          ...(stored ?? {}),
          url: target,
          platformKeys: keys ?? pinned,
          revocations,
          updatedAt: Date.now(),
        };
        await store.servers.put(next);
        setRecord(next);
      }
      setInfo(fresh);
      setStatus("online");
      log.info("online", { url: target, core: fresh.core_version });
    } catch (cause: unknown) {
      setInfo(null);
      setStatus("offline");
      setError(errorMessage(cause));
      log.info("offline", { url: target, error: errorMessage(cause) });
    }
  }, []);

  useEffect(() => {
    void probe(url);
  }, [probe, url]);

  const connect = useCallback(async (next: string) => {
    const clean = next.trim().replace(/\/+$/, "");
    localStorage.setItem(ACTIVE_KEY, clean);
    setUrl(clean);
  }, []);

  const refresh = useCallback(() => probe(url), [probe, url]);

  const trustCurrentKeys = useCallback(async () => {
    if (!info) return;
    const store = await getStore();
    const next: ServerRecord = {
      ...(record ?? {}),
      url,
      platformKeys: info.platform_keys,
      updatedAt: Date.now(),
    };
    await store.servers.put(next);
    setRecord(next);
    setKeyMismatch(false);
    log.warn("keys.replaced", { url, keys: info.platform_keys.length });
  }, [info, record, url]);

  const saveSession = useCallback(
    async (token: string | undefined, username: string | undefined) => {
      const store = await getStore();
      const base: ServerRecord = record ?? {
        url,
        platformKeys: info?.platform_keys ?? [],
        updatedAt: Date.now(),
      };
      const next: ServerRecord = { ...base, updatedAt: Date.now() };
      if (token && username) {
        next.token = token;
        next.username = username;
      } else {
        delete next.token;
        delete next.username;
      }
      await store.servers.put(next);
      setRecord(next);
    },
    [info, record, url],
  );

  const signIn = useCallback(
    async (username: string) => {
      const { signer, displayName } = identity;
      if (!signer || !displayName) {
        throw new Error(i18n.t("settings:server.unlockFirst"));
      }
      const engine = await loadEngine();
      const server = new engine.CrispServer(url);
      if (info?.oidc_sign_in) {
        setReturned(null);
        const { origin } = window.location;
        window.location.assign(
          await beginSignIn(server, sessionStorage, origin, url, username),
        );
        return;
      }
      const profile = signer.signProfile(username, displayName, nowSeconds());
      const session = await registerAndLogIn(server, signer, profile, username);
      await saveSession(session.token, username);
      log.info("signed-in", { url, userId: session.user_id });
    },
    [identity, info, saveSession, url],
  );

  const finishSignIn = useCallback(async () => {
    const { signer, displayName } = identity;
    const pending = pendingSignIn(sessionStorage);
    if (!signer || !displayName || pending?.url !== url) return;
    // Forgotten first: whatever comes of it, the code is good once.
    forgetSignIn(sessionStorage);
    setReturned(null);
    const engine = await loadEngine();
    const session = await redeemSignIn(
      new engine.CrispServer(url),
      signer,
      signer.signProfile(pending.username, displayName, nowSeconds()),
      pending,
    );
    await saveSession(session.token, pending.username);
    log.info("signed-in", { url, userId: session.user_id, oidc: true });
  }, [identity, saveSession, url]);

  const sessionEnded = useCallback(
    () => saveSession(undefined, undefined),
    [saveSession],
  );

  const signOut = useCallback(async () => {
    try {
      await (await client()).logout();
    } catch (cause: unknown) {
      log.warn("logout.failed", { error: errorMessage(cause) });
    }
    await saveSession(undefined, undefined);
  }, [client, saveSession]);

  const signOutEverywhere = useCallback(async () => {
    const server = await client();
    await endSessionsEverywhere(
      () => server.logoutAll(),
      () => saveSession(undefined, undefined),
    );
    log.info("signed-out-everywhere", { url });
  }, [client, saveSession, url]);

  const publish = useCallback(
    async (bundle: Uint8Array) => (await client()).publish(bundle),
    [client],
  );

  const usage = useCallback(async () => (await client()).usage(), [client]);

  const unpublish = useCallback(
    async (docId: string, revision: string | null) =>
      (await client()).unpublish(docId, revision),
    [client],
  );

  const deleteAccount = useCallback(async () => {
    const signer = identity.signer;
    const username = record?.username;
    if (info?.oidc_sign_in) {
      await (await client()).deleteAccount();
    } else {
      if (!signer || !username) {
        throw new Error(i18n.t("settings:account.unlockToConfirm"));
      }
      const engine = await loadEngine();
      await deleteAccountFreshly(new engine.CrispServer(url), signer, username);
    }
    log.info("account-deleted", { url, username });
    await saveSession(undefined, undefined);
  }, [client, identity.signer, info, record, saveSession, url]);

  const value = useMemo<ServerContextValue>(
    () => ({
      url,
      status,
      info,
      error,
      keyMismatch,
      username: record?.username ?? null,
      connect,
      refresh,
      trustCurrentKeys,
      signIn,
      returned: returned?.url === url ? returned : null,
      finishSignIn,
      sessionEnded,
      signOut,
      signOutEverywhere,
      publish,
      usage,
      unpublish,
      deleteAccount,
      client,
    }),
    [
      url,
      status,
      info,
      error,
      keyMismatch,
      record,
      connect,
      refresh,
      trustCurrentKeys,
      signIn,
      returned,
      finishSignIn,
      sessionEnded,
      signOut,
      signOutEverywhere,
      publish,
      usage,
      unpublish,
      deleteAccount,
      client,
    ],
  );
  return (
    <ServerContext.Provider value={value}>{children}</ServerContext.Provider>
  );
}

/** The server context. */
export function useServer(): ServerContextValue {
  const value = useContext(ServerContext);
  if (!value) throw new Error("useServer needs a <ServerProvider>");
  return value;
}
