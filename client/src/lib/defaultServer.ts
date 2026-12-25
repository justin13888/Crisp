/** Which server the app talks to before and after the cook picks one. */

/** The local setting naming the server the cook chose. */
export const ACTIVE_KEY = "crisp.activeServer";

/** Where `cargo run -p crisp-server` listens during development. */
const DEVELOPMENT_SERVER_URL = "http://localhost:8080";

/**
 * The server to start with: the one the cook chose, if any. Otherwise a
 * production build uses the origin serving the page, and a development
 * build the server on this machine.
 */
export function initialServerUrl(
  settings: Pick<Storage, "getItem">,
  production: boolean,
  origin: string,
): string {
  return (
    settings.getItem(ACTIVE_KEY) ??
    (production ? origin : DEVELOPMENT_SERVER_URL)
  );
}
