import "./library.css";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import {
  type BrowseFilters,
  downloadRevision,
  EMPTY_FILTERS,
  type FacetKind,
  facetCount,
  facetLabel,
  hasFilters,
  libraryState,
  mayHaveMore,
  PAGE_SIZE,
  pageRequest,
  toggleFacet,
} from "../components/library/browseModel";
import { relativeTime } from "../components/library/libraryModel";
import { ResultCard, type SaveState } from "../components/library/ResultCard";
import { ConfirmDialog, Spinner } from "../components/library/ui";
import { useEngine } from "../hooks/useEngine";
import { LITERAL_VALUES, Trans, useTranslation } from "../i18n";
import {
  type CrispServer,
  errorMessage,
  isCrispFailure,
  type RemoteRecipe,
} from "../lib/crisp";
import {
  addDownload,
  type HeldCopy,
  heldCopies,
  heldCopy,
} from "../lib/library";
import { createLogger } from "../lib/log";
import { useServer } from "../lib/servers";
import type { BundleRecord } from "../lib/store";

const log = createLogger("browse");

/** An update waiting for the cook to agree to lose the copy held here. */
interface Pending {
  recipe: RemoteRecipe;
  held: BundleRecord;
}

/** One group of facet chips. */
function FacetGroup({
  title,
  kind,
  values,
  filters,
  onToggle,
}: {
  title: string;
  kind: FacetKind;
  values: string[];
  filters: BrowseFilters;
  onToggle(kind: FacetKind, value: string): void;
}) {
  if (values.length === 0) return null;
  return (
    <fieldset className="facet-group">
      <legend>{title}</legend>
      <div className="chips">
        {values.map((value) => (
          <button
            key={value}
            type="button"
            className="chip"
            aria-pressed={filters[kind].includes(value)}
            onClick={() => onToggle(kind, value)}
          >
            {facetLabel(value)}
          </button>
        ))}
      </div>
    </fieldset>
  );
}

