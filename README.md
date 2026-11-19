# horae2

The Rust rebuild of Horae, the always-on work queue for Subtexture.

Horae takes requests from souls (a picture to render, a clip to make, a dream
to run), does them in order, and keeps a receipt for every one. Each request is
written as a file in the soul's repo first; that file is the record and never
goes away. Horae loads it into the soul's own graph and marks it in progress,
then done.

**Status:** not running yet. The Python Horae (`repolex-ai/horae`) serves port
1217 until the switch. When horae2 replaces it, this repo becomes `horae`.

## Run

    cargo build --release
    horae start     # brings up horaed, the daemon
    horae stop      # takes it down

`horaed` is the daemon. `horae` is the command line. Settings are in
`~/.config/horae2/config.toml` (port, Iris, pand, which soul folders). The
daemon's pid file and log are in `~/.local/state/horae2/`.

## Where things live

For each soul, inside its own `.horae/` folder (git-ignored):

- `files/{id}.json` — one file per queue item. The record. Never deleted.
- `oxigraph/` — the graph, rebuilt from the files at every start.
- `spool/` — finished pictures waiting to be handed to pand.

## Routes

    GET  /health
    GET  /stores
    POST /stores/{id}/queue                  add an item
    GET  /stores/{id}/queue[?since=RFC3339]  list items
    GET  /stores/{id}/queue/{item}
    POST /stores/{id}/queue/{item}/cancel    while queued
    GET|POST /stores/{id}/sparql             read-only SPARQL

An image item: `{"process": "image", "origin": "direct", "payload": {"prompt": "..."}}`.

The vocabulary is `ontology/horae.ttl`.
