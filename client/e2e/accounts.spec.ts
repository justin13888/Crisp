import { expect, test } from "@playwright/test";
import { putRecord, waitForDatabase } from "./helpers";

// An administrator suspends an account with the real engine. The server is
// faked at the network, since none runs in CI.

const SERVER = "https://crisp.example.test";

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
};

/** An account linked to the provider user `subject`. */
const account = (username: string, subject: string) => ({
  usr_id: `usr1${username}${"q".repeat(50)}`,
  username,
  last_sign_in_at: null,
  login: { issuer: "https://id.example.test", subject },
  suspension: null,
});

test("an administrator suspends and unsuspends an account", async ({
  page,
}) => {
  const sent: { path: string; body: unknown }[] = [];
  const headers = {
    "access-control-allow-origin": "*",
    "access-control-allow-headers": "*, authorization",
    "access-control-allow-methods": "*",
  };
  const accounts = [
    account("admin", "1"),
    account("cook", "2"),
    account("cook-again", "2"),
  ];
  await page.route(`${SERVER}/**`, async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace("/api/v1", "");
    const signedIn = request.headers()["authorization"] === "Bearer session";
    const answers: Record<string, unknown> = {
      "/server-info": SERVER_INFO,
      ...(signedIn && { "/admin/accounts": { accounts } }),
      [`/admin/accounts/${accounts[1]?.usr_id}/suspend`]: {
        usr_id: accounts[1]?.usr_id,
        reason: "harassment",
        sessions_ended: 2,
        taken_down: ["rcp1x"],
      },
    };
    if (request.method() === "POST") {
      sent.push({ path, body: request.postDataJSON() });
    }
    const empty = request.method() === "OPTIONS" || path.endsWith("unsuspend");
    const json = answers[path];
    if (empty) await route.fulfill({ status: 204, headers });
    else if (json) await route.fulfill({ headers, json });
    else await route.fulfill({ status: 404, headers, json: {} });
  });
  await page.goto("/");
  await waitForDatabase(page);
  await putRecord(page, "servers", {
    url: SERVER,
    platformKeys: [],
    token: "session",
    username: "admin",
    updatedAt: Date.now(),
  });
  await page.evaluate(
    (url) => localStorage.setItem("crisp.activeServer", url),
    SERVER,
  );

  await page.goto("/settings");
  const card = page.getByRole("region", { name: "Accounts" });
  await expect(card).toContainText("2 accounts share this login", {
    timeout: 30_000,
  });
  const suspend = card.getByRole("button", { name: "Suspend admin" });
  await expect(suspend).toHaveCount(0);

  await card.getByRole("button", { name: "Suspend cook", exact: true }).click();
  await card.getByLabel("Reason").selectOption("harassment");
  await card.getByLabel("Also take down every recipe").check();
  await card.getByRole("button", { name: "Suspend account" }).click();
  await expect(card.getByRole("status")).toContainText("2 sessions ended");
  await card.getByRole("button", { name: "Unsuspend cook" }).click();
  await expect(card.getByRole("status")).toContainText("can sign in again");

  const path = `/admin/accounts/${accounts[1]?.usr_id}`;
  expect(sent).toEqual([
    {
      path: `${path}/suspend`,
      body: { reason: "harassment", take_down_all: true },
    },
    { path: `${path}/unsuspend`, body: null },
  ]);
});
