import { useCallback, useEffect, useState } from "react";
import { LITERAL_VALUES, Trans, useTranslation } from "../../i18n";
import {
  type AccountView,
  type CrispServer,
  errorMessage,
  isCrispFailure,
  type SuspensionReason,
} from "../../lib/crisp";
import { createLogger } from "../../lib/log";
import { useServer } from "../../lib/servers";
import { relativeTime } from "../library/libraryModel";
import { Spinner } from "../library/ui";

const log = createLogger("settings.accounts");

/** How many accounts one request reads: the most the server returns. */
const PAGE = 200;

/** The catalogue key naming each reason, in the order they are offered. */
const REASON_LABEL = {
  other: "accounts.reason.other",
  spam: "accounts.reason.spam",
  harassment: "accounts.reason.harassment",
  copyright: "accounts.reason.copyright",
  illegal: "accounts.reason.illegal",
} as const satisfies Record<
  SuspensionReason,
  `accounts.reason.${SuspensionReason}`
>;

const REASONS = Object.keys(REASON_LABEL) as SuspensionReason[];

/** Accounts linked to one provider user, or one account linked to none. */
interface LoginGroup {
  key: string;
  subject: string | null;
  accounts: AccountView[];
}

/** Gathers the neighbours that share a login; the server lists them together. */
function byLogin(accounts: AccountView[]): LoginGroup[] {
  const groups: LoginGroup[] = [];
  for (const account of accounts) {
    const { login } = account;
    const key = login ? `${login.issuer} ${login.subject}` : account.usr_id;
    const last = groups.at(-1);
    if (last?.key === key) last.accounts.push(account);
    else {
      const subject = login?.subject ?? null;
      groups.push({ key, subject, accounts: [account] });
    }
  }
  return groups;
}

/** `status` of an engine failure, if the server answered with one. */
function failedStatus(cause: unknown): number | undefined {
  return isCrispFailure(cause) ? (cause.status ?? undefined) : undefined;
}

/**
 * The server's accounts, for its administrators: who signed in last when, and
 * suspending or unsuspending each. Only the server knows who administers it,
 * so the card asks for the list and stays hidden until it is given one.
 */
export function AccountsCard() {
  const { t } = useTranslation("settings");
  const { status, username, client, sessionEnded } = useServer();
  const [accounts, setAccounts] = useState<AccountView[] | null>(null);
  const [more, setMore] = useState(false);
  const [asking, setAsking] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // What the last action concerned: an account, or `null` for the list.
  const [about, setAbout] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const signedIn = status === "online" && username !== null;

  const read = useCallback(
    async (offset: number) => (await client()).accounts(PAGE, offset),
    [client],
  );

  useEffect(() => {
    setAccounts(null);
    setAsking(null);
    setNotice(null);
    setError(null);
    if (!signedIn) return;
    let current = true;
    read(0).then(
      (page) => {
        if (!current) return;
        setAccounts(page);
        setMore(page.length === PAGE);
      },
      (cause: unknown) => {
        if (!current) return;
        // Whoever may not administer the server is told nothing of a list,
        // whatever kept it from being read.
        const refused = failedStatus(cause);
        const report = refused === 403 ? log.debug : log.warn;
        report("accounts.hidden", { error: errorMessage(cause) });
        if (refused === 401) void sessionEnded();
      },
    );
    return () => {
      current = false;
    };
  }, [signedIn, read, sessionEnded]);

  if (!signedIn || !accounts) return null;

  const attempt = async (target: string | null, step: () => Promise<void>) => {
    setBusy(true);
    setAbout(target);
    setNotice(null);
    setError(null);
    try {
      await step();
    } catch (cause: unknown) {
      log.warn("accounts.failed", { error: errorMessage(cause) });
      if (failedStatus(cause) === 401) void sessionEnded();
      else setError(t("accounts.failed", { error: errorMessage(cause) }));
    } finally {
      setBusy(false);
    }
  };

  const showMore = () =>
    attempt(null, async () => {
      const page = await read(accounts.length);
      // An account created meanwhile may have moved others down a page.
      const known = new Set(accounts.map((account) => account.usr_id));
      setAccounts([...accounts, ...page.filter((a) => !known.has(a.usr_id))]);
      setMore(page.length === PAGE);
    });

  /** Acts on `account`, then shows it as `suspension` leaves it. */
  const change = (
    account: AccountView,
    act: (server: CrispServer) => Promise<AccountView["suspension"]>,
  ) =>
    attempt(account.usr_id, async () => {
      const suspension = await act(await client()).catch(
        async (cause: unknown) => {
          // Changed elsewhere since the list was read: read it again.
          if ([404, 409].includes(failedStatus(cause) ?? 0)) {
            const page = await read(0);
            setAccounts(page);
            setMore(page.length === PAGE);
          }
          throw cause;
        },
      );
      setAsking(null);
      setAccounts(
        accounts.map((a) =>
          a.usr_id === account.usr_id ? { ...a, suspension } : a,
        ),
      );
    });

  const suspend = (
    account: AccountView,
    reason: SuspensionReason,
    takeDownAll: boolean,
  ) =>
    change(account, async (server) => {
      const { usr_id, username: name } = account;
      const done = await server.suspendAccount(usr_id, reason, takeDownAll);
      const [sessions, documents] = [done.sessions_ended, done.taken_down];
      log.info("account.suspended", {
        account: usr_id,
        reason,
        sessions,
        takenDown: documents.length,
      });
      const ended = t("accounts.suspended", { name, count: sessions });
      const taken = t("accounts.takenDown", { count: documents.length });
      setNotice(takeDownAll ? `${ended} ${taken}` : ended);
      return { reason, since: Math.floor(Date.now() / 1000) };
    });

  const unsuspend = (account: AccountView) =>
    change(account, async (server) => {
      await server.unsuspendAccount(account.usr_id);
      log.info("account.unsuspended", { account: account.usr_id });
      setNotice(t("accounts.unsuspended", { name: account.username }));
      return null;
    });

  // Shown where the cook acted, which in a long list is far from its top.
  const outcome = (
    <>
      {notice && (
        <p className="banner" role="status">
          {notice}
        </p>
      )}
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
    </>
  );

  // Reading the list again may have dropped the account acted on: it was
  // deleted, or stands past the first page.
  const besideRow = accounts.some((account) => account.usr_id === about);
  const groups = byLogin(accounts);

  return (
    <section className="card settings-card" aria-labelledby="accounts-title">
      <h2 id="accounts-title">{t("accounts.title")}</h2>
      <p className="muted">{t("accounts.intro")}</p>
      <ul className="devices">
        {groups.map(({ key, subject, accounts: own }, index) => (
          <li key={key} className="accounts__login">
            {subject !== null && (
              <p className="muted small">
                {t("accounts.login", { subject })}
                {own.length > 1 &&
                  ` ${t("accounts.shared", { count: own.length })}`}
                {/* The next page may go on with the last login. */}
                {more &&
                  index === groups.length - 1 &&
                  ` ${t("accounts.sharedFurther")}`}
              </p>
            )}
            {own.map((account) => (
              <div key={account.usr_id} data-testid="account">
                <div className="spread server__row">
                  <AccountFacts account={account} />
                  {account.username === username ? (
                    <span className="muted">{t("accounts.you")}</span>
                  ) : (
                    <button
                      type="button"
                      className="secondary"
                      aria-label={t(
                        account.suspension
                          ? "accounts.unsuspendNamed"
                          : "accounts.suspendNamed",
                        { name: account.username },
                      )}
                      disabled={busy}
                      onClick={() => {
                        if (account.suspension) void unsuspend(account);
                        else setAsking(account.usr_id);
                      }}
                    >
                      {t(
                        account.suspension
                          ? "accounts.unsuspend"
                          : "accounts.suspend",
                      )}
                    </button>
                  )}
                </div>
                {asking === account.usr_id && !account.suspension && (
                  <SuspendForm
                    name={account.username}
                    busy={busy}
                    onConfirm={(reason, takeDownAll) =>
                      void suspend(account, reason, takeDownAll)
                    }
                    onCancel={() => setAsking(null)}
                  />
                )}
                {about === account.usr_id && outcome}
              </div>
            ))}
          </li>
        ))}
      </ul>
      {!besideRow && outcome}
      {more && (
        <button
          type="button"
          className="secondary"
          disabled={busy}
          onClick={() => void showMore()}
        >
          {t("accounts.more")}
        </button>
      )}
    </section>
  );
}

