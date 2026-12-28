# Authoring with an LLM: `crisp-mcp`

`crisp-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server. It lets an LLM client (Claude Code, Claude Desktop, or any MCP client)
write, edit, store, and publish Crisp recipes for you.

A `.crisp` file is canonical CBOR with derived ids, revision hashes, and a
post-quantum signature, and a model cannot produce one reliably. So the model
writes a recipe as plain JSON, and `crisp-mcp` turns it into a signed file
using `crisp-core`, the same engine the web app and server use. Your key stays
in the `crisp-mcp` process; the model never sees it.

The research method lives in a separate repository: skills such as
`build-recipe` and `edit-recipe` in
[`crisp-skills`](https://github.com/justin13888/crisp-skills) tell the model
how to research a dish, separate verifiable facts from preference, and cite
its sources. Install both.

## Install

Start from the client you use:

| Your client | What to do |
| --- | --- |
| Claude Code | [Install the plugin](#in-claude-code-as-a-plugin). It brings the skills and `crisp-mcp` together |
| Claude Code without the plugin | [Get `crisp-mcp`](#in-any-other-client), then [add it to Claude Code](#claude-code) |
| Claude Desktop, or any other MCP client | [Get `crisp-mcp`](#in-any-other-client), then [add it to your client](#claude-desktop-and-other-clients) |

Use the way without the plugin if your server
[asks for a client certificate](#servers-that-ask-for-a-client-certificate),
which the plugin has no setting for, or if your platform has no
[released binary](#a-released-binary).

### In Claude Code, as a plugin

1. In a terminal, install the plugin:

   ```bash
   claude plugin marketplace add justin13888/crisp-skills
   claude plugin install crisp@crisp-skills
   ```

2. Start Claude Code and fill in the
   [settings](https://github.com/justin13888/crisp-skills#as-a-claude-code-plugin):

   ```text
   /plugin configure crisp@crisp-skills
   ```

   Every setting may stay empty. To save recipes, give your identity backup
   (in the web app, *Settings → Identity → Download backup*; run `chmod 600`
   on the file), its passphrase, and a display name. To publish and search,
   also give the server and your username there.
3. Run `/reload-plugins`, then [check that it worked](#check-that-it-worked).

The plugin downloads `crisp-mcp` the first time it starts, so there is no
binary to install and no environment variable to set.

### In any other client

1. Get `crisp-mcp`: download [a released binary](#a-released-binary), or build
   it [from source](#from-source).
2. [Configure](#configure) your client to run it.
3. Get the skills: put the `crisp-skills` folders where your agent looks for
   skills ([how](https://github.com/justin13888/crisp-skills#as-plain-skills)).

### A released binary

Each [release](https://github.com/justin13888/Crisp/releases) carries
`crisp-mcp` for three platforms:

| Platform | `TARGET` |
| --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-gnu` |
| Linux arm64 | `aarch64-unknown-linux-gnu` |
| macOS arm64 (Apple silicon) | `aarch64-apple-darwin` |

1. Download the archive and the checksums, with `TARGET` set from the table:

   ```bash
   TARGET=x86_64-unknown-linux-gnu
   base=https://github.com/justin13888/Crisp/releases/download/v0.1.0-rc.3
   curl -fLO "$base/crisp-mcp-$TARGET.tar.gz"
   curl -fLO "$base/SHA256SUMS"
   ```

2. Verify the archive. Go on only if this prints `OK` for it:

   ```bash
   sha256sum --check --ignore-missing SHA256SUMS   # macOS: shasum -a 256 --check --ignore-missing SHA256SUMS
   ```

3. Unpack it and install the binary as `~/.local/bin/crisp-mcp`:

   ```bash
   tar -xzf "crisp-mcp-$TARGET.tar.gz" crisp-mcp
   mkdir -p ~/.local/bin
   install -m 755 crisp-mcp ~/.local/bin/
   ```

