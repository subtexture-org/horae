# Horae configuration

horaed runs with no configuration at all. Every setting has a default.

## Files

| File | Read by | What it holds |
|---|---|---|
| `~/.config/subtexture/horae/config.toml` | `horaed`, `horae` | Horae's own settings |
| `~/.config/subtexture/config.toml` | `horaed`, `horae` | shared `[ports]` and `auth_mode` |
| `~/.config/subtexture/stores.toml` | `horaed` | store folders to serve |
| `~/.config/subtexture/identity/jwks.json` | `horaed` | public keys for checking tokens |
| `~/.config/subtexture/identity/grants.json` | `horaed` | service grants and their scopes |
| `~/.config/subtexture/identity/owner.json` | `horaed` | the machine's owner |

horaed reads `horae/config.toml` once, at start. Restart it after a change.
`auth_mode` is read again every few seconds, so a mode change takes hold
without a restart.

## Folder overrides

The paths above are resolved the same way by every Subtexture daemon:

| Variable | Effect |
|---|---|
| `SUBTEXTURE_CONFIG_DIR` | replaces `~/.config/subtexture` |
| `XDG_CONFIG_HOME` | config folder becomes `$XDG_CONFIG_HOME/subtexture` (when `SUBTEXTURE_CONFIG_DIR` is not set) |
| `SUBTEXTURE_STATE_DIR` | replaces `~/.local/state/subtexture` |
| `XDG_STATE_HOME` | state folder becomes `$XDG_STATE_HOME/subtexture` (when `SUBTEXTURE_STATE_DIR` is not set) |
| `SUBTEXTURE_IDENTITY_DIR` | replaces the `identity/` folder |

If no `identity/` folder exists under the config folder but `~/.lex/identity`
does, that one is used.

State files:

| File | What |
|---|---|
| `~/.local/state/subtexture/run/horaed.pid` | pid file, written by `horae daemon start` and `horae daemon run` |
| `~/.local/state/subtexture/logs/horaed.log` | log, appended to by `horae daemon start` |

## `horae/config.toml`

All keys are optional and top-level.

| Key | Type | Default | What it does |
|---|---|---|---|
| `port` | integer | `7405` | The HTTP port. horaed always binds `127.0.0.1`. |
| `render_url` | string | `"http://127.0.0.1:7406"` | The Iris render gateway. Images go to `{render_url}/render`, clips to `{render_url}/gen/ltx/...`. |
| `pan_url` | string | `"http://127.0.0.1:7403"` | pand, where finished media is delivered and start images are read from. |
| `syrinx_url` | string | `"http://127.0.0.1:7400"` | Syrinx. horaed reads `GET {syrinx_url}/squad` to learn more store folders. |
| `deliver` | boolean | `true` | Deliver finished media to pand. When `false`, no delivery threads run and items wait at step `deliver` with their files in `.horae/spool/`. |
| `max_attempts` | integer | `3` | Failed attempts before an item stops at `failed`. Bounces do not count. |
| `image_workers` | integer | `1` | krea2 image render threads. `0` is treated as `1`. |
| `cloud_models` | table | empty | Cloud image models accepted beside krea2, each mapped to the Arke kind that serves it, e.g. `"qwen-image-3.0-pro" = "qwencloud"`. A request naming any other model is refused. |
| `sizes` | table | empty | Per model, the pixels it renders for each aspect ratio a caller may name: `[sizes."<model>"]` with `"4:5" = "1664x2048"` and so on. Keys are 1:1, 2:3, 3:2, 3:4, 4:3, 4:5, 5:4, 9:16, 16:9; values are `"<width>x<height>"` for every model. Anything else stops horaed at start. |
| `cloud_image_workers` | integer | `2` | Cloud image render threads, separate from the krea2 ones, so cloud renders never wait behind krea2 work. None run while `cloud_models` is empty. |
| `clip_workers` | integer | `8` | The most clips on the clip servers at once. `0` is treated as `1`. See below. |
| `clip_timeout_secs` | integer | `600` | Seconds a clip may spend rendering before it is interrupted. Time spent waiting in the server's own queue does not count. A timeout uses one attempt. |
| `identity` | string | `"subtexture"` | `"subtexture"` checks bearer tokens against `identity/jwks.json`. `"off"` ignores every `Authorization` header. Any other value stops horaed at start. |

