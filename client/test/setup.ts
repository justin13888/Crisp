// Preloaded by `bun test` (see bunfig.toml).
import "fake-indexeddb/auto";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { setLogLevel } from "../src/lib/log";

setLogLevel("silent");

/** What React DOM and its scheduler look up once, when first imported. */
const SCHEDULING = [
  "queueMicrotask",
  "setTimeout",
  "clearTimeout",
  "setImmediate",
  "MessageChannel",
  "performance",
] as const;

/**
 * Imports React DOM for every test file, which all share the one copy.
 *
 * It keeps the scheduling functions it finds when first imported. Those of a
 * test file's happy-dom window do nothing once that file closes the window,
 * so in every later file React would silently drop renders. It is therefore
 * imported here with the runtime's own, but with a DOM registered, because it
 * also decides then whether there is one.
 */
async function importReactDom(): Promise<void> {
  const native = SCHEDULING.map(
    (name) =>
      [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
  );
  GlobalRegistrator.register({ url: "http://localhost/" });
  try {
    for (const [name, descriptor] of native) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    }
    await import("react-dom/client");
  } finally {
    await GlobalRegistrator.unregister();
  }
}

await importReactDom();
