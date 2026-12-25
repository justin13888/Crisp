import { expect, type Page, test } from "@playwright/test";
import { generateIdentity, putRecord, waitForDatabase } from "./helpers";

// Signing in through a server's OpenID Connect provider with the real engine
// and a real round trip through another site. The server and the provider
// are faked at the network, since none runs in CI.

const PASSPHRASE = "correct horse battery staple";
const SERVER = "https://crisp.example.test";
const PROVIDER = "https://id.example.test";

const SERVER_INFO = {
  api_versions: ["v1"],
  core_version: "0.1.0",
  format_version: { current: 1, min_supported: 1, max_supported: 1 },
  platform_keys: [
    {
      usr_id: "usr1platform",
      ed25519: "11".repeat(32),
      ml_dsa_65: "22".repeat(1952),
    },
  ],
  key_set_signatures: [],
  oidc_sign_in: true,
  reads_need_account: true,
};

/** The key fingerprint of the agent device waiting for approval. */
const FINGERPRINT = "ab".repeat(32);

/** Where the server lists agent devices, and removes one by fingerprint. */
const DEVICES = "/auth/devices";

/** What a request carried that these tests care about. */
interface Seen {
  method: string;
  path: string;
  authorization: string | undefined;
  body: Record<string, unknown>;
}

/** Serves the API; `/recipes` answers only the token `session`. */
async function fakeServer(page: Page): Promise<Seen[]> {
  const seen: Seen[] = [];
  const cors = {
    "access-control-allow-origin": "*",
    "access-control-allow-headers": "*, authorization",
    "access-control-allow-methods": "*",
  };
  await page.route(`${SERVER}/**`, async (route) => {
    const request = route.request();
    if (request.method() === "OPTIONS") {
      await route.fulfill({ status: 204, headers: cors });
      return;
    }
    const path = new URL(request.url()).pathname.replace("/api/v1", "");
    const authorization = request.headers()["authorization"];
    const body: unknown = request.postDataJSON() ?? {};
    seen.push({
      method: request.method(),
      path,
      authorization,
      body: body as Record<string, unknown>,
    });
    if (request.method() === "DELETE" && path === `${DEVICES}/${FINGERPRINT}`) {
      await route.fulfill({ status: 204, headers: cors });
      return;
    }
    const answers: Record<string, unknown> = {
      "/server-info": SERVER_INFO,
      "/auth/oidc/start": {
        authorization_url: `${PROVIDER}/authorize?state=s1`,
        verifier: "verifier-1",
      },
      "/auth/oidc/register": { usr_id: "usr1cook" },
      "/auth/challenge": { nonce: "abcd", audience: "usr1platform" },
      "/auth/oidc/login": {
        usr_id: "usr1cook",
        token: "session",
        expires_at: 4_000_000_000,
      },
      "/recipes": { recipes: [], limit: 24, offset: 0 },
      [DEVICES]: { devices: [] },
      "/auth/devices/review": {
        id: FINGERPRINT,
        name: "crisp-mcp on laptop",
        expires_at: 4_000_000_000,
      },
      "/auth/devices/approve": {
        id: FINGERPRINT,
        name: "crisp-mcp on laptop",
        approved_at: 1_700_000_000,
        last_used_at: null,
      },
    };
    const refused = path === "/recipes" && authorization !== "Bearer session";
    const answer = refused ? undefined : answers[path];
    await route.fulfill({
      status: refused ? 401 : answer ? 200 : 404,
      headers: cors,
      json: answer ?? { type: "about:blank", status: refused ? 401 : 404 },
    });
  });
  return seen;
}

/** Opens the app with a locked identity, connected to the fake server. */
async function open(page: Page) {
  await page.goto("/");
  await waitForDatabase(page);
  const { wrappedKey, userId } = await generateIdentity(page, PASSPHRASE);
  await putRecord(page, "keys", {
    id: "primary",
    wrappedKey,
    userId,
    displayName: "Private Cook",
    updatedAt: Date.now(),
  });
  await page.evaluate(
    (url) => localStorage.setItem("crisp.activeServer", url),
    SERVER,
  );
}

