/**
 * Signing in to a server that also asks for a login at its OpenID Connect
 * provider. The browser leaves for the provider and comes back to Settings
 * with a one-time code in the URL fragment, so what the sign-in needs in
 * between is kept in this tab's session storage. The protocol is
 * crisp-wasm's; this module only carries it across the round trip.
 */

import { i18n } from "../i18n";
import { errorMessage, isCrispFailure, type Session } from "./crisp";
import { isRecord } from "./isRecord";
import { createLogger } from "./log";
import type { LoginSigner } from "./serverAccount";

const log = createLogger("server.oidc");

/** The session-storage entry of the sign-in under way. */
const PENDING_KEY = "crisp.oidcSignIn";
/** The page the provider's login returns to. */
export const RETURN_PATH = "/settings";

/** The failure `code` of a sign-in whose provider login is no longer good. */
const OIDC_REQUIRED = "oidc-required";
/** The failure `code` of a key that belongs to another provider user. */
const FORBIDDEN = "forbidden";

/** A sign-in that left for the provider, and what it came back with. */
export interface PendingSignIn {
  /** The server signed in to. */
  url: string;
  /** The username to register or sign in as. */
  username: string;
  /** The secret that makes the one-time code redeemable here only. */
  verifier: string;
  /** The one-time code, once back. */
  code?: string;
  /** Why there is no code, once back. */
  error?: string;
}

/** The storage the round trip needs. */
export type PendingStorage = Pick<
  Storage,
  "getItem" | "setItem" | "removeItem"
>;

function isPending(value: unknown): value is PendingSignIn {
  if (!isRecord(value)) return false;
  const { url, username, verifier, code, error } = value;
  return (
    [url, username, verifier].every((text) => typeof text === "string") &&
    [code, error].every((text) => ["string", "undefined"].includes(typeof text))
  );
}

/** The sign-in under way in this tab, if any. */
export function pendingSignIn(storage: PendingStorage): PendingSignIn | null {
  const text = storage.getItem(PENDING_KEY);
  if (text === null) return null;
  try {
    const value: unknown = JSON.parse(text);
    if (isPending(value)) return value;
  } catch (cause: unknown) {
    log.warn("pending.unreadable", { error: errorMessage(cause) });
  }
  return null;
}

/** Forgets the sign-in under way. */
export function forgetSignIn(storage: PendingStorage): void {
  storage.removeItem(PENDING_KEY);
}

/** The server call that begins a login. */
export interface StartServer {
  oidcStart(
    returnTo: string,
  ): Promise<{ authorization_url: string; verifier: string }>;
}

/**
 * Begins signing in to `url` as `username`, for a page on `origin`; resolves
 * to the provider page to open.
 */
export async function beginSignIn(
  server: StartServer,
  storage: PendingStorage,
  origin: string,
  url: string,
  username: string,
): Promise<string> {
  const login = await server.oidcStart(`${origin}${RETURN_PATH}`);
  const pending: PendingSignIn = { url, username, verifier: login.verifier };
  storage.setItem(PENDING_KEY, JSON.stringify(pending));
  log.info("started", { url });
  return login.authorization_url;
}

/**
 * Moves what the provider's login brought back from the address bar into the
 * sign-in under way, and returns that sign-in once it is back. The fragment
 * is removed either way, so the code stays in no history entry. Without a
 * sign-in begun in this tab there is nothing it could redeem.
 */
export function returnedSignIn(
  storage: PendingStorage,
  location: Pick<Location, "hash" | "pathname" | "search">,
  history: Pick<History, "state" | "replaceState">,
): PendingSignIn | null {
  const fragment = new URLSearchParams(location.hash.slice(1));
  const code = fragment.get("oidc_code");
  const error = fragment.get("oidc_error");
  if (code !== null || error !== null) {
    history.replaceState(
      history.state,
      "",
      `${location.pathname}${location.search}`,
    );
    const pending = pendingSignIn(storage);
    log.info("returned", { pending: pending !== null, error: error ?? "" });
    if (pending) {
      const back = code !== null ? { code } : { error: error ?? "failed" };
      const { url, username, verifier } = pending;
      const next: PendingSignIn = { url, username, verifier, ...back };
      storage.setItem(PENDING_KEY, JSON.stringify(next));
    }
  }
  const pending = pendingSignIn(storage);
  return pending?.code || pending?.error ? pending : null;
}

/** The server calls that redeem a one-time code. */
export interface RedeemServer {
  challenge(username: string): Promise<{ nonce: string; audience: string }>;
  oidcRegister(
    profile: Uint8Array,
    code: string,
    verifier: string,
  ): Promise<string>;
  oidcLogin(
    nonce: string,
    signature: Uint8Array,
    code: string,
    verifier: string,
  ): Promise<Session>;
}

/**
 * Redeems a returned sign-in with the unlocked key: registers `profile`,
 * unless the key already has an account, and signs in.
 */
export async function redeemSignIn(
  server: RedeemServer,
  signer: LoginSigner,
  profile: Uint8Array,
  { username, verifier, code }: PendingSignIn,
): Promise<Session> {
  if (!code) throw new Error(i18n.t("settings:server.oidc.expired"));
  try {
    await server.oidcRegister(profile, code, verifier);
  } catch (cause: unknown) {
    // 409: this key or name is already registered — signing in decides.
    if (!(isCrispFailure(cause) && cause.status === 409)) throw cause;
  }
  const { nonce, audience } = await server.challenge(username);
  const signature = signer.signLogin(audience, nonce);
  return server.oidcLogin(nonce, signature, code, verifier);
}

/** Why the provider's login came back without a code, for the cook. */
export function returnFailureMessage(error: string): string {
  switch (error) {
    case "denied":
      return i18n.t("settings:server.oidc.denied");
    case "unavailable":
      return i18n.t("settings:server.oidc.unavailable");
    default:
      return i18n.t("settings:server.oidc.failed");
  }
}

/** Why a sign-in failed, for the cook. */
export function signInFailureMessage(cause: unknown): string {
  if (isCrispFailure(cause)) {
    if (cause.code === OIDC_REQUIRED) {
      return i18n.t("settings:server.oidc.expired");
    }
    if (cause.code === FORBIDDEN) {
      return i18n.t("settings:server.oidc.otherUser");
    }
  }
  return errorMessage(cause);
}
