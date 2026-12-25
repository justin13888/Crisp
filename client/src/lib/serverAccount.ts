/**
 * What a signed-in account does with the server: signing in with the key
 * file, removing what it published, ending its sessions, and deleting itself.
 * The protocol is crisp-wasm's; this module only orders the calls and
 * words the refusals for the cook.
 */

import { i18n } from "../i18n";
import { errorMessage, isCrispFailure, type Session } from "./crisp";
import { createLogger } from "./log";

const log = createLogger("server.account");

/** The failure `code` of an unpublish of another account's revisions. */
export const FORBIDDEN = "forbidden";
/** The failure `code` of an account deletion with a session too old. */
export const REAUTHENTICATION_REQUIRED = "reauthentication-required";

/** The server calls a key-file sign-in needs. */
export interface LoginServer {
  challenge(username: string): Promise<{ nonce: string; audience: string }>;
  login(nonce: string, signature: Uint8Array): Promise<Session>;
}

/** The key that answers a login challenge. */
export interface LoginSigner {
  signLogin(audience: string, nonce: string): Uint8Array;
}

/** Signs `username` in by answering a fresh challenge with `signer`. */
export async function logIn(
  server: LoginServer,
  signer: LoginSigner,
  username: string,
): Promise<Session> {
  const challenge = await server.challenge(username);
  const signature = signer.signLogin(challenge.audience, challenge.nonce);
  return server.login(challenge.nonce, signature);
}

/** The server calls a first key-file sign-in needs. */
export interface RegistrationServer extends LoginServer {
  register(profile: Uint8Array): Promise<string>;
}

/** Registers `profile`, unless its key already has an account, and signs in. */
export async function registerAndLogIn(
  server: RegistrationServer,
  signer: LoginSigner,
  profile: Uint8Array,
  username: string,
): Promise<Session> {
  try {
    await server.register(profile);
  } catch (cause: unknown) {
    // 409: this key or name is already registered — signing in decides.
    if (!(isCrispFailure(cause) && cause.status === 409)) throw cause;
  }
  return logIn(server, signer, username);
}

/** The server calls deleting an account needs. */
export interface DeletionServer extends LoginServer {
  setToken(token?: string | null): void;
  deleteAccount(): Promise<void>;
  logout(): Promise<void>;
}

/**
 * Deletes `username`'s account with a session made for the purpose: the
 * server accepts only a recent sign-in, so the key file signs in again
 * first and the deletion uses that new session. When the deletion fails,
 * that session is logged out before the failure is rethrown, so no session
 * this device never saved stays live on the server.
 */
export async function deleteAccountFreshly(
  server: DeletionServer,
  signer: LoginSigner,
  username: string,
): Promise<void> {
  const session = await logIn(server, signer, username);
  server.setToken(session.token);
  try {
    await server.deleteAccount();
  } catch (cause: unknown) {
    log.warn("delete-account.failed", { error: errorMessage(cause) });
    try {
      await server.logout();
      log.info("delete-account.session-ended");
    } catch (logoutCause: unknown) {
      log.warn("delete-account.logout-failed", {
        error: errorMessage(logoutCause),
      });
    }
    throw cause;
  }
}

/** The failure `code` of a publish past the account's storage quota. */
export const QUOTA_EXCEEDED = "quota-exceeded";
/** The failure `code` of a publish past the server's total storage. */
export const STORAGE_FULL = "storage-full";

/**
 * Why a publish failed, for the cook: a storage refusal says what to do
 * about it; anything else is the server's own message.
 */
export function publishFailureMessage(cause: unknown): string {
  if (isCrispFailure(cause)) {
    if (cause.code === QUOTA_EXCEEDED) {
      return i18n.t("settings:publish.quotaExceeded");
    }
    if (cause.code === STORAGE_FULL) {
      return i18n.t("settings:publish.storageFull");
    }
  }
  return errorMessage(cause);
}

/**
 * Ends every session of the account, then clears this device's session.
 * Any failure keeps the local session so the cook can retry — except a 401:
 * the server has already ended this device's session (typically another
 * device's logout-all), so retrying can never succeed and the stale local
 * session is cleared instead.
 */
export async function endSessionsEverywhere(
  logoutAll: () => Promise<void>,
  clearLocal: () => Promise<void>,
): Promise<void> {
  try {
    await logoutAll();
  } catch (cause: unknown) {
    if (!(isCrispFailure(cause) && cause.status === 401)) throw cause;
    log.warn("logout-all.session-already-ended", {
      error: errorMessage(cause),
    });
  }
  await clearLocal();
}

/** Why an unpublish failed, for the cook. */
export function unpublishFailureMessage(cause: unknown): string {
  if (isCrispFailure(cause)) {
    if (cause.code === FORBIDDEN) {
      return i18n.t("recipe:unpublish.forbidden");
    }
    if (cause.status === 404) {
      return i18n.t("recipe:unpublish.notFound");
    }
  }
  return errorMessage(cause);
}

/**
 * Why an account deletion failed, for the cook. Behind an OpenID Connect
 * provider (`oidc`) the app cannot sign in afresh by itself.
 */
export function deleteAccountFailureMessage(
  cause: unknown,
  oidc = false,
): string {
  if (isCrispFailure(cause) && cause.code === REAUTHENTICATION_REQUIRED) {
    return i18n.t(
      oidc
        ? "settings:account.reauthenticateOidc"
        : "settings:account.reauthenticate",
    );
  }
  return errorMessage(cause);
}
