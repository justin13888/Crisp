/** One published recipe on the browse screen, with its library action. */

import { Link } from "react-router-dom";
import { useTranslation } from "../../i18n";
import type { RemoteRecipe } from "../../lib/crisp";
import type { LibraryState } from "./browseModel";
import { Spinner } from "./ui";

/** A save or update under way, or how it failed. */
export type SaveState = { kind: "saving" } | { kind: "failed"; reason: string };

/** One published recipe: save it, open the saved copy, or update that copy. */
export function ResultCard({
  recipe,
  state,
  save,
  onSave,
}: {
  recipe: RemoteRecipe;
  state: LibraryState;
  save: SaveState | undefined;
  /** Saves the published revision, or updates the copy on this device. */
  onSave(): void;
}) {
  const { t } = useTranslation("browse");
  const saving = save?.kind === "saving";
  return (
    <article className="card result-card">
      <h3 className="result-card__title">{recipe.title}</h3>
      {recipe.authors.length > 0 && (
        <p className="muted result-card__authors">
          {t("result.by", { authors: recipe.authors.join(", ") })}
        </p>
      )}
      {recipe.summary && (
        <p className="result-card__summary">{recipe.summary}</p>
      )}
      {recipe.tags.length > 0 && (
        <ul
          className="chips clean result-card__tags"
          aria-label={t("result.tags")}
        >
          {recipe.tags.map((tag) => (
            <li key={tag} className="chip">
              {tag}
            </li>
          ))}
        </ul>
      )}
      <div className="cluster result-card__actions">
        {state !== "absent" && (
          <span className="badge ok">{t("result.inLibrary")}</span>
        )}
        {state !== "current" && (
          <button type="button" onClick={onSave} disabled={saving}>
            {saving && (
              <Spinner
                label={t(
                  state === "update" ? "result.updating" : "result.saving",
                )}
              />
            )}
            {t(state === "update" ? "result.update" : "result.save")}
          </button>
        )}
        {state !== "absent" && (
          <Link
            className="button secondary"
            to={`/recipe/${encodeURIComponent(recipe.doc_id)}`}
          >
            {t("result.open")}
          </Link>
        )}
      </div>
      {save?.kind === "failed" && (
        <p className="field-error" role="alert">
          {save.reason}
        </p>
      )}
    </article>
  );
}