For another version, change the tag in `base`. `releases/latest/download`
skips pre-releases, and finds nothing until the first full release.

The Linux binaries need glibc 2.36 or newer (Debian 12, Ubuntu 24.04, Fedora
37); on an older or musl-based system, build from source. The macOS binary is
not notarized, so macOS blocks it if you download it with a browser instead of
`curl`; `xattr -d com.apple.quarantine crisp-mcp` allows it.

### From source

```bash
cargo install --path mcp      # from a checkout of this repository
```

This installs the binary as `~/.cargo/bin/crisp-mcp`.

## Configure

The plugin is configured with `/plugin configure`
([above](#in-claude-code-as-a-plugin)); these steps are for every other
client. To try `crisp-mcp` without saving recipes, skip step 1 and leave the
`CRISP_` variables out.

1. In the web app, download your identity backup (*Settings → Identity →
   Download backup*). Store it and its passphrase where only you can read
   them:

   ```bash
   mkdir -p ~/.config/crisp
   mv ~/Downloads/crisp-identity.crispkey ~/.config/crisp/
   (umask 077 && cat > ~/.config/crisp/passphrase)   # type the passphrase, then Enter and Ctrl-D
   chmod 600 ~/.config/crisp/crisp-identity.crispkey ~/.config/crisp/passphrase
   ```

2. Add `crisp-mcp` to [Claude Code](#claude-code) or to
   [another client](#claude-desktop-and-other-clients). Give the binary's full
   path as the command, because a client started from the desktop may not have
   its directory on `PATH`. That is `~/.local/bin/crisp-mcp` for a released
   binary, and `~/.cargo/bin/crisp-mcp` for one built from source.
3. Restart the client, then [check that it worked](#check-that-it-worked).

Every variable, and the rules for servers, TLS, and key files, are in the
[configuration reference](#configuration-reference).

### Claude Code

```bash
claude mcp add crisp --scope user \
  --env CRISP_KEY_FILE="$HOME/.config/crisp/crisp-identity.crispkey" \
  --env CRISP_KEY_PASSPHRASE_FILE="$HOME/.config/crisp/passphrase" \
  --env CRISP_DISPLAY_NAME="Your Name" \
  -- "$HOME/.local/bin/crisp-mcp"
```

`--scope user` adds it for all your projects; without it, Claude Code adds it
only for the current one. To publish and search, also pass
`--env CRISP_SERVER_URL=https://crisp.example` and
`--env CRISP_SERVER_USERNAME=you`.

### Claude Desktop and other clients

Add this to the client's MCP configuration file. Write every path in full,
and leave out the two `CRISP_SERVER_` lines if you have no server:

```json
{
  "mcpServers": {
    "crisp": {
      "command": "/home/you/.local/bin/crisp-mcp",
      "env": {
        "CRISP_KEY_FILE": "/home/you/.config/crisp/crisp-identity.crispkey",
        "CRISP_KEY_PASSPHRASE_FILE": "/home/you/.config/crisp/passphrase",
        "CRISP_DISPLAY_NAME": "Your Name",
        "CRISP_SERVER_URL": "https://crisp.example",
        "CRISP_SERVER_USERNAME": "you"
      }
    }
  }
}
```

## Check that it worked

1. See that the server is connected. In Claude Code, run `/mcp`: it lists
   `crisp`, or `plugin:crisp:crisp` for the plugin.
2. Ask the model to call `crisp_status`. It names your library folder, and
   says what is wrong with your key or your server if either cannot be used.
   "No signing key is configured" is expected if you gave none.

On a server that signs in through a provider, `crisp_status` also answers
with a code to [approve once](#servers-that-sign-in-through-a-provider).

## Troubleshooting

### "Executable not found in $PATH"

The client could not find the program it was told to run.

- **`"stdio"`, from the plugin:** you have version `0.1.0` of the plugin,
  which needed `crisp-mcp` on your `PATH`. Claude Code prints `stdio`, the
  type of the server, in place of the missing program's name. Update the
  plugin, restart Claude Code, and fill in the settings with
  `/plugin configure crisp@crisp-skills`:

  ```bash
  claude plugin marketplace update crisp-skills
  claude plugin update crisp@crisp-skills
  ```

  `claude plugin list` then shows version `0.1.0-rc.1` or later. It looks
  older than `0.1.0`, but is newer.
- **`"crisp-mcp"`, without the plugin:** give the binary's full path as the
  command, as in [Configure](#configure).

### "Connection closed"

`crisp-mcp` started and then stopped, most often because a setting is there
without its pair: a key file needs its passphrase, and a server needs a
username. The reason is the last thing `crisp-mcp` wrote to stderr, which the
client keeps in its MCP log. For Claude Code on Linux, that is under
`~/.cache/claude-cli-nodejs/`, in a folder whose name starts with `mcp-logs-`.

The plugin also stops this way when it cannot download `crisp-mcp`, or when
your platform has no released binary.

## Configuration reference

`crisp-mcp` reads its configuration from the environment:

| Variable | Needed for | Meaning |
| --- | --- | --- |
| `CRISP_KEY_FILE` | saving, publishing | Your identity backup from the web app (*Settings → Identity → download the backup*, `crisp-identity.crispkey`) |
| `CRISP_KEY_PASSPHRASE_FILE` | saving, publishing | A file holding that backup's passphrase (preferred) |
| `CRISP_KEY_PASSPHRASE` | saving, publishing | The passphrase itself, if you cannot use a file |
| `CRISP_DISPLAY_NAME` | saving | The name recipes are signed under |
| `CRISP_LIBRARY_DIR` | — | Where `.crisp` files are stored (default `$XDG_DATA_HOME/crisp/library`, else `~/.local/share/crisp/library`) |
| `CRISP_SERVER_URL` | publishing, searching | A Crisp server, e.g. `https://crisp.example` |
| `CRISP_SERVER_USERNAME` | publishing, searching | The username your identity is registered under on that server |
| `CRISP_CLIENT_CERT_PATH` | servers that ask for a client certificate | The [TLS client certificate](#servers-that-ask-for-a-client-certificate) `crisp-mcp` presents: a PEM file with the certificate, then any intermediates |
| `CRISP_CLIENT_KEY_PATH` | servers that ask for a client certificate | That certificate's private key: an unencrypted PEM file only you can read |
| `CRISP_DEVICE_KEY_FILE` | — | This machine's device key, made on first need (default `$XDG_DATA_HOME/crisp/device.key`, else `~/.local/share/crisp/device.key`); used only on [servers that sign in through a provider](#servers-that-sign-in-through-a-provider) |
| `CRISP_DEVICE_NAME` | — | The name you see when you approve this machine, up to 64 characters (default `crisp-mcp on HOSTNAME`) |
| `CRISP_LOG` / `CRISP_LOG_FORMAT` | — | Log filter (default `info`) / `json` for JSON lines; logs go to stderr |

Nothing is required to start. Without a key, the model can still validate
drafts and read your library, and `crisp_status` says what is missing.

### Server address, TLS, and limits

`CRISP_SERVER_URL` must be an `https://` URL. Signing in sends a signed login
and receives a session token, and publishing sends your recipes, so a plain
`http://` URL would carry them unencrypted. The one exception is a server on
your own machine: `http://` is accepted when the host is exactly `localhost`,
`127.0.0.1`, or `[::1]`, with any port and path (e.g.
`http://localhost:8080`). The host is read from the parsed URL, so a
lookalike such as `http://localhost.evil.example` or
`http://localhost@evil.example` is refused. Any other scheme, a URL that does
not parse, or one with no host is refused too. `crisp-mcp` checks this when
it starts and exits with an error naming the variable; there is no override.
A public Crisp server is always reached through its TLS-terminating ingress.

Over HTTPS, `crisp-mcp` accepts TLS 1.3 only, so the server or the ingress in
front of it must offer TLS 1.3. One that stops at TLS 1.2 is refused while
connecting, and every tool call that needs the server fails; there is no
override. `crisp-mcp` offers the post-quantum hybrid key exchange
X25519MLKEM768 first, but does not require it.

Every request to the server (signing in, publishing, downloading, and
searching) must finish within 2 minutes, from connecting until the last byte
of the answer arrives. A response may be at most 64 MiB, the format's limit
on a whole `.crisp` file. A server that stalls past the timeout, or sends
more than that, fails the tool call with an error that names the operation
and the limit. An oversized answer is not read past the limit.

### Key and passphrase files

Keep the key file and the passphrase file readable only by you. On Unix,
`crisp-mcp` refuses to unlock the key when either file grants its group or
other users any read or write permission, and the error names the file and
its mode:

```bash
chmod 600 "$HOME/.config/crisp/crisp-identity.crispkey" "$HOME/.config/crisp/passphrase"
```

The mode is checked on the opened file, so a symlink is judged by the file it
points to. An inline `CRISP_KEY_PASSPHRASE` has no file to check. Signing
recipes as you is exactly what this key is for, so treat any client you give
`crisp-mcp` to as acting in your name.

### Servers that ask for a client certificate

Some private servers sit behind a gateway that asks every client for a TLS
certificate before it lets any request through. Set `CRISP_CLIENT_CERT_PATH`
and `CRISP_CLIENT_KEY_PATH`, both or neither, to the certificate your operator
gave you and its key. `crisp-mcp` presents it only to a server that asks. This
is separate from your Crisp identity: it gets you to the server, and does not
sign you in.

With `CRISP_SERVER_URL` set, `crisp-mcp` reads both files when it starts, and
exits with an error naming the variable when a file is missing or is not PEM,
when the key grants its group or other users any read or write permission, or
when the key is not the certificate's.

When the server refuses the certificate, `crisp-mcp` reads the files again and
repeats the request once, so a renewed short-lived certificate needs no
restart. If the server still refuses it, the error gives the server's reason.
A server that hangs up as it refuses can cut that reason off, most often while
a publish is still sending its recipe. `crisp-mcp` then reads the files again
but does not repeat the publish, because a lost connection does not prove that
the server never acted on it. The publish fails with a connection error: try it
again, and it presents the renewed certificate.
When a server asks for a certificate and none is set, the error says so and
names the two variables. This holds for a gateway that refuses in the TLS
handshake. One that completes the handshake and then answers with an HTTP
error, as nginx does with a 400, is reported by that status, and needs a
restart to pick up a renewed certificate.

### Servers that sign in through a provider

Some servers ask for a login at an OpenID Connect provider as well as your
key ([Private servers](deployment.md#private-servers)). `crisp-mcp` has no
browser to log in with, so you approve each machine once:

1. Sign in to the server in the web app, once, so your account is linked to
   the provider.
2. Ask the model for `crisp_status`, or for anything that uses the server. It
   answers with a code such as `BCDF-GHJK`, this machine's name, and the
   fingerprint of its device key. The code works for 15 minutes; after that,
   ask again for a new one.
3. In the web app, open *Settings → Devices* and enter the code. Check that
   the name and fingerprint shown are the ones `crisp-mcp` reported, then
   approve.

From then on `crisp-mcp` signs in by itself, for an hour at a time, with your
identity key and the device key together. It stops when you remove the device
under *Settings → Devices*, when your account is suspended, or when you have
not signed in to the web app through the provider for 30 days; signing in
there starts it again. The server's operator can change both times. Signing
out of the provider does not affect it.

The device key is a file of its own, separate from your identity key and made
the first time a server needs it. It is held to the same rule: `crisp-mcp`
makes it with mode `600` and refuses it if its group or other users can read
or write it. Do not copy it to another machine. Deleting it makes this
machine a new device that you approve again.

On a server that keeps its recipes to accounts, `crisp-mcp` also signs in to
search and download. On any other it reads without signing in.

## Tools

The tool names are a contract with `crisp-skills`. Rename a tool only together
with the skills that call it.

| Tool | What it does |
| --- | --- |
| `crisp_status` | Reports the signing identity, the library, and the server (including why it cannot be used, and the code of an approval this machine waits for), plus the course, diet, and allergen codes and unit words a draft may use. The unit words are every spelling crisp-core's unit catalogue converts, so they track the catalogue |
| `validate_recipe` | Checks a draft without saving it. Returns every problem with a JSON Pointer into the draft |
| `save_recipe` | Signs a draft and stores it in the library. With `based_on`, the save is a revision of your own recipe or a fork of someone else's, which credits the original |
| `list_recipes` | Lists the library, optionally filtered by a query |
| `get_recipe` | Reads a recipe as an editable draft, from the library or else the server, with notices about anything the draft does not show |
| `publish_recipe` | Uploads a library recipe to the server and stores the endorsed copy it returns |
| `search_server` | Searches recipes already published on the server |

A draft is a JSON object whose field names follow the format: `title`,
`yield`, `ingredients`, `steps`, `notes`, `attribution`, and so on.
Values are written the way the web app's editor accepts them:

- **Amounts** such as `1 1/2 cups`, `200 g`, `2-3 tbsp`, or `to taste`.
- **Durations** such as `1 h 30 min`.
- **Temperatures** such as `220 °C`.
- **Prose**: blank lines separate paragraphs, and `[text](https://…)` makes a
  link.

The tool schemas describe every field.

### What a draft cannot express

Editing goes `get_recipe` → change the draft → `save_recipe` with `based_on`.

**Carried over unchanged:**
- photos, the cover photo, nutrition, and recipe-level extension data;
- per-ingredient, per-step, and per-equipment photos, extension data, and
  component-recipe links, matched by `ref`, plus ingredient-index codes.
  Keep every `ref` as `get_recipe` returns it and give new ingredients and
  equipment unused ones; a step without a `ref` is new. An ingredient or
  equipment item keeps its base data only while its name is unchanged, so a
  renumbered or renamed item starts without it.

Pass the same `based_on` to `validate_recipe` that you will pass to
`save_recipe`, so the check runs against the same base. Also pass the
`revision` that `get_recipe` returned as `expected_revision`. `save_recipe`
then refuses to save over a revision made after you read the recipe, instead
of silently dropping it.

Run one `crisp-mcp` process per library directory. Saves within one process
are serialized, but two processes writing the same `CRISP_LIBRARY_DIR` (for
example, Claude Code and Claude Desktop at once) are not coordinated with
each other.

**Not carried over:**
- **Extension data on substitutes and timers.**
- **Other languages.** A draft is written in one language, and saving keeps
  only that language.
- **Formatting.** Bold, italic, and internal references are saved as plain
  text.

`get_recipe` lists each of these in its `notices` before anything is saved.

## Provenance

Researched recipes record where they came from using fields the format
already has:

| Field | Holds |
| --- | --- |
| `source` | The primary reference the recipe follows |
| `attribution` | Every source relied on, as https links, and a note that the recipe was drafted with AI-assisted research |
| `notes` | The dish's goals and its verifiable characteristics, with citations |
| step `note` | Technique tips, each with the reason it works |

## Getting recipes into the web app

Recipes are stored as ordinary `.crisp` files in `CRISP_LIBRARY_DIR`. To get
one into the web app, either:

- *Import* the file (or drag and drop it); or
- ask the model to publish it, then open it from the server.

Because the recipe is signed with your own key, edits you make in the app are
revisions of the same recipe.
