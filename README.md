# horae

Horae is a work-queue daemon for Subtexture. It keeps one queue of image and
clip render jobs per store, hands each job to a render server, delivers the
result, and keeps a record of every job.

- `horaed` is the daemon. It listens on `127.0.0.1:1220`.
- `horae` is the command line. It starts and stops the daemon and runs
  SPARQL against your queue.

## What it does

A store is one soul repository: a folder with a `.lex/repo.yml` that names a
`squad` and a `username`. Horae calls the squad the store's *org* and the
username its *store* name, so the store `example-squad/alice` has its queue at
`/horae/example-squad/alice/queue`.

For each job (a *queue item*) horaed:

1. takes the request over HTTP, or from a JSON file dropped into the store's
   `.horae/files/` folder;
2. renders it: images through the Iris render gateway (`POST /render`), clips
   through Iris's LTX image-to-video route (`/gen/ltx/...`);
3. keeps the result in `.horae/spool/`;
4. delivers it to pand (`POST /pan/{org}/{store}/media`) and marks the item
   completed.

Every item is a JSON file in `.horae/files/`. The file is the record and is
never deleted. horaed also keeps an in-memory RDF graph per store, built from
those files at start, which you can query with SPARQL.

Items that need a prompt composed first (from a conversation or a chevron), and
`dream` items, are refused when they arrive. Nothing in Horae does that work.

## Install

You need a Rust toolchain.

```sh
cargo install --path . --locked
```

This puts `horae` and `horaed` in `~/.cargo/bin`. `horae` looks for `horaed`
in the same folder as itself.

Run the tests with `cargo test`.

## Start and stop

```sh
horae daemon start      # start horaed in the background
horae daemon stop       # stop it (SIGTERM, then SIGKILL after 5 s)
horae daemon restart    # stop, then start
horae daemon status     # pid and a one-line summary of /horae/health
horae daemon status --json   # the health answer as JSON
horae daemon run        # run horaed in the foreground, logging to the terminal
```

`horae start`, `horae stop`, `horae restart` and `horae status` are short forms
of the same commands. `status` exits 1 when horaed does not answer.

## Querying your queue

Run these from inside a store folder. `horae` finds the nearest `.lex/repo.yml`
to learn which store you mean.

```sh
horae sparql 'SELECT ?item ?status WHERE { ?item horae:status ?status } LIMIT 5'
horae sparql - < query.rq          # read the query from standard input
horae query                        # list your stored queries (needs gitlexd)
horae query '<soul/Query/my-waiting-items>'  # run a stored query by its id
```

`horae query` runs only stored queries whose `service` is `horae`. For any
other service it refuses and names the tool to run it with.

See [SPARQL queries](docs/2026_12_10_HORAE_SPARQL_QUERIES.md).

## Routes

| Method | Path | Auth |
|---|---|---|
| GET | `/horae/health` | open |
| GET | `/horae/whoami` | open |
| GET | `/horae/stores` | open (`folder` shown only to readers) |
| GET | `/horae/swagger-ui/` | open |
| GET | `/horae/api-docs/openapi.json` | open |
| POST | `/horae/{org}/{store}/queue` | write: add one item, in the queue item's own shape |
| GET | `/horae/{org}/{store}/queue[?since=RFC3339]` | read |
| GET | `/horae/{org}/{store}/queue/{item}` | read |
| POST | `/horae/{org}/{store}/queue/{item}/cancel` | write |
| GET, POST | `/horae/{org}/{store}/sparql` | read |
| POST | `/horae/{org}/{store}/enqueue` | write: add an image from a render request (mode, prompt, settings); Horae sets the priority |

Details, examples and error codes: [HTTP API](docs/2026_12_10_HORAE_HTTP_API.md).

## Where things live

| Path | What |
|---|---|
| `~/.config/subtexture/horae/config.toml` | Horae's settings (optional) |
| `~/.config/subtexture/config.toml` | shared `[ports]` and `auth_mode` |
| `~/.config/subtexture/stores.toml` | store folders to serve |
| `~/.config/subtexture/identity/` | `jwks.json`, `grants.json`, `owner.json` |
| `~/.local/state/subtexture/run/horaed.pid` | pid file |
| `~/.local/state/subtexture/logs/horaed.log` | log (when started with `horae daemon start`) |
| `<store>/.horae/files/{id}.json` | one file per queue item |
| `<store>/.horae/spool/` | rendered or imported media waiting for delivery |
| `<store>/.horae/tokens/{id}` | the caller's bearer token for an unfinished item |

Add `.horae/` to each store's `.gitignore`. horaed does not do this for you.

The config and state folders follow `SUBTEXTURE_CONFIG_DIR`,
`SUBTEXTURE_STATE_DIR`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME`. See
[configuration](docs/2026_12_10_HORAE_CONFIGURATION.md).

## Documentation

- [Configuration](docs/2026_12_10_HORAE_CONFIGURATION.md)
- [HTTP API](docs/2026_12_10_HORAE_HTTP_API.md)
- [Item lifecycle](docs/2026_12_10_HORAE_ITEM_LIFECYCLE.md)
- [SPARQL queries](docs/2026_12_10_HORAE_SPARQL_QUERIES.md)
- The vocabulary: [`ontology/horae.ttl`](ontology/horae.ttl)
- The clip workflow: [`workflows/image-to-video.json`](workflows/image-to-video.json)

## Licence

Apache License 2.0. See [LICENSE](LICENSE).
