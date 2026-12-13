# dev.hx

A [Helix](https://helix-editor.com) plugin that integrates with your project's [Dev Container](https://containers.dev).

![dev.hx demo](.github/assets/demo.gif)

## Installation and Plugin Registration

dev.hx requires [Helix's Steel fork](https://github.com/mattwparas/helix), by `mattwparas`, and **Docker**. It may work with other container runtimes such as Podman, but this hasn't been tested.

### From Registry

_TBD_

### From Source

```sh
git clone https://github.com/flpereir/dev.hx.git
cd dev.hx
forge install
```

### Registration

Add the following to your `init.scm`:

```scheme
(require "devcontainer-hx/devcontainer.scm")

;; Optional: settings (these are the defaults; see Configuration below)
(devcontainer-configure! #:on-open 'toast
                         #:default-action 'ask
                         #:shell-key #\\
                         #:notifications #t
                         #:container-exclude '()
                         #:ssh-agent #t
                         #:git-credentials #t)

;; Optional: Space x keybindings (see Keybindings below)
(devcontainer-keymap!)
```

The first time you open a container, dev.hx builds the editor that runs inside containers
(Helix and Steel at the same revisions as this plugin, plus the plugin itself). That takes 10–20 minutes, once per
machine. The result is a Docker volume that every container mounts read-only, so nothing is
installed into your project's image and later containers open in seconds. After a plugin update,
the new editor is built (about 100 s) and added to the same volume, next to the previous ones. Your
containers keep everything you installed in them: they switch to the new editor the next time you
open them.

## Usage

| Command | Function |
| --- | --- |
| `:devcontainer-reopen` | Open the project's container (Attach / Rebuild / Rebuild without cache) and run its editor here. |
| `:devcontainer-shell` or `Ctrl+\` | Show or hide a shell in the container, docked at the bottom. |
| `:devcontainer-rebuild` | Inside the container editor: quit and rebuild the container. |
| `:devcontainer-reopen-local` | Inside the container editor: go back to the host editor. |
| `:devcontainer-status` | Show plugin status information. |
| `:devcontainer-log` | Open the log of the last container start (build output, lifecycle commands). |
| `:devcontainer-config` | Open the project's `devcontainer.json`. |

Every time you enter, the container editor gets your `config.toml`, `languages.toml`,
current theme, `init.scm`/`helix.scm` and your Steel plugins, so it works like your
host editor. Plugins with native libraries are skipped, because they were built for the
host. **Language servers come from the container image.**

Your host's SSH agent is forwarded too, so `git push`, `git fetch` and `ssh` work in the container
with your keys, which never leave the host. In the container, `SSH_AUTH_SOCK` points to a socket
that only the container user can open. The agent is relayed through `docker exec`, so this
also works with Docker Desktop and with containers you opened before. It's in place before
the lifecycle commands run, so `postCreateCommand` can clone private repositories.
`:devcontainer-status` says whether it's on. Anything running in the container can ask
your agent to sign while the host editor runs, the same as with `ssh -A`. Turn it off with
`#:ssh-agent #f`.

Git works with your identity and your HTTPS credentials. Commits made in the container use the
`user.name` and `user.email` your host's git uses for the project. When git in the container needs a
password or token for an HTTPS remote, it asks your host's git, so whatever stores your
credentials on the host (`cache`, `store`, a keyring) answers. If the host has nothing stored,
git asks in the container's terminal, and what you enter is saved on the host the same way a
host login would be. The container's own git config is touched only to add the helper
`/opt/hx-steel/bin/dc-git-credential`. As with the agent, anything in the container can ask for
your stored credentials while the host editor runs; turn this off with `#:git-credentials #f`.

Opening a workspace runs its Dockerfile and lifecycle commands. The first time, the reopen
menu warns about this. **Choosing an action marks the workspace as trusted.**

## Keybindings

The `:devcontainer-*` commands can also be bound under `Space x` ("exec in container").
`(devcontainer-keymap!)` in `init.scm` binds them on the host, and the container editor gets
the same keys:

| Keys | Command |
| --- | --- |
| `Space x o` | `:devcontainer-reopen` |
| `Space x s` | `:devcontainer-shell` |
| `Space x r` | `:devcontainer-rebuild` |
| `Space x l` | `:devcontainer-reopen-local` |
| `Space x i` | `:devcontainer-status` |
| `Space x g` | `:devcontainer-log` |
| `Space x c` | `:devcontainer-config` |

Use another key under `Space` with `(devcontainer-keymap! #:prefix "d")`. To bind a single
command yourself:

```scheme
(require "helix/keymaps.scm")
(keymap (global) (normal (C-o ":devcontainer-reopen")))
```

## Configuration

`devcontainer-configure!` takes these optional keyword arguments:

| Option | Default | Values |
| --- | --- | --- |
| `#:on-open` | `'toast` | What happens when Helix starts in a folder with a Dev Container: `'toast` (a pop-up hint), `'ask` (open the reopen menu), `'nothing`. |
| `#:default-action` | `'ask` | `'ask` shows the reopen menu, `'attach` skips it for trusted workspaces. |
| `#:shell-key` | `#\\` | The key used with Ctrl to toggle the shell pane. It also works while the container editor has focus. With the default, the plugin binds `Ctrl+\` on the host too. |
| `#:notifications` | `#t` | Show pop-up notifications (`#f`: status-line messages only). |
| `#:container-exclude` | `'()` | Plugins (cog names, e.g. `'("xit")`) not to copy into the container. Their `require` lines in the copied `init.scm` are commented out. |
| `#:git-credentials` | `#t` | Answer the container's git credential requests (HTTPS remotes) with your host's git. Your git identity is passed in either way. |
| `#:ssh-agent` | `#t` | Forward the host's SSH agent (`$SSH_AUTH_SOCK`) into the container. Applies the next time you open the container. |

## Supported devcontainer.json

dev.hx implements a subset of the Dev Container [spec](https://containers.dev/implementors/json_reference/).

**Limitations:**
* **Features and Docker Compose aren't supported** and are refused with a message. Install
  tools in your Dockerfile instead.
* **Ports aren't forwarded:** `forwardPorts`/`appPort` are ignored; use
  `"runArgs": ["-p", "8000:8000"]`.
* `customizations`, `hostRequirements`, `shutdownAction` and `waitFor` are ignored.
* **Images need glibc 2.31 or newer** (Debian 11+, Ubuntu 20.04+); Alpine images can't run
  the container editor.
* Tested on Linux x86_64 with Docker.

## Dependencies

- [Helix Steel fork](https://github.com/mattwparas/helix)
- [Steel](https://github.com/mattwparas/steel)
- [notify.hx](https://github.com/chuwy/notify.hx)
- [Docker](https://www.docker.com/)

## AI Disclosure

This plugin was developed with the help of Claude Opus 5.5. I took a liking to Helix but really needed a simple integration with Dev Containers. Claude did essentially all of the coding, with only a few design decisions on my part. I'm making it available in case anyone else is looking for the same integration in Helix.

## License

[MIT](LICENSE)