/** Unlocks the identity from the server card. */
async function unlock(page: Page) {
  const card = page.getByRole("region", { name: "Server" });
  await card.getByLabel("Passphrase", { exact: true }).fill(PASSPHRASE);
  await card.getByRole("button", { name: "Unlock" }).click();
}

test("signs in through the provider and then browses", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(90_000);
  const seen = await fakeServer(page);
  await page.route(`${PROVIDER}/**`, (route) =>
    route.fulfill({
      contentType: "text/html",
      body: `<a href="${baseURL}/settings#oidc_code=code-1">Approve</a>`,
    }),
  );
  await open(page);

  await page.goto("/browse");
  const prompt = page.getByTestId("browse-sign-in");
  await expect(prompt).toContainText(SERVER);
  await prompt.getByRole("link", { name: "Sign in" }).click();

  const card = page.getByRole("region", { name: "Server" });
  await unlock(page);
  await expect(card).toContainText("its own sign-in page", {
    timeout: 30_000,
  });
  await card.getByLabel("Username").fill("cook");
  await card.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.getByRole("link", { name: "Approve" }).click();

  // Back, with the key locked again and the code out of the address bar.
  await expect(card).toContainText("unlock your identity to finish");
  await expect(page).toHaveURL(/\/settings$/);
  await unlock(page);
  await expect(card).toContainText("Signed in as cook", { timeout: 30_000 });

  const start = seen.find((s) => s.path === "/auth/oidc/start");
  expect(start?.body).toEqual({ return_to: `${baseURL}/settings` });
  const redeemed = seen.filter((s) => /oidc\/(register|login)$/.test(s.path));
  expect(redeemed).toHaveLength(2);
  for (const { body } of redeemed) {
    expect(body).toMatchObject({ code: "code-1", verifier: "verifier-1" });
  }

  // An agent's device is approved by the code it shows.
  const devices = page.getByRole("region", { name: "Devices" });
  await expect(devices).toContainText("No devices approved yet.");
  await devices.getByLabel("Code shown by the device").fill("bcdf ghjk");
  await devices.getByRole("button", { name: "Check code" }).click();
  await expect(devices).toContainText(FINGERPRINT);
  await devices.getByRole("button", { name: "Approve device" }).click();
  await expect(devices.getByRole("listitem")).toContainText("Not used yet");
  const approval = seen.find((s) => s.path === "/auth/devices/approve");
  expect(approval).toMatchObject({
    authorization: "Bearer session",
    body: { code: "bcdf ghjk", id: FINGERPRINT },
  });

  // And removed by its fingerprint.
  await devices
    .getByRole("button", { name: "Remove crisp-mcp on laptop" })
    .click();
  await expect(devices).toContainText("No devices approved yet.");
  expect(seen.filter((s) => s.method === "DELETE")).toMatchObject([
    { path: `${DEVICES}/${FINGERPRINT}`, authorization: "Bearer session" },
  ]);

  await page.goto("/browse");
  await expect(page.getByText("Nothing has been published")).toBeVisible();
  expect(seen.filter((s) => s.path === "/recipes")).not.toEqual([]);
  expect(seen.at(-1)?.authorization).toBe("Bearer session");
});

test("a declined login says so on return", async ({ page, baseURL }) => {
  test.setTimeout(60_000);
  const seen = await fakeServer(page);
  await page.route(`${PROVIDER}/**`, (route) =>
    route.fulfill({
      contentType: "text/html",
      body: `<a href="${baseURL}/settings#oidc_error=denied">Decline</a>`,
    }),
  );
  await open(page);
  await page.goto("/settings");
  await unlock(page);
  const card = page.getByRole("region", { name: "Server" });
  await card.getByLabel("Username").fill("cook", { timeout: 30_000 });
  await card.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.getByRole("link", { name: "Decline" }).click();
  await expect(card.getByRole("alert")).toContainText("declined");
  expect(seen.some((s) => /register|login/.test(s.path))).toBe(false);
});
