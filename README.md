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

`horaed` is the daemon. `horae` is the command line. The daemon's pid file and
log live in `~/.local/state/horae2/`.

The vocabulary lives in `ontology/horae.ttl`.
