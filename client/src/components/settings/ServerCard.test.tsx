import { afterAll, afterEach, describe, expect, mock, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import type { ServerInfoView } from "../../lib/crisp";
import type { IdentityStatus } from "../../lib/identity";
import * as identity from "../../lib/identity";
import type { ServerContextValue } from "../../lib/servers";
import * as servers from "../../lib/servers";

// React DOM decides whether a DOM exists when it is first imported, so the
// DOM is registered before the dynamic imports below.
GlobalRegistrator.register({ url: "http://localhost/" });
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let context: Partial<ServerContextValue> = {};
let status: IdentityStatus = "unlocked";

mock.module("../../lib/servers", () => ({
  ...servers,
  useServer: () => context,
}));
mock.module("../../lib/identity", () => ({
  ...identity,
  useIdentity: () => ({ status }),
}));
mock.module("./PassphraseFields", () => ({
  UnlockForm: ({ prompt }: { prompt: string }) => prompt,
}));

const React = await import("react");
const { act } = React;
const { createRoot } = await import("react-dom/client");
const { SignIn } = await import("./ServerCard");

const mounted: { unmount: () => void }[] = [];

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount());
});

/** Renders the sign-in; `again` re-renders it with the current fakes. */
async function render() {
  const host = document.createElement("div");
  document.body.replaceChildren(host);
  const root = createRoot(host);
  mounted.push(root);
  const again = () =>
    act(async () => {
      root.render(React.createElement(SignIn));
    });
  await again();
  return { host, again };
}

const info: ServerInfoView = {
  api_versions: ["v1"],
  core_version: "0.1.0",
  format_version_text: "1.0.0",
  min_format_version_text: "1.0.0",
  platform_keys: [],
  key_set_signatures: [],
  platform_user_id: "usr1platform",
  abuse_contact: undefined,
  terms_url: undefined,
  oidc_sign_in: true,
  reads_need_account: true,
};

/** A signed-out server that a login returned to as given. */
function returnedWith(back: { code?: string; error?: string } | null) {
  let finished = 0;
  context = {
    url: "https://crisp.example",
    username: null,
    info,
    returned: back && {
      url: "https://crisp.example",
      username: "ada",
      verifier: "v",
      ...back,
    },
    finishSignIn: async () => {
      finished += 1;
      context = { ...context, returned: null };
    },
  };
  return () => finished;
}

describe("SignIn behind a provider", () => {
  afterAll(async () => {
    await GlobalRegistrator.unregister();
  });

  test("says that a second login follows, and only there", async () => {
    status = "unlocked";
    returnedWith(null);
    const { host, again } = await render();
    expect(host.textContent).toContain("its own sign-in page");
    context = { ...context, info: { ...info, oidc_sign_in: false } };
    await again();
    expect(host.textContent).not.toContain("its own sign-in page");
  });

  test("a returned login waits for the key, then finishes once", async () => {
    status = "locked";
    const finished = returnedWith({ code: "c" });
    const { host, again } = await render();
    expect(host.textContent).toContain("unlock your identity to finish");
    expect(finished()).toBe(0);
    status = "unlocked";
    await again();
    await again();
    expect(finished()).toBe(1);
  });

  test("a sign-in that cannot be finished says why and offers the form", async () => {
    status = "unlocked";
    returnedWith({ code: "c" });
    context.finishSignIn = async () => {
      context = { ...context, returned: null };
      const error = new Error("x");
      error.name = "CrispFailure";
      throw Object.assign(error, { code: "oidc-required", status: 403 });
    };
    const { host } = await render();
    expect(host.querySelector("[role=alert]")?.textContent).toContain(
      "expired",
    );
    expect(host.querySelector("input")).not.toBeNull();
  });

  test("a declined login says so, locked or not", async () => {
    for (const next of ["locked", "unlocked"] as const) {
      status = next;
      const finished = returnedWith({ error: "denied" });
      const { host } = await render();
      expect(host.querySelector("[role=alert]")?.textContent).toContain(
        "declined",
      );
      expect(finished()).toBe(0);
    }
  });
});
