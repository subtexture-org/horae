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

The Subtexture Standard's shape, `/{app}/{org}/{store}/...`: org is the soul's
squad and store its username, from `.lex/repo.yml`. A soul without both is not
served.

    GET  /horae/health
    GET  /horae/whoami                                 who horaed takes the caller to be
    GET  /horae/stores                                 org, store, base, folder, as_of
    POST /horae/{org}/{store}/queue                    add an item
    GET  /horae/{org}/{store}/queue[?since=RFC3339]    list items
    GET  /horae/{org}/{store}/queue/{item}
    POST /horae/{org}/{store}/queue/{item}/cancel      while queued
    GET|POST /horae/{org}/{store}/sparql               read-only SPARQL, through calamus
    POST /horae/{org}/{store}/enqueue                  the Python Horae's request body

A request may also be filed with no daemon running: write `{id}.json` into the
soul's `.horae/files/` (temp file, then rename). horaed takes it within 2 seconds.

An image item: `{"process": "image", "origin": "direct", "payload": {"prompt": "..."}}`.

The vocabulary is `ontology/horae.ttl`.
