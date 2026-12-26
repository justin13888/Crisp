import type { Translation } from "../catalogue";

/** French strings for the settings screens. */
export const settings = {
  title: "Réglages",
  "language.title": "Langue",
  "language.label": "Langue de l’application",
  "language.system": "Comme cet appareil",
  "language.hint":
    "Change les boutons et les messages de l’application. Les recettes gardent leurs propres langues.",
  "reading.title": "Lecture",
  "reading.derived": "Afficher les mesures déduites",
  "reading.derivedHint":
    "Quand une recette ne donne que des tasses ou que des grammes, afficher une estimation dans l’autre unité, marquée ≈ et calculée à partir de la densité de l’ingrédient. Les mesures de l’auteur passent toujours en premier.",
  "identity.title": "Identité",
  "identity.locked": "Verrouillée",
  "identity.unlocked": "Déverrouillée",
  "identity.intro":
    "Votre identité signe les recettes que vous écrivez, pour que chacun sache qu’elles sont vraiment de vous.",
  "identity.backupWarning":
    "Votre clé n’existe que sur cet appareil. Sauvegardez-la — si vous la perdez, vous ne pourrez plus modifier vos recettes en tant que même auteur.",
  "identity.createNew": "Créer",
  "identity.restoreBackup": "Restaurer une sauvegarde",
  "identity.userId": "Identifiant",
  "identity.copyUserId": "Copier l’identifiant",
  "identity.unlockPrompt":
    "Déverrouillez votre clé pour signer des recettes et vous connecter aux serveurs.",
  "identity.unlockedNote":
    "Votre clé reste déverrouillée pour signer jusqu’à ce que vous la verrouilliez ou fermiez l’application.",
  "identity.lock": "Verrouiller",
  "identity.downloadBackup": "Télécharger une sauvegarde",
  "identity.forget": "Oublier sur cet appareil…",
  "identity.backupSaved":
    "Sauvegarde enregistrée. Conservez-la en lieu sûr, hors de cet appareil.",
  "identity.forgetTitle": "Oublier votre identité ?",
  "identity.forgetConfirm": "Oublier l’identité",
  "identity.forgetWord": "oublier",
  "identity.forgetBody":
    "Cela supprime votre clé de cet appareil. Sans sauvegarde, vous ne pourrez plus jamais modifier vos recettes en tant que même auteur.",
  "identity.noneYet": "Il n’y a pas encore d’identité sur cet appareil.",
  "displayName.label": "Nom affiché",
  "displayName.edit": "Modifier",
  "displayName.save": "Enregistrer",
  "displayName.cancel": "Annuler",
  "copy.copy": "Copier",
  "copy.copied": "Copié",
  "create.nameRequired":
    "Saisissez le nom sous lequel vos recettes seront signées.",
  "create.namePlaceholder": "p. ex. Mamie Rose",
  "create.confirmPassphrase": "Confirmer la phrase secrète",
  "create.creatingLabel": "Création de votre clé",
  "create.creating": "Création de votre clé…",
  "create.submit": "Créer l’identité",
  "import.missing":
    "Choisissez un fichier de sauvegarde et saisissez votre nom affiché.",
  "import.invalid": "Ce n’est pas un fichier de clé Crisp valide : {{error}}",
  "import.file": "Fichier de sauvegarde (.crispkey)",
  "import.restoring": "Restauration",
  "import.submit": "Restaurer l’identité",
  "import.hint":
    "Vous la déverrouillerez avec la phrase secrète choisie lors de sa création.",
  "passphrase.label": "Phrase secrète",
  "passphrase.show": "Afficher la phrase secrète",
  "passphrase.showButton": "Afficher",
  "passphrase.hideButton": "Masquer",
  "passphrase.tooShort": "Trop courte",
  "passphrase.weak": "Faible",
  "passphrase.fair": "Moyenne",
  "passphrase.good": "Bonne",
  "passphrase.strong": "Robuste",
  "passphrase.hint.empty": "Au moins {{min}} caractères.",
  "passphrase.hint.missing_one": "Encore {{count}} caractère.",
  "passphrase.hint.missing_other": "Encore {{count}} caractères.",
  "passphrase.hint.missing_many": "Encore {{count}} caractères.",
  "passphrase.hint.common": "Évitez les mots courants comme « password ».",
  "passphrase.hint.repeated": "Évitez de répéter un seul caractère.",
  "passphrase.hint.great": "Parfait — gardez-la maintenant en lieu sûr.",
  "passphrase.hint.longer":
    "Plus elle est longue, plus elle est robuste : essayez quatre mots au hasard.",
  "passphrase.problem.short": "Utilisez au moins {{min}} caractères.",
  "passphrase.problem.mismatch": "Les phrases secrètes ne correspondent pas.",
  "bytes.B": "{{value}} o",
  "bytes.KB": "{{value}} Ko",
  "bytes.MB": "{{value}} Mo",
  "bytes.GB": "{{value}} Go",
  "bytes.TB": "{{value}} To",
  "unlock.failed":
    "Cette phrase secrète n’a pas déverrouillé votre clé. Réessayez.",
  "unlock.unlockingLabel": "Déverrouillage",
  "unlock.unlocking": "Déverrouillage…",
  "unlock.submit": "Déverrouiller",
  "server.title": "Serveur",
  "server.status.idle": "Non vérifié",
  "server.status.connecting": "Connexion…",
  "server.status.online": "En ligne",
  "server.status.offline": "Hors ligne",
  "server.intro":
    "Facultatif. Un serveur vous permet de publier des recettes, de parcourir celles des autres et de les faire approuver. Tout le reste fonctionne hors ligne.",
  "server.address": "Adresse du serveur",
  "server.badAddress": "Saisissez une adresse http:// ou https://.",
  "server.retry": "Réessayer",
  "server.connect": "Se connecter",
  "server.offline":
    "Impossible de joindre ce serveur pour le moment. Votre bibliothèque continue de fonctionner hors ligne.",
  "server.offlineWithError":
    "Impossible de joindre ce serveur pour le moment ({{error}}). Votre bibliothèque continue de fonctionner hors ligne.",
  "server.keyMismatch":
    "<strong>Les clés de signature de ce serveur ont changé.</strong> Cela peut arriver après une rotation des clés — ou ce n’est peut-être pas le serveur auquel vous faisiez confiance. Ne faites confiance aux nouvelles clés que si vous vous y attendiez.",
  "server.trustKeys": "Faire confiance aux nouvelles clés",
  "server.core": "Cœur du serveur",
  "server.formatVersion": "Version du format",
  "server.signedInAs": "Connecté en tant que <strong>{{username}}</strong>",
  "server.signOut": "Se déconnecter",
  "server.signOutEverywhereHint":
    "Appareil perdu ? Mettez fin à toutes les sessions de ce compte, ici et sur vos autres appareils.",
  "server.signOutEverywhereDevicesHint":
    "Une machine perdue qui exécute un agent comme crisp-mcp reste approuvée et se reconnecte : retirez-la sous Appareils.",
  "server.signOutEverywhere": "Se déconnecter partout",
  "server.signingOutEverywhere": "Déconnexion partout",
  "server.signOutEverywhereFailed":
    "Impossible de se déconnecter partout ({{error}}). Vous êtes toujours connecté ici ; réessayez.",
  "account.deleteHint":
    "Supprimer ce compte et tout ce qu’il a publié sur ce serveur.",
  "account.delete": "Supprimer le compte",
  "account.deleteQuestion":
    "Supprimer <strong>{{username}}</strong> de {{url}} ? Toutes les recettes qu’il y a publiées sont retirées et le nom d’utilisateur redevient libre. Votre bibliothèque sur cet appareil, et les copies que d’autres ont déjà enregistrées, restent.",
  "account.deleting": "Suppression du compte",
  "account.confirm": "Se reconnecter et supprimer",
  "account.confirmDelete": "Supprimer définitivement",
  "account.cancel": "Annuler",
  "account.unlockPrompt":
    "Déverrouillez votre identité : supprimer le compte vous reconnecte avec votre fichier de clé.",
  "account.unlockToConfirm":
    "Déverrouillez votre identité pour confirmer que c’est bien vous.",
  "account.failed":
    "Impossible de supprimer le compte ({{error}}). Il existe toujours.",
  "account.reauthenticate":
    "le serveur demande une connexion plus récente. Réessayez ; cet appareil se reconnecte à chaque fois.",
  "account.reauthenticateOidc":
    "le serveur demande une connexion plus récente. Déconnectez-vous, reconnectez-vous, puis supprimez le compte",
  "server.needIdentity":
    "Créez une identité ci-dessus pour vous connecter et publier des recettes.",
  "server.unlockPrompt":
    "Déverrouillez votre identité pour vous connecter à ce serveur.",
  "server.unlockFirst": "Déverrouillez d’abord votre identité.",
  "server.username": "Nom d’utilisateur",
  "server.signingIn": "Connexion",
  "server.signIn": "Se connecter",
  "server.oidc.hint":
    "Ce serveur vous demande aussi de vous connecter sur sa propre page de connexion. Vous reviendrez ici déverrouiller votre identité pour terminer.",
  "server.oidc.unlockToFinish":
    "Presque fini : déverrouillez votre identité pour terminer la connexion.",
  "server.oidc.denied":
    "La page de connexion a refusé la connexion. Réessayez.",
  "server.oidc.unavailable":
    "Le serveur ne peut pas joindre sa page de connexion pour le moment. Réessayez plus tard.",
  "server.oidc.failed":
    "La connexion sur la page de connexion n’a pas pu être confirmée. Réessayez.",
  "server.oidc.expired": "Cette connexion a expiré. Connectez-vous à nouveau.",
  "server.oidc.otherUser":
    "Cette identité est déjà liée au compte d’une autre personne sur ce serveur.",
  "devices.title": "Appareils",
  "devices.intro":
    "Les agents qui travaillent avec vos recettes sur ce serveur, comme crisp-mcp, se connectent depuis un appareil que vous approuvez ici.",
  "devices.loading": "Lecture de vos appareils",
  "devices.loadFailed": "Impossible de lire vos appareils ({{error}}).",
  "devices.none": "Aucun appareil approuvé pour l’instant.",
  "devices.lastUsed": "Dernière utilisation : {{when}}",
  "devices.neverUsed": "Pas encore utilisé",
  "devices.remove": "Retirer",
  "devices.removeNamed": "Retirer {{name}}",
  "devices.removeFailed":
    "Impossible de retirer l’appareil ({{error}}). Il peut toujours se connecter.",
  "devices.code": "Code affiché par l’appareil",
  "devices.check": "Vérifier le code",
  "devices.checking": "Vérification du code",
  "devices.unknownCode":
    "Aucun appareil n’attend avec ce code. Un code sert une seule fois et expire au bout de quelques minutes : demandez-en un nouveau à l’appareil.",
  "devices.question":
    "Laisser <strong>{{name}}</strong> se connecter en votre nom ? Il pourra publier et supprimer des recettes en votre nom jusqu’à ce que vous le retiriez. Ne l’approuvez que si l’appareil lui-même affiche ce nom et cette empreinte.",
  "devices.fingerprint": "Empreinte de la clé",
  "devices.approve": "Approuver l’appareil",
  "devices.approving": "Approbation de l’appareil",
  "devices.cancel": "Annuler",
  "devices.failed": "Cela n’a pas fonctionné ({{error}}). Réessayez.",
  "accounts.title": "Comptes",
  "accounts.intro":
    "Vous administrez ce serveur. Suspendre un compte le déconnecte aussitôt partout, agents compris, et l’empêche de se connecter.",
  "accounts.login": "Utilisateur du fournisseur : {{subject}}.",
  "accounts.shared_one": "{{count}} compte utilise cette connexion.",
  "accounts.shared_other":
    "{{count}} comptes partagent cette connexion : suspendez chacun d’eux.",
  "accounts.shared_many":
    "{{count}} comptes partagent cette connexion : suspendez chacun d’eux.",
  "accounts.sharedFurther":
    "D’autres comptes utilisent peut-être cette connexion : affichez plus de comptes pour tous les voir.",
  "accounts.you": "Vous",
  "accounts.lastSignIn": "Dernière connexion : {{when}}",
  "accounts.lastSignInUnknown": "Dernière connexion : inconnue",
  "accounts.isSuspended": "Suspendu ({{reason}}) : {{when}}",
  "accounts.suspend": "Suspendre",
  "accounts.suspendNamed": "Suspendre {{name}}",
  "accounts.unsuspend": "Rétablir",
  "accounts.unsuspendNamed": "Rétablir {{name}}",
  "accounts.question":
    "Suspendre <strong>{{name}}</strong> ? Toutes les sessions du compte prennent fin maintenant, et il ne pourra plus se connecter tant que vous ne l’aurez pas rétabli.",
  "accounts.reason": "Motif",
  "accounts.reason.other": "Autre",
  "accounts.reason.spam": "Spam",
  "accounts.reason.harassment": "Harcèlement",
  "accounts.reason.copyright": "Droit d’auteur",
  "accounts.reason.illegal": "Contenu illégal",
  "accounts.takeDownAll":
    "Retirer aussi toutes les recettes qu’il a publiées. Rétablir le compte ne les fait pas revenir.",
  "accounts.confirm": "Suspendre le compte",
  "accounts.suspending": "Suspension du compte",
  "accounts.cancel": "Annuler",
  "accounts.suspended_one":
    "{{name}} est suspendu. {{count}} session terminée.",
  "accounts.suspended_other":
    "{{name}} est suspendu. {{count}} sessions terminées.",
  "accounts.suspended_many":
    "{{name}} est suspendu. {{count}} sessions terminées.",
  "accounts.takenDown_one": "{{count}} document retiré.",
  "accounts.takenDown_other": "{{count}} documents retirés.",
  "accounts.takenDown_many": "{{count}} documents retirés.",
  "accounts.unsuspended": "{{name}} peut de nouveau se connecter.",
  "accounts.more": "Afficher plus de comptes",
  "accounts.failed": "Cela n’a pas fonctionné ({{error}}). Réessayez.",
  "server.terms":
    "Se connecter pour la première fois crée un compte sur ce serveur, soumis à ses <terms>conditions d’utilisation</terms>.",
  "usage.failed":
    "Impossible de lire votre stockage sur ce serveur ({{error}}).",
  "usage.bytes": "Stockage publié",
  "usage.revisions": "Révisions publiées",
  "usage.of": "{{used}} sur {{limit}}",
  "usage.nearlyFull":
    "Votre stockage sur ce serveur est presque plein. Supprimez d’anciennes révisions ou des documents que vous y avez publiés pour libérer de la place.",
  "publish.quotaExceeded":
    "votre compte a utilisé tout son stockage sur ce serveur. Supprimez d’anciennes révisions ou des documents que vous y avez publiés pour libérer de la place, puis publiez à nouveau.",
  "publish.storageFull":
    "le serveur n’a plus d’espace de stockage. Réessayez plus tard.",
  "storage.title": "Stockage et application",
  "storage.keepLibrary": "Conserver ma bibliothèque",
  "storage.persisted":
    "Stockage persistant — le navigateur ne l’effacera pas pour libérer de l’espace.",
  "storage.notPersisted":
    "Demander au navigateur de ne pas effacer vos recettes quand l’espace manque.",
  "storage.persistent": "Persistant",
  "storage.keep": "Conserver",
  "storage.spaceUsed": "Espace utilisé",
  "storage.usage": "{{used}} sur {{quota}} disponibles",
  "storage.notReported": "Non communiqué par ce navigateur.",
  "storage.app": "Application",
  "storage.core": "Cœur Crisp",
  "storage.unavailable": "indisponible",
  "storage.format": "Format",
  "storage.spec": "Lire la spécification du format Crisp",
  "version.reads": "{{version}} (lit {{min}}+)",
} satisfies Translation<"settings">;