**Unknown keys are an error.** A misspelled key, or a file that is not valid
TOML, stops horaed at start with a message naming the file. It never falls
back to defaults quietly.

`clip_workers` is a ceiling. The number of clips actually in flight is the
smaller of `clip_workers` and two per clip server that Iris reports as up
(`GET {render_url}/gen/ltx`, asked at most every 30 seconds). When Iris does
not answer, horaed assumes one server.

With `identity = "off"` and `auth_mode = "enforced"`, every store route answers
401, because no caller can be identified.

Example:

```toml
port = 7405
render_url = "http://127.0.0.1:7406"
pan_url = "http://127.0.0.1:7403"
deliver = true
max_attempts = 3
image_workers = 1
cloud_image_workers = 2
clip_workers = 8
clip_timeout_secs = 600
identity = "subtexture"

[cloud_models]
"qwen-image-3.0-pro" = "qwencloud"
"gemini-3-pro-image" = "gemini"

[sizes.krea2]
"1:1" = "1856x1856"
"4:5" = "1664x2048"
"5:4" = "2048x1664"

[sizes."qwen-image-3.0-pro"]
"1:1" = "2048x2048"
"4:5" = "1792x2304"
"5:4" = "2304x1792"

[sizes."gemini-3-pro-image"]
"1:1" = "2048x2048"
"4:5" = "1792x2304"
"5:4" = "2304x1792"
```

A caller names an aspect ratio (`aspect` on `/enqueue`, `payload.aspect` on
`/queue`); horaed refuses one the model has no size for, naming the ones it
takes. Gemini models are configured in pixels like the rest; horaed sends
Gemini the matching ratio and a size tier: 2K when the configured long side is
over 1600 pixels, else 1K (a model that refuses 2K, such as
`gemini-3.1-flash-lite-image`, is configured at 1K sizes). The aspect turns into a size when the item renders, so a size
changed here applies to work already waiting. Work that carries its own width
and height, and no aspect, renders at those. `GET /horae/image-models` lists what
is configured.

A cloud render goes through Iris to Arke, which adds the API key: horaed
submits `{render_url}/gen/{kind}/pick/...`, polls the task, and downloads the
result links itself. horaed speaks two kinds: `qwencloud` (submit a task, poll it, download the
results) and `gemini` (one `generateContent` call per picture, returned
inline). Gemini takes a shape rather than a pixel size: the nearest of its
aspect ratios to the requested width and height is sent (1:1 when none is
asked), at the tier the configured size calls for. Gemini pictures come back as JPEG at Gemini's
own pixel counts for that ratio. A cloud render may take up to 10 minutes. Sizes are sent as asked; a size or count a model
refuses comes back as a failed task naming the reason.

Qwen Cloud can rewrite a prompt with its own language model before drawing
(`prompt_extend`). horaed turns that off, so a picture is drawn from the prompt
as written; an item whose `settings` carry `"prompt_extend": true` asks for the
rewrite. When the service reports the prompt it drew from, horaed keeps it on
the item as `drawnFromPrompt`.
Wan 2.7 also reasons over a text-only prompt before drawing (`thinking_mode`,
on by default at Qwen Cloud) and reports nothing of what it made of the
prompt. horaed turns it off for the `wan2.7` models; an item's `settings` may
set `"thinking_mode": true` to ask for it.

## Shared `config.toml`

horaed reads two things from Subtexture's shared `config.toml`.

**`[ports]`** fills in addresses that `horae/config.toml` leaves out:

