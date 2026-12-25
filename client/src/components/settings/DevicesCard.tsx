import { useCallback, useEffect, useState } from "react";
import { LITERAL_VALUES, Trans, useTranslation } from "../../i18n";
import {
  type DeviceView,
  errorMessage,
  isCrispFailure,
  type WaitingDeviceView,
} from "../../lib/crisp";
import { createLogger } from "../../lib/log";
import { useServer } from "../../lib/servers";
import { relativeTime } from "../library/libraryModel";
import { Spinner } from "../library/ui";

const log = createLogger("settings.devices");

/**
 * The agent devices the signed-in account approved, shown on a server that
 * signs in through a provider: the only kind that asks for an approval.
 */
export function DevicesCard() {
  const { t } = useTranslation("settings");
  const { status, info, username, client, sessionEnded } = useServer();
  const [devices, setDevices] = useState<DeviceView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const shown =
    status === "online" && Boolean(info?.oidc_sign_in) && username !== null;

  const load = useCallback(async () => (await client()).devices(), [client]);

  useEffect(() => {
    setDevices(null);
    setError(null);
    if (!shown) return;
    let current = true;
    load().then(
      (next) => {
        if (current) setDevices(next);
      },
      (cause: unknown) => {
        if (!current) return;
        log.warn("devices.load-failed", { error: errorMessage(cause) });
        if (isCrispFailure(cause) && cause.status === 401) void sessionEnded();
        else setError(t("devices.loadFailed", { error: errorMessage(cause) }));
      },
    );
    return () => {
      current = false;
    };
  }, [shown, load, sessionEnded, t]);

  if (!shown) return null;

  const remove = async (device: DeviceView) => {
    setRemoving(device.id);
    setError(null);
    try {
      const server = await client();
      await server.removeDevice(device.id).catch((cause: unknown) => {
        // Removed elsewhere already, which is what was asked for.
        if (!isCrispFailure(cause) || cause.status !== 404) throw cause;
      });
      log.info("device.removed", { device: device.id });
      setDevices((all) => all?.filter((d) => d.id !== device.id) ?? null);
    } catch (cause: unknown) {
      log.warn("device.remove-failed", { error: errorMessage(cause) });
      setError(t("devices.removeFailed", { error: errorMessage(cause) }));
    } finally {
      setRemoving(null);
    }
  };

  return (
    <section className="card settings-card" aria-labelledby="devices-title">
      <h2 id="devices-title">{t("devices.title")}</h2>
      <p className="muted">{t("devices.intro")}</p>
      {!devices && !error && <Spinner label={t("devices.loading")} />}
      {devices?.length === 0 && <p>{t("devices.none")}</p>}
      {devices && devices.length > 0 && (
        <ul className="devices">
          {devices.map((device) => (
            <li key={device.id} className="spread server__row">
              <div>
                <p className="devices__name">{device.name}</p>
                <p className="muted">
                  {device.last_used_at === null
                    ? t("devices.neverUsed")
                    : t("devices.lastUsed", {
                        when: relativeTime(device.last_used_at * 1000),
                      })}
                </p>
              </div>
              <button
                type="button"
                className="secondary"
                aria-label={t("devices.removeNamed", { name: device.name })}
                disabled={removing !== null}
                onClick={() => void remove(device)}
              >
                {t("devices.remove")}
              </button>
            </li>
          ))}
        </ul>
      )}
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
      <ApproveDevice
        onApproved={(device) =>
          setDevices((all) => [
            device,
            ...(all ?? []).filter((d) => d.id !== device.id),
          ])
        }
      />
    </section>
  );
}

/**
 * Enters the code a device shows, then asks about the very device it belongs
 * to: its name and fingerprint are what the cook compares.
 */
function ApproveDevice({
  onApproved,
}: {
  onApproved: (device: DeviceView) => void;
}) {
  const { t } = useTranslation("settings");
  const { client } = useServer();
  const [code, setCode] = useState("");
  const [waiting, setWaiting] = useState<WaitingDeviceView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const attempt = async (step: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await step();
    } catch (cause: unknown) {
      log.warn("device.approval-failed", { error: errorMessage(cause) });
      setWaiting(null);
      setError(
        isCrispFailure(cause) && cause.status === 404
          ? t("devices.unknownCode")
          : t("devices.failed", { error: errorMessage(cause) }),
      );
    } finally {
      setBusy(false);
    }
  };

  const review = () =>
    attempt(async () => setWaiting(await (await client()).reviewDevice(code)));

  const approve = (id: string) =>
    attempt(async () => {
      const device = await (await client()).approveDevice(code, id);
      log.info("device.approved", { device: device.id });
      setWaiting(null);
      setCode("");
      onApproved(device);
    });

  if (waiting) {
    return (
      <div className="banner warn" data-testid="device-review">
        <p>
          <Trans
            t={t}
            i18nKey="devices.question"
            {...LITERAL_VALUES}
            values={{ name: waiting.name }}
            components={{ strong: <strong /> }}
          />
        </p>
        <dl className="facts">
          <div>
            <dt>{t("devices.fingerprint")}</dt>
            <dd className="tabular">{waiting.id}</dd>
          </div>
        </dl>
        <div className="cluster">
          <button
            type="button"
            disabled={busy}
            onClick={() => void approve(waiting.id)}
          >
            {busy && <Spinner label={t("devices.approving")} />}
            {t("devices.approve")}
          </button>
          <button
            type="button"
            className="secondary"
            disabled={busy}
            onClick={() => setWaiting(null)}
          >
            {t("devices.cancel")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <form
      className="server__signin"
      onSubmit={(event) => {
        event.preventDefault();
        if (code.trim()) void review();
      }}
    >
      <label>
        <span>{t("devices.code")}</span>
        <input
          value={code}
          onChange={(event) => setCode(event.target.value)}
          autoComplete="off"
          autoCapitalize="characters"
          spellCheck={false}
          placeholder="BCDF-GHJK"
        />
      </label>
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
      <button type="submit" disabled={busy || !code.trim()}>
        {busy && <Spinner label={t("devices.checking")} />}
        {t("devices.check")}
      </button>
    </form>
  );
}
