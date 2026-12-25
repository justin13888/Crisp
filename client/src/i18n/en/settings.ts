/** English strings for the settings screens. */
export const settings = {
  title: "Settings",
  "language.title": "Language",
  "language.label": "App language",
  "language.system": "Same as this device",
  "language.hint":
    "Changes the app’s buttons and messages. Recipes keep their own languages.",
  "reading.title": "Reading",
  "reading.derived": "Show derived measures",
  "reading.derivedHint":
    "When a recipe gives only cups or only grams, show an estimate in the other, marked ≈ and worked out from the ingredient’s density. The author’s own measures always come first.",
  "identity.title": "Identity",
  "identity.locked": "Locked",
  "identity.unlocked": "Unlocked",
  "identity.intro":
    "Your identity signs the recipes you write, so others can tell they’re really yours.",
  "identity.backupWarning":
    "Your key lives only on this device. Back it up — if you lose it you cannot edit your recipes as the same author.",
  "identity.createNew": "Create new",
  "identity.restoreBackup": "Restore backup",
  "identity.userId": "User id",
  "identity.copyUserId": "Copy user id",
  "identity.unlockPrompt":
    "Unlock your key to sign recipes and sign in to servers.",
  "identity.unlockedNote":
    "Your key is unlocked for signing until you lock it or close the app.",
  "identity.lock": "Lock",
  "identity.downloadBackup": "Download backup",
  "identity.forget": "Forget on this device…",
  "identity.backupSaved":
    "Backup saved. Keep it somewhere safe, off this device.",
  "identity.forgetTitle": "Forget your identity?",
  "identity.forgetConfirm": "Forget identity",
  "identity.forgetWord": "forget",
  "identity.forgetBody":
    "This deletes your key from this device. Without a backup you will never be able to edit your recipes as the same author again.",
  "identity.noneYet": "There is no identity on this device yet.",
  "displayName.label": "Display name",
  "displayName.edit": "Edit",
  "displayName.save": "Save",
  "displayName.cancel": "Cancel",
  "copy.copy": "Copy",
  "copy.copied": "Copied",
  "create.nameRequired": "Enter the name your recipes will be signed with.",
  "create.namePlaceholder": "e.g. Grandma Rose",
  "create.confirmPassphrase": "Confirm passphrase",
  "create.creatingLabel": "Creating your key",
  "create.creating": "Creating your key…",
  "create.submit": "Create identity",
  "import.missing": "Choose a backup file and enter your display name.",
  "import.invalid": "That isn’t a valid Crisp key file: {{error}}",
  "import.file": "Backup file (.crispkey)",
  "import.restoring": "Restoring",
  "import.submit": "Restore identity",
  "import.hint":
    "You’ll unlock it with the passphrase you chose when it was created.",
  "passphrase.label": "Passphrase",
  "passphrase.show": "Show passphrase",
  "passphrase.showButton": "Show",
  "passphrase.hideButton": "Hide",
  "passphrase.tooShort": "Too short",
  "passphrase.weak": "Weak",
  "passphrase.fair": "Fair",
  "passphrase.good": "Good",
  "passphrase.strong": "Strong",
  "passphrase.hint.empty": "At least {{min}} characters.",
  "passphrase.hint.missing_one": "{{count}} more character needed.",
  "passphrase.hint.missing_other": "{{count}} more characters needed.",
  "passphrase.hint.common": "Avoid common words like “password”.",
  "passphrase.hint.repeated": "Avoid repeating one character.",
  "passphrase.hint.great": "Great — now keep it somewhere safe.",
  "passphrase.hint.longer": "Longer is stronger: try four random words.",
  "passphrase.problem.short": "Use at least {{min}} characters.",
  "passphrase.problem.mismatch": "The passphrases don’t match.",
  "bytes.B": "{{value}} B",
  "bytes.KB": "{{value}} KB",
  "bytes.MB": "{{value}} MB",
  "bytes.GB": "{{value}} GB",
  "bytes.TB": "{{value}} TB",
  "unlock.failed": "That passphrase didn’t unlock your key. Try again.",
  "unlock.unlockingLabel": "Unlocking",
  "unlock.unlocking": "Unlocking…",
  "unlock.submit": "Unlock",
  "server.title": "Server",
  "server.status.idle": "Not checked",
  "server.status.connecting": "Connecting…",
  "server.status.online": "Online",
  "server.status.offline": "Offline",
  "server.intro":
    "Optional. A server lets you publish recipes, browse what others share, and get them endorsed. Everything else works offline.",
  "server.address": "Server address",
  "server.badAddress": "Enter an http:// or https:// address.",
  "server.retry": "Retry",
  "server.connect": "Connect",
  "server.offline":
    "Can’t reach this server right now. Your library keeps working offline.",
  "server.offlineWithError":
    "Can’t reach this server right now ({{error}}). Your library keeps working offline.",
  "server.keyMismatch":
    "<strong>This server’s signing keys changed.</strong> That can happen after a key rotation — or it may not be the server you trusted before. Only trust the new keys if you expected this.",
  "server.trustKeys": "Trust new keys",
  "server.core": "Server core",
  "server.formatVersion": "Format version",
  "server.signedInAs": "Signed in as <strong>{{username}}</strong>",
  "server.signOut": "Sign out",
  "server.signOutEverywhereHint":
    "Lost a device? End every session of this account, here and on your other devices.",
  "server.signOutEverywhereDevicesHint":
    "A lost machine that runs an agent such as crisp-mcp stays approved and signs back in: remove it under Devices.",
  "server.signOutEverywhere": "Sign out everywhere",
  "server.signingOutEverywhere": "Signing out everywhere",
  "server.signOutEverywhereFailed":
    "Couldn’t sign out everywhere ({{error}}). You are still signed in here; try again.",
  "account.deleteHint":
    "Delete this account and everything it published on this server.",
  "account.delete": "Delete account",
  "account.deleteQuestion":
    "Delete <strong>{{username}}</strong> from {{url}}? Every recipe it published there is removed and the username becomes free. Your library on this device, and copies others already saved, stay.",
  "account.deleting": "Deleting account",
  "account.confirm": "Sign in again and delete",
  "account.confirmDelete": "Delete for good",
  "account.cancel": "Cancel",
  "account.unlockPrompt":
    "Unlock your identity: deleting the account signs in again with your key file.",
  "account.unlockToConfirm": "Unlock your identity to confirm it is you.",
  "account.failed":
    "Couldn’t delete the account ({{error}}). It is still there.",
  "account.reauthenticate":
    "the server wants a newer sign-in. Try again; this device signs in afresh each time.",
  "account.reauthenticateOidc":
    "the server wants a newer sign-in. Sign out, sign in again, then delete the account",
  "server.needIdentity":
    "Create an identity above to sign in and publish recipes.",
  "server.unlockPrompt": "Unlock your identity to sign in to this server.",
  "server.unlockFirst": "Unlock your identity first.",
  "server.username": "Username",
  "server.signingIn": "Signing in",
  "server.signIn": "Sign in",
  "server.oidc.hint":
    "This server also asks you to log in on its own sign-in page. You’ll come back here to unlock your identity and finish.",
  "server.oidc.unlockToFinish":
    "Almost there: unlock your identity to finish signing in.",
  "server.oidc.denied": "The sign-in page declined the login. Try again.",
  "server.oidc.unavailable":
    "The server can’t reach its sign-in page right now. Try again later.",
  "server.oidc.failed":
    "The login at the sign-in page couldn’t be confirmed. Try again.",
  "server.oidc.expired": "That login has expired. Sign in again.",
  "server.oidc.otherUser":
    "This identity is already linked to another person’s login on this server.",
  "devices.title": "Devices",
  "devices.intro":
    "Agents that work with your recipes on this server, such as crisp-mcp, sign in from a device you approve here.",
  "devices.loading": "Reading your devices",
  "devices.loadFailed": "Couldn’t read your devices ({{error}}).",
  "devices.none": "No devices approved yet.",
  "devices.lastUsed": "Last used {{when}}",
  "devices.neverUsed": "Not used yet",
  "devices.remove": "Remove",
  "devices.removeNamed": "Remove {{name}}",
  "devices.removeFailed":
    "Couldn’t remove the device ({{error}}). It can still sign in.",
  "devices.code": "Code shown by the device",
  "devices.check": "Check code",
  "devices.checking": "Checking the code",
  "devices.unknownCode":
    "No device is waiting with that code. Codes work once and expire after a few minutes: ask the device for a new one.",
  "devices.question":
    "Let <strong>{{name}}</strong> sign in as you? It can publish and remove recipes in your name until you remove it. Approve it only if the device itself shows this name and fingerprint.",
  "devices.fingerprint": "Key fingerprint",
  "devices.approve": "Approve device",
  "devices.approving": "Approving the device",
  "devices.cancel": "Cancel",
  "devices.failed": "That didn’t work ({{error}}). Try again.",
  "server.terms":
    "Signing in for the first time creates an account on this server, under its <terms>terms of service</terms>.",
  "usage.failed": "Couldn’t read your storage on this server ({{error}}).",
  "usage.bytes": "Published storage",
  "usage.revisions": "Published revisions",
  "usage.of": "{{used}} of {{limit}}",
  "usage.nearlyFull":
    "Your storage on this server is nearly full. Delete old revisions or documents you published there to make room.",
  "publish.quotaExceeded":
    "your account has used its storage on this server. Delete old revisions or documents you published there to make room, then publish again.",
  "publish.storageFull": "the server is out of storage space. Try again later.",
  "storage.title": "Storage & app",
  "storage.keepLibrary": "Keep my library",
  "storage.persisted":
    "Stored persistently — the browser won’t clear it to free space.",
  "storage.notPersisted":
    "Ask the browser not to clear your recipes when space runs low.",
  "storage.persistent": "Persistent",
  "storage.keep": "Keep",
  "storage.spaceUsed": "Space used",
  "storage.usage": "{{used}} of {{quota}} available",
  "storage.notReported": "Not reported by this browser.",
  "storage.app": "App",
  "storage.core": "Crisp core",
  "storage.unavailable": "unavailable",
  "storage.format": "Format",
  "storage.spec": "Read the Crisp format specification",
  "version.reads": "{{version}} (reads {{min}}+)",
} as const;
