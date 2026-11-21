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

## Interface spec

horaed serves its own Swagger, like pand: browse `http://127.0.0.1:1220/horae/swagger-ui/`,
or fetch the OpenAPI document at `/horae/api-docs/openapi.json`. It lists every route, what each
takes (including the image and clip payloads) and what each answers.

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

## What a clip request carries

horaed makes a clip from the request's values and nothing else. It does not
resize, crop or measure the start still, and it fills in no value of its own:
a request missing any field below is refused at the door, naming the field.
The producer (coquette or any other client) decides every one of them.

POST `/horae/{org}/{store}/queue` with `"process": "clip"` and a payload of:

| Field | Type | What it is |
|---|---|---|
| `prompt` | text | The motion prompt, sent to LTX verbatim. |
| `startImage` | text | The start still in Pan: a bare id (`gtoquhei`) or `<pan/Image/gtoquhei>`. horaed uploads it unchanged; send a still in the clip's ratio, since LTX's workflow centre-crops anything else to it. |
| `aspectRatio` | text | One of the ratios LTX's workflow sizes correctly: `1:1`, `2:3`, `3:2`, `3:4`, `4:3`, `9:16`, `16:9`, `21:9`. Anything else is refused. |
| `megapixels` | number | The clip's size. The workflow's ResolutionSelector turns ratio and megapixels into width and height. |
| `seconds` | integer | Clip length. |
| `seed` | integer | The noise seed. |
| `strength` | number | How strongly the still holds the clip, 0 to 1 (LTX's image-to-video strength). |
| `imgCompression` | integer | LTX's still preprocessing compression (`LTXVPreprocess` img_compression). |
| `setId` | text, optional | The Pan VideoSet the clip joins. |

Example:

```json
{"process": "clip", "payload": {
  "prompt": "She turns toward the window. The camera is fixed.",
  "startImage": "<pan/Image/gtoquhei>",
  "aspectRatio": "3:4", "megapixels": 2.1, "seconds": 12,
  "seed": 216, "strength": 0.8, "imgCompression": 35,
  "setId": "my-film"}}
```

The values in the example are the ones Selkie's scripts used; they are an
example, not defaults.