/** Published recipes on the active server. */
export function Browse() {
  const { t } = useTranslation("browse");
  const server = useServer();
  const { engine } = useEngine();
  const [text, setText] = useState("");
  const [filters, setFilters] = useState<BrowseFilters>(EMPTY_FILTERS);
  const [results, setResults] = useState<RemoteRecipe[]>([]);
  const [loading, setLoading] = useState(false);
  const [more, setMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [local, setLocal] = useState<ReadonlyMap<string, HeldCopy>>(new Map());
  const [pending, setPending] = useState<Pending | null>(null);
  const [saves, setSaves] = useState<Record<string, SaveState>>({});
  const request = useRef(0);
  const online = server.status === "online";
  const { client, sessionEnded } = server;
  const needsAccount = server.info?.reads_need_account ?? false;
  const signedOut = needsAccount && server.username === null;

  useEffect(() => {
    void heldCopies()
      // A copy saved meanwhile is newer than what was read.
      .then((read) => setLocal((saved) => new Map([...read, ...saved])))
      .catch((cause: unknown) =>
        log.warn("local.failed", { error: errorMessage(cause) }),
      );
  }, []);

  const fetchPage = useCallback(
    async (wanted: BrowseFilters, offset: number) => {
      const id = ++request.current;
      setLoading(true);
      setError(null);
      const started = performance.now();
      const req = pageRequest(wanted, offset);
      let api: CrispServer | null = null;
      try {
        api = await client();
        const page =
          req.kind === "browse"
            ? await api.browse(req.limit, req.offset)
            : await api.search(req.query);
        if (id !== request.current) return;
        setResults((previous) =>
          offset === 0 ? page.recipes : [...previous, ...page.recipes],
        );
        setMore(mayHaveMore(page.recipes.length, PAGE_SIZE));
        log.debug("page", {
          kind: req.kind,
          offset,
          count: page.recipes.length,
          ms: Math.round(performance.now() - started),
        });
      } catch (cause: unknown) {
        if (id !== request.current) return;
        log.warn("page.failed", { error: errorMessage(cause) });
        if (needsAccount && isCrispFailure(cause) && cause.status === 401) {
          // The session is over, so the cook is asked to sign in again.
          setResults([]);
          setMore(false);
          await sessionEnded();
          return;
        }
        setError(errorMessage(cause));
      } finally {
        api?.free();
        if (id === request.current) setLoading(false);
      }
    },
    [client, needsAccount, sessionEnded],
  );

  useEffect(() => {
    if (online && !signedOut) void fetchPage(filters, 0);
  }, [online, signedOut, filters, fetchPage]);

  /** Saves or updates; `agreed` names the unpublished copy it may replace. */
  const save = async (recipe: RemoteRecipe, agreed: number | null = null) => {
    const docId = recipe.doc_id;
    const revision = downloadRevision(recipe);
    const show = (state?: SaveState) =>
      setSaves(({ [docId]: _, ...rest }) =>
        state ? { ...rest, [docId]: state } : rest,
      );
    show({ kind: "saving" });
    let api: CrispServer | null = null;
    try {
      api = await client();
      const bytes = await api.download(docId, revision);
      if (!bytes) throw new Error(t("result.gone"));
      const result = await addDownload(bytes, agreed);
      show();
      if (result.kind === "unpublished") {
        setPending({ recipe, held: result.held });
        return;
      }
      const { summary } = result.entry;
      setLocal((held) => new Map(held).set(summary.doc_id, heldCopy(summary)));
      log.info("saved", {
        docId,
        requested: revision ?? "latest",
        listed: recipe.revision,
      });
    } catch (cause: unknown) {
      log.warn("save.failed", { docId, error: errorMessage(cause) });
      show({ kind: "failed", reason: errorMessage(cause) });
    } finally {
      api?.free();
    }
  };

  if (!online) {
    return (
      <div className="browse">
        <h1>{t("title")}</h1>
        {server.status === "connecting" || server.status === "idle" ? (
          <p className="muted">
            <Spinner /> {t("offline.connecting", { url: server.url })}
          </p>
        ) : (
          <section className="card browse-offline" data-testid="browse-offline">
            <h2>{t("offline.title")}</h2>
            <p>
              <Trans
                t={t}
                i18nKey="offline.body"
                {...LITERAL_VALUES}
                values={{ url: server.url }}
                components={{ strong: <strong /> }}
              />
            </p>
            <p className="muted">{t("offline.local")}</p>
            <div className="cluster">
              <button type="button" onClick={() => void server.refresh()}>
                {t("offline.retry")}
              </button>
              <Link to="/settings" className="button secondary">
                {t("offline.settings")}
              </Link>
            </div>
          </section>
        )}
      </div>
    );
  }

  if (signedOut) {
    return (
      <div className="browse">
        <h1>{t("title")}</h1>
        <section className="card browse-offline" data-testid="browse-sign-in">
          <h2>{t("signIn.title")}</h2>
          <p>
            <Trans
              t={t}
              i18nKey="signIn.body"
              {...LITERAL_VALUES}
              values={{ url: server.url }}
              components={{ strong: <strong /> }}
            />
          </p>
          <p className="muted">{t("offline.local")}</p>
          <Link to="/settings" className="button">
            {t("signIn.action")}
          </Link>
        </section>
      </div>
    );
  }

  const constraints = engine?.recipeConstraints();
  const count = facetCount(filters);

  return (
    <div className="browse">
      <h1>{t("title")}</h1>
      <form
        className="browse__search"
        onSubmit={(event) => {
          event.preventDefault();
          setFilters((f) => ({ ...f, q: text }));
        }}
      >
        <label>
          <span className="visually-hidden">{t("search.label")}</span>
          <input
            type="search"
            value={text}
            placeholder={t("search.label")}
            onChange={(event) => setText(event.target.value)}
            enterKeyHint="search"
          />
        </label>
        <button type="submit">{t("search.submit")}</button>
      </form>

      {constraints && (
        <details className="facets" open={count > 0}>
          <summary>
            {count > 0
              ? t("filters.titleCount", { number: count })
              : t("filters.title")}
          </summary>
          <FacetGroup
            title={t("filters.course")}
            kind="course"
            values={constraints.course}
            filters={filters}
            onToggle={(kind, value) =>
              setFilters((f) => toggleFacet(f, kind, value))
            }
          />
          <FacetGroup
            title={t("filters.diet")}
            kind="diet"
            values={constraints.diet}
            filters={filters}
            onToggle={(kind, value) =>
              setFilters((f) => toggleFacet(f, kind, value))
            }
          />
          <FacetGroup
            title={t("filters.allergenFree")}
            kind="allergen_free"
            values={constraints.allergens}
            filters={filters}
            onToggle={(kind, value) =>
              setFilters((f) => toggleFacet(f, kind, value))
            }
          />
          {hasFilters(filters) && (
            <button
              type="button"
              className="ghost"
              onClick={() => {
                setText("");
                setFilters(EMPTY_FILTERS);
              }}
            >
              {t("filters.clear")}
            </button>
          )}
        </details>
      )}

      {error && (
        <p className="banner bad" role="alert">
          {t("loadFailed", { error })}
        </p>
      )}

      <div className="results" aria-busy={loading}>
        {results.map((recipe) => (
          <ResultCard
            key={`${recipe.doc_id}@${recipe.revision}`}
            recipe={recipe}
            state={libraryState(recipe, local.get(recipe.doc_id))}
            save={saves[recipe.doc_id]}
            onSave={() => void save(recipe)}
          />
        ))}
      </div>

      <ConfirmDialog
        open={pending !== null}
        title={t("replace.title")}
        confirmLabel={t("replace.confirm")}
        destructive
        onCancel={() => setPending(null)}
        onConfirm={() => {
          setPending(null);
          if (pending) void save(pending.recipe, pending.held.updatedAt);
        }}
      >
        {pending && (
          <p>
            {t("replace.body", {
              title: pending.held.title,
              when: relativeTime(pending.held.updatedAt),
              published: pending.recipe.title,
            })}
          </p>
        )}
      </ConfirmDialog>

      {!loading && !error && results.length === 0 && (
        <p className="muted">
          {hasFilters(filters) ? t("empty.filtered") : t("empty.none")}
        </p>
      )}

      {loading ? (
        <p className="muted">
          <Spinner /> {t("loading")}
        </p>
      ) : (
        more && (
          <button
            type="button"
            className="secondary lg load-more"
            onClick={() => void fetchPage(filters, results.length)}
          >
            {t("loadMore")}
          </button>
        )
      )}
    </div>
  );
}