/** Who an account is, when it last signed in, and why it is suspended. */
function AccountFacts({ account }: { account: AccountView }) {
  const { t } = useTranslation("settings");
  const { last_sign_in_at: seen, suspension } = account;
  return (
    <div>
      <p className="devices__name">{account.username}</p>
      <p className="muted small accounts__id">{account.usr_id}</p>
      <p className="muted">
        {seen === null
          ? t("accounts.lastSignInUnknown")
          : t("accounts.lastSignIn", { when: relativeTime(seen * 1000) })}
      </p>
      {suspension && (
        <p>
          <span className="badge bad">
            {t("accounts.isSuspended", {
              reason: t(REASON_LABEL[suspension.reason]),
              when: relativeTime(suspension.since * 1000),
            })}
          </span>
        </p>
      )}
    </div>
  );
}

/** Asks why an account is suspended, and whether its recipes go too. */
function SuspendForm({
  name,
  busy,
  onConfirm,
  onCancel,
}: {
  name: string;
  busy: boolean;
  onConfirm: (reason: SuspensionReason, takeDownAll: boolean) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation("settings");
  const [reason, setReason] = useState<SuspensionReason>("other");
  const [takeDownAll, setTakeDownAll] = useState(false);
  return (
    <form
      className="banner warn"
      aria-label={t("accounts.suspendNamed", { name })}
      onSubmit={(event) => {
        event.preventDefault();
        onConfirm(reason, takeDownAll);
      }}
    >
      <p>
        <Trans
          t={t}
          i18nKey="accounts.question"
          {...LITERAL_VALUES}
          values={{ name }}
          components={{ strong: <strong /> }}
        />
      </p>
      <label>
        <span>{t("accounts.reason")}</span>
        <select
          value={reason}
          onChange={(event) =>
            setReason(REASONS.find((r) => r === event.target.value) ?? "other")
          }
        >
          {REASONS.map((value) => (
            <option key={value} value={value}>
              {t(REASON_LABEL[value])}
            </option>
          ))}
        </select>
      </label>
      <label>
        <input
          type="checkbox"
          checked={takeDownAll}
          onChange={(event) => setTakeDownAll(event.target.checked)}
        />{" "}
        {t("accounts.takeDownAll")}
      </label>
      <div className="cluster">
        <button type="submit" className="danger" disabled={busy}>
          {busy && <Spinner label={t("accounts.suspending")} />}
          {t("accounts.confirm")}
        </button>
        <button
          type="button"
          className="secondary"
          disabled={busy}
          onClick={onCancel}
        >
          {t("accounts.cancel")}
        </button>
      </div>
    </form>
  );
}
