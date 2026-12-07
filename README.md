# horae

Horae, the always-on work queue for Subtexture.

Horae takes requests from souls (a picture to render, a clip to make, a dream
to run), does them in order, and keeps a receipt for every one. Each request is
written as a file in the soul's repo first; that file is the record and never
goes away. Horae loads it into the soul's own graph and marks it in progress,
then done.

## Run

    cargo install --path .   # puts horae and horaed on your PATH
    horae start     # brings up horaed, the daemon
    horae stop      # takes it down
    horae query '<id>' [name=value ...] [--json]   # runs a stored query
    horae sparql "<sparql text>" [--json]          # runs SPARQL you type

`query <name>` runs a stored query: a Query document saved in your soul or
delivered by a kit, fetched through gitlexd with its parameters filled in.
Horae runs only queries whose service is `horae`. Any other is refused, and
the refusal names `syrinx query '<id>'`. A stored query is named by its id
exactly as stored, brackets included and quoted: `horae query
'<soul/Query/recent>'`. `query` with no id lists your
stored queries. `sparql "<text>"` runs SPARQL you type (`-` reads standard
input). Both ask the queue of the soul you are standing in.

`horaed` is the daemon. `horae` is the command line.

Settings are in `~/.config/subtexture/horae/config.toml`, or
`$SUBTEXTURE_CONFIG_DIR/horae/config.toml`. A standalone install with no
`~/.config/subtexture/` uses `~/.config/horae/config.toml`. With no file at all,
horaed runs on its defaults: port 1220, Iris at 127.0.0.1:1215, pand at
127.0.0.1:7401, Syrinx at 127.0.0.1:7405, delivery to pand on. The souls it
serves come from Syrinx (`GET /squad`).

The pid file is in `~/.local/state/subtexture/run/` and the log in
`~/.local/state/subtexture/logs/` (standalone: both in `~/.local/state/horae/`).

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
    POST /horae/{org}/{store}/enqueue                  the body coquette sends

A request may also be filed with no daemon running: write `{id}.json` into the
soul's `.horae/files/` (temp file, then rename). horaed takes it within 2 seconds.

An image item: `{"process": "image", "origin": "direct", "payload": {"prompt": "..."}}`.

The vocabulary is `ontology/horae.ttl`.

## What a clip request carries

A clip request names its start still by Pan id; it does not carry a picture.
horaed reads the still from Pan, uploads it to the clip server as it is, and
posts the image-to-video workflow `workflows/image-to-video.json` (ComfyUI API
format) with four inputs set and nothing else changed:

| Node | Input | Set to |
|---|---|---|
| `405:376` | `value` | the request's prompt, verbatim |
| `i1` | `image` | the uploaded still's name |
| `405:339` | `noise_seed` | the request's seed, 42 when none is sent |
| `409` | `aspect_ratio` | the LTX ratio nearest the still's shape (1:1, 2:3, 3:2, 3:4, 4:3, 9:16, 16:9, 21:9) |

The workflow sizes and centre-crops the still itself, in both of its stages,
and holds every other value (12 seconds, 2.1 megapixels, strength 0.8,
img_compression 35, 24 fps). Workflow files live in `workflows/`, one
standard file per kind of work, named for what it does.

When the clip is in Pan, horaed sets its `renderPrompt`, and adds
`relatedToId <pan/Video/{clip}>` to the start still, so the still names the
clips made from it as the clip names its still.

POST `/horae/{org}/{store}/queue` with `"process": "clip"` and a payload of:

| Field | Type | What it is |
|---|---|---|
| `prompt` | text, required | The motion prompt, sent to LTX verbatim. |
| `startImage` | text, required | The start still in Pan: a bare id (`gtoquhei`) or `<pan/Image/gtoquhei>`. |
| `seed` | integer, optional | The noise seed; 42 when not sent. |
| `setId` | text, optional | The Pan VideoSet the clip joins. |

```json
{"process": "clip", "payload": {
  "prompt": "She turns toward the window. The camera is fixed.",
  "startImage": "<pan/Image/gtoquhei>", "seed": 42, "setId": "my-film"}}
```

The full interface is in horaed's Swagger (see Interface spec).
