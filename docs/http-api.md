# Horae HTTP API

horaed listens on `http://127.0.0.1:7405` (see
[configuration](configuration.md) to change the port). It
binds the loopback address only.

The same interface is served as OpenAPI at `/horae/api-docs/openapi.json` and
as Swagger UI at `/horae/swagger-ui/`.

Store routes have the shape `/horae/{org}/{store}/...`. `org` is the store's
`squad` and `store` its `username`, both from the store folder's
`.lex/repo.yml`. The examples use the store `example-squad/alice`.

Every error body from Horae itself is JSON. The queue routes answer
`{"error": "..."}`. The enqueue route answers `{"error": "<code>", "detail": "..."}`.

## Routes

| Method | Path | Needs |
|---|---|---|
| GET | [`/horae/health`](#get-horaehealth) | nothing |
| GET | [`/horae/whoami`](#get-horaewhoami) | nothing |
| GET | [`/horae/stores`](#get-horaestores) | nothing |
| GET | [`/horae/models`](#get-horaemodels) | nothing |
| GET | `/horae/swagger-ui/` | nothing |
| GET | `/horae/api-docs/openapi.json` | nothing |
| POST | [`/horae/{org}/{store}/queue`](#post-horaeorgstorequeue) | write |
| GET | [`/horae/{org}/{store}/queue`](#get-horaeorgstorequeue) | read |
| GET | [`/horae/{org}/{store}/queue/{item}`](#get-horaeorgstorequeueitem) | read |
| POST | [`/horae/{org}/{store}/queue/{item}/cancel`](#post-horaeorgstorequeueitemcancel) | write |
| GET, POST | [`/horae/{org}/{store}/sparql`](#get-or-post-horaeorgstoresparql) | read |
| POST | [`/horae/{org}/{store}/enqueue`](#post-horaeorgstoreenqueue) | write |

Request bodies may be up to 96 MB.

## Authentication

Send a token as `Authorization: Bearer <token>`. Tokens are JWTs checked
against the host's `identity/jwks.json`, `grants.json` and `owner.json`.

Every request passes one check before its route runs:

- No `Authorization` header: the caller is unknown. The request goes on.
- A token that checks out: the caller is known. The request goes on.
- A header that is not `Bearer <token>`, or a token that does not check out:
  **401** on every route, open ones included, with
  `WWW-Authenticate: Bearer realm="subtexture", error="invalid_token", error_description="..."`.

With `identity = "off"` in the config, headers are not read and every caller is
unknown.

Then each store route asks whether this caller may **read** or **write** the
store. The answer depends on the auth mode (`auth_mode` in Subtexture's
`config.toml`, or `SUBTEXTURE_AUTH_MODE`).

### `permissive`

- **Read:** always allowed.
- **Write:** allowed with no token. With a token, only the store's owner or the
  machine's owner may write, and a service token must carry `horae:write`.

### `enforced`

- **Read:** a token is needed unless the store's visibility is `public`. The
  store's owner and the machine's owner may read. When the visibility is
  `shared`, so may anyone named in `readable_by`, or anyone in a squad named
  there.
- **Write:** a token is needed. Only the store's owner or the machine's owner
  may write.

### Service tokens

A token issued to a service acting for someone under a grant must carry the
scope word for what it does:

| Need | Scope |
|---|---|
| read (list, one item, SPARQL) | `horae:read` |
| write (add, cancel, enqueue) | `horae:write` |

A token for someone acting for themselves needs no scope.

### Refusals

| Code | When | `WWW-Authenticate` |
|---|---|---|
| 401 | no token where one is needed | `Bearer realm="subtexture"` |
| 403 | the caller may not do this to this store | none |
| 403 | a service token lacks the scope | `Bearer realm="subtexture", error="insufficient_scope", scope="horae:read"` (or `horae:write`) |

### The open routes

`/horae/health`, `/horae/whoami`, `/horae/stores`, `/horae/swagger-ui/` and
`/horae/api-docs/openapi.json` need no token in either mode. `/horae/stores`
shows each store's `folder` only to callers who may read that store.

## GET /horae/health

The daemon's state. Answered from memory, so it never waits on a render
server.

```sh
curl -s http://127.0.0.1:7405/horae/health
```

```json
{
  "ok": true,
  "service": "horaed",
  "version": "0.0.1",
  "port": 7405,
  "started": "2030-01-01T09:00:00-08:00",
  "startedAt": "2030-01-01T09:00:00-08:00",
  "authMode": "permissive",
  "wouldRefuse": 0,
  "oldestWaitingSecs": 42,
  "upstreamLastAnswer": {
    "irisRender": { "at": "2030-01-01T09:10:00-08:00", "ok": true, "detail": null },
    "irisClips": { "at": "2030-01-01T09:10:05-08:00", "ok": true, "available": 1, "known": 2 }
  },
  "images": {
    "queued": 3,
    "queuedByStep": { "deliver": 1, "render": 2 },
    "lastCompleted": "2030-01-01T09:09:30-08:00",
    "last2h": {
      "rendered": 5, "completed": 4, "failed": 0, "meanRenderMs": 21000,
      "buckets": [
        { "start": "2030-01-01T15:15:00+00:00", "rendered": 0, "completed": 0, "failed": 0, "meanRenderMs": null }
      ]
    }
  },
  "clips": {
    "queued": 0,
    "queuedByStep": {},
    "lastCompleted": null,
    "last2h": { "rendered": 0, "completed": 0, "failed": 0, "meanRenderMs": null, "buckets": [] }
  },
  "last2h": {
    "bucketSeconds": 300,
    "bucketStartEpoch": 1893517200,
    "processed": 4,
    "failed": 0,
    "processedBuckets": [0, 0, 1],
    "failedBuckets": [0, 0, 0],
    "meanMs": 21000,
    "byKind": { "images": { "...": "same shape" }, "clips": { "...": "same shape" } }
  },
  "imageServers": {
    "note": "Iris does not list picture servers; this is the last answer a render got",
    "lastAnswer": { "at": "2030-01-01T09:10:00-08:00", "ok": true, "detail": null }
  },
  "clipServers": {
    "available": 1,
    "up": ["clip-server-1"],
    "known": ["clip-server-1", "clip-server-2"],
    "asOf": "2030-01-01T09:10:05-08:00",
    "source": "Iris GET /gen/ltx"
  },
  "stores": [
    { "org": "example-squad", "store": "alice", "counts": { "completed": 12, "queued": 3 } }
  ]
}
```

Bucket lists are shortened here. Each holds 24 five-minute buckets, oldest
first.

| Field | Meaning |
|---|---|
| `ok` | Always `true` when horaed answers. |
| `service`, `version`, `port` | `"horaed"`, the crate version, the port it listens on. |
| `started`, `startedAt` | When this horaed started (RFC 3339). Same value. |
| `authMode` | `"permissive"` or `"enforced"`. |
| `wouldRefuse` | Store requests let through in permissive mode that enforced mode would have refused, since start. |
| `oldestWaitingSecs` | Age of the oldest `queued` or `running` item at step `render` or `deliver`, in seconds. Items at step `compose` are left out. `null` when none. |
| `upstreamLastAnswer.irisRender` | The last answer an image render got: `{at, ok, detail}`. `null` until the first render since start. |
| `upstreamLastAnswer.irisClips` | `at` (when Iris was last asked about clip servers), `ok` (at least one up), `available`, `known`. |
| `images`, `clips` | Per process: `queued` (queued or running, all steps), `queuedByStep`, `lastCompleted` (when the last item landed in pand), and `last2h`. |
| `images.last2h`, `clips.last2h` | Totals of `rendered`, `completed`, `failed` and `meanRenderMs` over the last two hours, and 24 `buckets` with a `start` each. |
| `last2h` | Both processes together: `bucketSeconds` (300), `bucketStartEpoch`, `processed` (items that landed in pand), `failed`, `processedBuckets`, `failedBuckets`, `meanMs`, and the same per kind under `byKind`. |
| `imageServers` | Iris does not list picture servers, so this is the last answer a render got. |
| `clipServers` | From Iris `GET /gen/ltx`: `available`, `up`, `known`, `asOf`, and `source` (which says whether Iris has been asked yet and whether it answered). |
| `stores` | Each store's item counts by status. A status with no items is left out. |

All counts in `last2h` are kept in memory and start from zero when horaed
starts. `queuedByStep` may show `"none"` for an item with no step.

## GET /horae/whoami

Who horaed takes the caller to be.

```sh
curl -s http://127.0.0.1:7405/horae/whoami -H "Authorization: Bearer $TOKEN"
```

```json
{ "identity": "subtexture", "caller": "https://subtexture.org/example-squad/alice/soul/Soul/alice", "actor": null }
```

`identity` is `"subtexture"` or `"off"`. `caller` is the token's subject, or
`null` with no token. `actor` names the service acting for the caller, when the
token is a service token.

## GET /horae/stores

Every store this horaed serves.

```sh
curl -s http://127.0.0.1:7405/horae/stores
```

```json
[
  {
    "org": "example-squad",
    "store": "alice",
    "base": "https://subtexture.org/example-squad/alice/",
    "folder": "/home/example/souls/alice",
    "as_of": { "loaded": "2030-01-01T09:00:00-08:00", "items": 15 },
    "graphs": [
      {
        "graph": "https://subtexture.org/example-squad/alice/horae/NamedGraph/horae",
        "kind": "queue",
        "owner": "https://subtexture.org/example-squad/alice/soul/Soul/alice",
        "visibility": "private"
      }
    ]
  }
]
```

- `base` is the store's address space, `https://subtexture.org/{org}/{store}/`.
- `folder` is present only when this caller may read the store.
- `as_of.loaded` is when the store was opened. `as_of.items` is how many items
  it holds now.
- `graphs` describes the store's one queue graph. A graph descriptor carries
  `readableBy` when the visibility is `shared` and readers are listed.

## GET /horae/models

The image models this horaed accepts and the aspects a caller may name, from
its config (`cloud_models` and `sizes`). Open, like health.

```json
{
  "default": "krea2",
  "models": ["krea2", "gemini-3-pro-image", "qwen-image-3.0-pro"],
  "aspects": ["landscape", "portrait", "square"],
  "sizes": {
    "krea2": { "landscape": "2048x1664", "portrait": "1664x2048", "square": "1856x1856" },
    "gemini-3-pro-image": { "landscape": "5:4", "portrait": "4:5", "square": "1:1" },
    "qwen-image-3.0-pro": { "landscape": "2304x1792", "portrait": "1792x2304", "square": "2048x2048" }
  }
}
```

`models` lists the default first. `aspects` is every aspect any model
accepts; `sizes` says which each model has. A model with no sizes configured
takes no aspect.

## The queue item

Every queue route answers items in this shape. It is also exactly what the
item's file in `.horae/files/{id}.json` holds.

```json
{
  "id": "abc12345wxyz",
  "title": "lighthouse",
  "createdDate": "2030-01-01T09:00:00-08:00",
  "updatedDate": "2030-01-01T09:00:00-08:00",
  "process": "image",
  "origin": "direct",
  "status": "queued",
  "step": "render",
  "priority": 1,
  "attempts": 0,
  "payload": { "prompt": "a lighthouse at dusk, wide shot" }
}
```

| Field | Type | Notes |
|---|---|---|
| `id` | string | 12 lowercase letters and digits, made by horaed. |
| `title`, `description` | string | Optional. Left out when not set. |
| `createdDate`, `updatedDate` | RFC 3339 | `updatedDate` changes on every change. |
| `relatedToId` | array of string | Links, such as `pan/Image/{id}` once delivered. Left out when empty. |
| `process` | `image`, `clip`, `dream` | `dream` is refused when an item arrives. |
| `origin` | `direct`, `conversational`, `chevron`, `import` | How the item came in. Defaults to `direct`. |
| `status` | `queued`, `running`, `completed`, `failed`, `cancelled` | |
| `step` | `compose`, `render`, `deliver` | Where the item waits or works. Left out once completed. |
| `priority` | integer | Lower runs first. Default `1`. |
| `claimedDate`, `claimedBy` | | Present only while `running`. `claimedBy` names the worker thread, such as `image/1` or `clip/deliver`. |
| `attempts` | integer | Failed attempts so far. |
| `lastError` | string | The last failure or bounce, verbatim. Cleared after a step succeeds. |
| `payload` | object | The work itself, plus what horaed records as it goes. |

See [item lifecycle](item-lifecycle.md) for what each status
and step means.

## POST /horae/{org}/{store}/queue

Add an item. Needs **write**.

Body (JSON, `Content-Type: application/json`):

| Field | Required | Notes |
|---|---|---|
| `process` | yes | `image` or `clip`. `dream` is refused. |
| `origin` | no | `direct` (default), `conversational`, `chevron` or `import`. |
| `title`, `description` | no | Text. |
| `priority` | no | Integer, default `1`. Lower runs first. |
| `relatedToId` | no | Array of addresses, such as `copia/Moment/abc12345`. |
| `payload` | no | A JSON object. See below. |

Unknown top-level fields are ignored.

### Image payload

| Key | Required | Notes |
|---|---|---|
| `prompt` | yes | Sent to the render server as written. |
| `settings` | no | Render settings passed to Iris `/render` as they are (sdapi txt2img fields such as `width`, `height`, `steps`, `cfg_scale`, `seed`, `sampler_name`, `batch_size`, `n_iter`). |
| `imageCount` | no | 1 to 4. A larger number is taken as 4. Without it, the count is `batch_size` × `n_iter` from `settings`, and more than 4 fails the attempt. |
| `momentId` | no | 1 to 64 of `a-z0-9`. Names the pictures' Moment. Defaults to the item id. |
| `setId` | no | The Pan image set the pictures join. |
| `setIds` | no | More Pan image sets, as bare names. |
| `startImage` | no | Image-to-image: a Pan image id, bare or `<pan/Image/{id}>`. horaed reads it from pand and sends it to Iris as `reference_b64`. |
| `denoisingStrength` | no | Image-to-image strength, sent as `denoising_strength`. |
| `chevron` | no | Kept with the picture as written. |
| `copiaOrigin` | no | The origin word the picture carries. Defaults from `origin`. |

### Clip payload

| Key | Required | Notes |
|---|---|---|
| `prompt` | yes | The motion prompt, sent to the renderer as written. |
| `startImage` | yes | The start still in Pan: a bare id or `<pan/Image/{id}>`. |
| `seed` | no | Integer. Default `42`. |
| `setId` | no | The Pan video set the clip joins. |

horaed reads the still from pand, uploads it to a clip server through Iris,
and runs [`workflows/image-to-video.json`](../workflows/image-to-video.json)
with four inputs set: the prompt, the still, the seed, and the aspect ratio
nearest the still's shape (1:1, 2:3, 3:2, 3:4, 4:3, 9:16, 16:9 or 21:9).

### Keys horaed strips

These payload keys are written by horaed itself and are dropped from anything a
caller sends: `spool`, `delivered`, `comfyJob`, `comfyFiles`, `renderedOn`,
`tokenRefused`, `requestedBy`, `requestedThrough`.

When the caller sent a token, horaed sets `payload.requestedBy` to the token's
subject and `payload.requestedThrough` to its actor, if any.

### Example

```sh
curl -s -X POST http://127.0.0.1:7405/horae/example-squad/alice/queue \
  -H "Content-Type: application/json" \
  -d '{"process": "image", "title": "lighthouse",
       "payload": {"prompt": "a lighthouse at dusk, wide shot", "imageCount": 2, "setId": "my-set"}}'
```

**201**, the new item:

```json
{
  "id": "abc12345wxyz",
  "title": "lighthouse",
  "createdDate": "2030-01-01T09:00:00-08:00",
  "updatedDate": "2030-01-01T09:00:00-08:00",
  "process": "image",
  "origin": "direct",
  "status": "queued",
  "step": "render",
  "priority": 1,
  "attempts": 0,
  "payload": { "prompt": "a lighthouse at dusk, wide shot", "imageCount": 2, "setId": "my-set" }
}
```

A clip:

```sh
curl -s -X POST http://127.0.0.1:7405/horae/example-squad/alice/queue \
  -H "Content-Type: application/json" \
  -d '{"process": "clip", "payload": {"prompt": "The camera slowly pushes in.",
       "startImage": "<pan/Image/abcd1234>", "seed": 7, "setId": "my-film"}}'
```

### Errors

| Code | Body | When |
|---|---|---|
| 400 | `{"error": "payload must be a JSON object"}` | `payload` is not an object or null. |
| 400 | `{"error": "an image item needs payload.prompt"}` | An image with no prompt. |
| 400 | `{"error": "horaed cannot compose a prompt yet (from a conversation or a chevron); send payload.prompt"}` | An image with `conversation` or `chevron` and no prompt. |
| 400 | `{"error": "a clip item needs payload.prompt, payload.startImage"}` | A clip missing what it needs (only the missing keys are named). |
| 400 | `{"error": "horaed cannot run a dream yet"}` | `process` is `dream`. |
| 400 | `{"error": "payload.momentId must be 1 to 64 of a-z and 0-9"}` | A bad `momentId`. |
| 400, 415, 422 | plain text | The body is not JSON, has no JSON content type, or does not fit the shape (for example a missing or unknown `process`). These come from the HTTP framework, not from Horae. |
| 401, 403 | `{"error": "..."}` | See [Authentication](#authentication). |
| 404 | `{"error": "no store example-squad/alice"}` | The store is not served. In permissive mode the message also lists the stores that are. |
| 500 | `{"error": "..."}` | The item could not be written. |

## GET /horae/{org}/{store}/queue

Every item in the store, oldest first by `createdDate`. Needs **read**.

With `?since=<RFC 3339>`, only items whose `updatedDate` is at or after that
moment, oldest change first. Encode a `+` in the offset as `%2B`, or use `Z`.

```sh
curl -s "http://127.0.0.1:7405/horae/example-squad/alice/queue?since=2030-01-01T17:00:00Z"
```

**200**:

```json
{
  "snapshot": "2030-01-01T09:05:00-08:00",
  "store": "example-squad/alice",
  "items": [ { "id": "abc12345wxyz", "status": "running", "step": "render", "...": "..." } ]
}
```

To poll for changes, pass the last answer's `snapshot` back as `since`.

| Code | When |
|---|---|
| 400 | `since` is not RFC 3339: `{"error": "since: ..."}` |
| 401, 403 | See [Authentication](#authentication). |
| 404 | The store is not served. |

## GET /horae/{org}/{store}/queue/{item}

One item. Needs **read**.

```sh
curl -s http://127.0.0.1:7405/horae/example-squad/alice/queue/abc12345wxyz
```

**200**, the item. **404** `{"error": "no queue item abc12345wxyz"}` for an
unknown id, or when the store is not served.

## POST /horae/{org}/{store}/queue/{item}/cancel

Cancel an item. Needs **write**. Only a `queued` item can be cancelled. Its
step is kept. No body.

```sh
curl -s -X POST http://127.0.0.1:7405/horae/example-squad/alice/queue/abc12345wxyz/cancel
```

**200**, the item with `"status": "cancelled"`.

| Code | Body | When |
|---|---|---|
| 404 | `{"error": "no queue item abc12345wxyz"}` | Unknown id, or the store is not served. |
| 409 | `{"error": "only a queued item can be cancelled; this one is running"}` | The item is `running`, `completed`, `failed` or already `cancelled`. |
| 401, 403 | | See [Authentication](#authentication). |

A running item cannot be stopped.

## GET or POST /horae/{org}/{store}/sparql

Read-only SPARQL over the store's queue graph. Needs **read**.

- `GET` with `?query=...` (URL-encoded).
- `POST` with the query as the body (`Content-Type: application/sparql-query`
  or any type other than a form).
- `POST` with `Content-Type: application/x-www-form-urlencoded` and `query=...`.

`SELECT` and `ASK` answer `application/sparql-results+json`. `CONSTRUCT` and
`DESCRIBE` answer `application/n-triples`.

```sh
curl -s -X POST http://127.0.0.1:7405/horae/example-squad/alice/sparql \
  -H "Content-Type: application/sparql-query" \
  --data 'SELECT ?status (COUNT(?i) AS ?n) WHERE { ?i horae:status ?status } GROUP BY ?status'
```

**200**:

```json
{"head":{"vars":["status","n"]},"results":{"bindings":[
  {"status":{"type":"literal","value":"completed"},"n":{"type":"literal","datatype":"http://www.w3.org/2001/XMLSchema#integer","value":"12"}},
  {"status":{"type":"literal","value":"queued"},"n":{"type":"literal","datatype":"http://www.w3.org/2001/XMLSchema#integer","value":"3"}}]}}
```

| Code | When |
|---|---|
| 400 | `{"error": "missing ?query="}` or `{"error": "missing query="}` |
| 400 | `{"error": "SPARQL error: ..."}`: the query does not parse, is an update, or cannot be prepared. |
| 401, 403, 404 | See [Authentication](#authentication). |

See [SPARQL queries](sparql-queries.md) for prefixes, the
base address and examples.

## POST /horae/{org}/{store}/enqueue

A second way in, taking the body that copia's coquette tool sends. Needs
**write**. It makes `image` items only.

Field names use dashes; underscores are also accepted. The render settings
field is `render_payload` (or `render-payload`).

| Field | Notes |
|---|---|
| `mode` | `render_see` or `see_only`. Required. |
| `origin` | A copia origin word, such as `direct-prompt` or `import`. Sets the priority and the item's `origin`, and is kept as `payload.copiaOrigin`. |
| `prompt` | Required for `render_see`. |
| `image-b64` | Required for `see_only`: a PNG, JPEG or WebP picture, base64. |
| `render_payload` | Render settings, stored as `payload.settings`. |
| `start-image`, `denoising-strength` | Image-to-image. `denoising-strength` needs `start-image` and must be 0 to 1. |
| `moment-id`, `set-id`, `set-ids`, `shotlist-id` | As in the image payload. `shotlist-id` also affects priority. |
| `aspect` | The picture's shape by name (for example `square`, `portrait`, `landscape`). horaed renders it at the model's configured size for that aspect; an aspect the model has none for is refused with 422 `enqueue_aspect`, naming the ones it has. |
| `model` | The image model. Left out: `krea2`. Otherwise one of the configured `cloud_models`; any other name is refused with 422 `enqueue_model`, naming the accepted ones. |
| `chevron`, `conversation-chunk`, `compose-text`, `session-id`, `transcript-line`, `shared-by`, `shared-at`, `caption-model`, `dims`, `render-server` | Kept in the payload. |
| `payload` | A string. If it is a JSON object, it becomes the start of the item's payload. Otherwise it is kept as `payload.conversation`. |
| `priority` | Accepted and ignored. The route sets priority itself. |
| `image-path`, `raw-request`, `fields` | Accepted and not used. |

Any other field is refused.

**Modes:**

- `render_see` with a `prompt`: an image item at step `render`.
- `see_only` with `image-b64`: the picture is written to `.horae/spool/` and
  the item starts at step `deliver`. Nothing is rendered.
- `compose_render_see`, and `render_see` with a `chevron` but no `prompt`, are
  refused: Horae cannot compose a prompt.
- `img2img`, `raw`, `recaption_embed` and `update_meta` are refused as not
  supported. Use `render_see` with `start-image` for image-to-image.

**Priority** comes from `origin` and `shotlist-id`, checked in this order:

| Priority | When |
|---|---|
| 0 | `origin` is `conversational`, `conversational-private` or `claude-code-share` |
| 2 | otherwise, any `shotlist-id` is sent |
| 1 | `origin` is `ui-request`, `direct-prompt`, `direct-chevron`, `direct-raw`, `composed-chevron`, `composed-prompt` or `dream` |
| 2 | `origin` is `import` or `nocturne` |
| 1 | any other `origin`, or none |

**Item origin**: `conversational`, `conversational-private` become
`conversational`; `direct-chevron`, `composed-chevron` become `chevron`;
`import`, `nocturne` become `import`; everything else becomes `direct`.

```sh
curl -s -X POST http://127.0.0.1:7405/horae/example-squad/alice/enqueue \
  -H "Content-Type: application/json" \
  -d '{"origin": "direct-prompt", "mode": "render_see",
       "prompt": "a lighthouse at dusk, wide shot", "set-id": "my-set"}'
```

**200**:

```json
{ "id": "abc12345wxyz" }
```

### Errors

| Code | `error` | When |
|---|---|---|
| 404 | `enqueue_soul` | The store is not served. Checked first. |
| 401, 403 | (see [Authentication](#authentication)) | Checked second. These bodies have only `error`, with no code word. |
| 422 | `enqueue_invalid` | The body is not JSON, or has an unknown field or a field of the wrong type. |
| 400 | `enqueue_invalid` | A missing or unknown mode, a mode that needs compose or is not supported, a bad `denoising-strength`, `i2i-source-img` (not supported), or a bad `moment-id`. |
| 400 | `enqueue_bad_image` | `image-b64` is not base64, or not a PNG, JPEG or WebP. |
| 500 | `enqueue_stage` | The picture could not be written to the spool. |
| 500 | `enqueue_queue` | The item could not be written. |

Example refusal:

```json
{ "error": "enqueue_invalid", "detail": "origin \"direct-prompt\" mode \"render_see\": render_see requires: prompt" }
```