| `[ports]` key | Fills in |
|---|---|
| `horae` | `port` |
| `iris` | `render_url` as `http://127.0.0.1:{iris}` |
| `pan` | `pan_url` as `http://127.0.0.1:{pan}` |
| `syrinx` | `syrinx_url` as `http://127.0.0.1:{syrinx}` |
| `gitlex` (or `git-lex`) | the gitlexd address `horae query` uses |

The order is: `horae/config.toml`, then `[ports]`, then the built-in default.
A shared `config.toml` that cannot be read or parsed is ignored for ports.

**`auth_mode`** (top-level) sets who may use the store routes:

| Value | Meaning |
|---|---|
| `"permissive"` | A request with no token is allowed. A token that is sent must be valid, and may change only its own store. |
| `"enforced"` | Every read and every change needs a token. |

The environment variable `SUBTEXTURE_AUTH_MODE` wins over the file. With
neither set, or with no `config.toml`, the mode is `permissive`. A value that
is not one of the two words, or is not quoted, makes horaed run `enforced`
until it is fixed. The [HTTP API](http-api.md) has the full
rules.

```toml
auth_mode = "permissive"

[ports]
horae = 7405
iris = 7406
pan = 7403
syrinx = 7400
gitlex = 7401
```

## `stores.toml`

Lists store folders for horaed to serve. Both forms work:

```toml
stores = ["~/souls/alice", "/srv/souls/bob"]
```

```toml
[[stores]]
path = "~/souls/alice"

[[stores]]
folder = "/srv/souls/bob"
```

A leading `~/` is expanded. A path ending in `.pan` is taken as its parent
folder. Paths that do not exist are skipped. Other keys in a `[[stores]]`
table are ignored.

horaed also asks Syrinx (`GET {syrinx_url}/squad`) for store folders: every 5
seconds until Syrinx first answers, then every minute. It reads the `folder`
of each entry in the `squad` array. `stores.toml` is read again on the same
schedule. horaed starts and serves whether or not Syrinx is up.

A folder is served only when its `.lex/repo.yml` has `genesis_sha`, `squad` and
`username`. Two folders with the same `genesis_sha`, or the same
`squad`/`username`, are not both served: the second one is refused and logged.
A store, once opened, stays open until horaed stops.

## Per-store access: `.lex/repo.yml`

Who may read a store's queue in `enforced` mode is set in the store's own
`.lex/repo.yml`:

```yaml
squad: example-squad
username: alice
genesis_sha: 0123456789abcdef0123456789abcdef01234567
visibility: shared
readable_by:
  - https://subtexture.org/example-squad
  - https://subtexture.org/other-squad/bob/soul/Soul/bob
```

- `visibility` is `private` (the default), `shared` or `public`. An unknown
  word is treated as `private`. It may also sit under an `access:` block.
- `readable_by` (or `readableBy`) lists who may read when the visibility is
  `shared`: a caller's subject address (the `sub` in their token), or a squad
  address `https://subtexture.org/{squad}` that admits every caller in that squad.
  A block list, an inline `[a, b]` list, or one value. A relative value is read
  against the store's base address.

These are read when the store is opened, so restart horaed after changing them.

## Command line environment

| Variable | Used by | Default |
|---|---|---|
| `HORAED_URL` | `horae status`, `horae sparql`, `horae query` | `http://127.0.0.1:{port}` with `port` from the config |
| `HORAE_TOKEN` | `horae sparql`, `horae query` | the output of `git lex identity token` |
| `GITLEXD_URL` | `horae query` | `http://127.0.0.1:{gitlex}` from `[ports]`, else `http://127.0.0.1:7401` |

## Outbound tokens

When horaed calls Iris, pand or Syrinx, it sends a service token from
`git lex identity token --service horaed`. The token is kept in memory for ten
minutes and minted again once after a 401. When no grant exists, horaed sends
no token.
