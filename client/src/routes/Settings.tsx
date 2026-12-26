import "./library.css";
import "./settings.css";
import { AccountsCard } from "../components/settings/AccountsCard";
import { DevicesCard } from "../components/settings/DevicesCard";
import { IdentityCard } from "../components/settings/IdentityCard";
import { LanguageCard } from "../components/settings/LanguageCard";
import { ReadingCard } from "../components/settings/ReadingCard";
import { ServerCard } from "../components/settings/ServerCard";
import { StorageCard } from "../components/settings/StorageCard";
import { useTranslation } from "../i18n";

/**
 * Identity, server connection, agent devices, the server's accounts for its
 * administrators, language, reading, and storage.
 */
export function Settings() {
  const { t } = useTranslation("settings");
  return (
    <div className="settings">
      <h1>{t("title")}</h1>
      <IdentityCard />
      <ServerCard />
      <DevicesCard />
      <AccountsCard />
      <LanguageCard />
      <ReadingCard />
      <StorageCard />
    </div>
  );
}
