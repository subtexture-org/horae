# Horae item lifecycle

A queue item has a **status** and a **step**. The status says what is
happening to it. The step says which stage it is at.

| Status | Meaning |
|---|---|
| `queued` | Waiting for a worker at its step. |
| `running` | A worker holds it. `claimedDate` and `claimedBy` are set. |
| `completed` | Delivered to pand. The step is removed. |
| `failed` | Used its last attempt. The step it failed at is kept. |
| `cancelled` | Cancelled while queued. The step is kept. |

| Step | Meaning |
|---|---|
| `compose` | Needs a prompt written for it. No worker takes items at this step, and no door puts an item here. |
| `render` | Waiting for, or at, a render server. |
| `deliver` | Rendered (or imported). The result is in `.horae/spool/`, waiting to go to pand. |

## How an item moves

```
             add / enqueue / file drop
                       |
                       v
   queued+render --claim--> running+render --ok--> queued+deliver --claim--> running+deliver --ok--> completed
         ^                      |                       ^                        |
         +------ bounce --------+                       +------- bounce ---------+
         +-- attempt (< max) ---+                       +---- attempt (< max) ---+
                                |                                                |
                                +------ attempt (= max) --> failed <-------------+

   queued (any step) --cancel--> cancelled
```

An item with `see_only` from the enqueue route starts at `queued` + `deliver`:
the picture it carries is already in the spool.

## What the door refuses

`POST /queue`, `POST /enqueue` and the file drop refuse work that nothing in
Horae can do, so it never waits for ever. Refused:

- `process: "dream"`.
- An image with no `prompt`. If it has a `conversation` or `chevron` instead,
  the refusal says Horae cannot compose a prompt.
- A clip without `prompt` and `startImage`. The missing keys are named.
- A `momentId` that is not 1 to 64 of `a-z0-9`.
- On the enqueue route: modes `compose_render_see`, `img2img`, `raw`,
  `recaption_embed` and `update_meta`, and `render_see` with a chevron but no
  prompt.

The door also strips the keys horaed writes itself from the caller's payload:
`spool`, `delivered`, `comfyJob`, `comfyFiles`, `renderedOn`, `tokenRefused`,
`requestedBy`, `requestedThrough`. A caller cannot point horaed at files or
jobs, or claim to be someone else.

## Order and priority

`priority` is an integer. Lower runs first. Among equal priorities, the oldest
`createdDate` runs first.

- `POST /queue` takes any integer. The default is `1`.
- `POST /enqueue` sets it from the origin: 0 for a conversation, 1 for a
  direct request, 2 for bulk work (shot lists and imports). A priority sent
  there is ignored. See the [HTTP API](http-api.md#post-horaeorgstoreenqueue).

The order is one order across every store on the machine. One store's long
backlog does not hold back another store's urgent item.

Work runs on separate threads, so the kinds of work do not wait on each other:

| Threads | Work |
|---|---|
| `image/1` ... `image/N` | krea2 image renders (`image_workers`, default 1) |
| `cloud/1` ... `cloud/N` | cloud-model image renders (`cloud_image_workers`, default 2; only when `cloud_models` is set) |
| `image/deliver` | image deliveries |
| `clip/1` ... `clip/N` | clip renders (`clip_workers`, default 8, limited to two per clip server that is up) |
| `clip/deliver` | clip deliveries |

The delivery threads run only when `deliver = true`.

## Images

**Render.** A worker claims the next image at step `render` and posts to
Iris `/render`. The body is `payload.settings` with `prompt` set. With
`imageCount`, `batch_size` is set to it and `n_iter` to 1. With `startImage`,
horaed reads that picture from pand and sends it as `reference_b64`
(image-to-image), with `denoisingStrength` as `denoising_strength`.

The answer must hold exactly the number of pictures asked for, each a PNG.
Each picture is written to `.horae/spool/{moment}.png`. The moment is
`payload.momentId`, or the item id. When there are several pictures, each gets
`{moment}-{n}-{total}`, for example `abc12345wxyz-2-4`. The item moves to
`queued` + `deliver`, and `payload.spool` lists each file with its moment.

**Deliver.** For each picture, horaed first asks pand whether it already holds
media linked to that moment. If it does, that media is adopted and nothing is
sent. This stops a picture being stored twice when a reply was lost.

Otherwise:

- a PNG gets an XMP block (its moment, origin, sets, links and dates) and is
  posted to pand `/pan/{org}/{store}/media`;
- a JPEG or WebP (an import) is posted as it is, and the XMP block follows
  through pand `/pan/media/{id}/xmp`. The pand id is kept in
  `payload.delivered` first, so a retry does not send the picture again.

When every picture is in pand, the item is `completed`. The address of each
picture in pand (such as `pan/Image/{id}`) is added to `relatedToId`, and the
spool files are deleted.

## Clips

**Render.** A worker claims the next clip at step `render`. horaed reads
`startImage` from pand, uploads it through Iris (`/gen/ltx/pick/upload/image`;
the gateway picks a server), and queues
[`workflows/image-to-video.json`](../workflows/image-to-video.json) on that
server with the prompt, the still, the seed (default 42) and the aspect ratio
nearest the still's shape.

The server and job id are written to `payload.comfyJob` at once. horaed then
asks the server about the job every 5 seconds. The `clip_timeout_secs` limit
counts only while the job is rendering, not while it waits behind another
clip. When the job is done, the MP4 is fetched and written to
`.horae/spool/{id}.mp4`. The item moves to `queued` + `deliver`, with
`payload.renderedOn` naming the server. Files horaed left on the clip server
are listed in `payload.comfyFiles`.

**Deliver.** horaed asks pand whether it already holds media linked to this
queue item. If not, it adds an XMP box to the MP4 (links to the queue item,
the start still, the video set and the dates) and posts it to pand. It then
sets the clip's `renderPrompt` in pand and links the start still to the clip.

The item is `completed`, the pand id (`pan/Video/{id}`) is added to
`relatedToId`, and the spool file is deleted. horaed then asks the clip server
to delete the uploaded still and the finished video. That clean-up is best
effort; what it deletes is marked `"deleted": true` in `payload.comfyFiles`.

## Bounce or attempt

When a step goes wrong, horaed decides whose fault it was.

A **bounce** is not the item's fault. The item goes back to `queued` at the
same step. `attempts` does not change. `lastError` says what happened. Bounces
include:

- a server that cannot be reached, or answers 5xx or 429;
- a reply that cannot be read;
- pand not answering the "already delivered?" question;
- a clip server that stops answering or loses the job;
- no answer about a clip job for 12 polls in a row;
- a spool file that cannot be written.

There is no limit on bounces. While a render server is down, items keep going
back in line and are tried again. The worker pauses 2 seconds after a bounce
(15 seconds for clips).

A cloud service that bounces a render (busy, down, over its quota) rests for
5 minutes. While it rests, cloud workers leave its models' items waiting and
take items for other cloud models, even newer ones. The first claim after the
rest is the retry, so a service that comes back is used again within 5 minutes.

An **attempt** is used when the item itself is the problem. `attempts` goes up
by one. Below `max_attempts` (default 3) the item goes back to `queued` at the
same step. At `max_attempts` it stops at `failed`. Attempts are used by:

- any other 4xx answer, from Iris or pand;
- the wrong number of pictures back, or a picture that is not a PNG;
- a clip start still that cannot be read as an image;
- a clip past `clip_timeout_secs` (it is interrupted and removed from the
  server's queue);
- a render error reported by the clip server, or no video in its output;
- a spool file missing at delivery.

A clip that failed or bounced while rendering starts again from the upload
next time; its old job is forgotten.

## Cancel

`POST /horae/{org}/{store}/queue/{item}/cancel` works only on a `queued` item,
at any step. Anything else answers 409. A `running` item cannot be stopped.

A cancelled item keeps its file and its step. Its token file is deleted, and
so are any files it had in `.horae/spool/`. A failed item keeps its spool
files, so its render is not lost if it is queued again.

## Restart

When horaed starts, it reads every `.json` file in each store's
`.horae/files/` and builds the graph from them.

- An item that was `running` is set back to `queued` at the same step. Its
  `attempts` do not change. Only one horaed runs, so nobody else can hold it.
- An image that was rendering is rendered again. The lost render is not kept.
- A clip with a `payload.comfyJob` picks up the same job on the same server
  and waits for it. It is not sent again.
- An item at `deliver` is checked against pand before anything is sent, so a
  delivery that landed before the restart is adopted, not repeated.
- A file that cannot be read, or is not a queue item, is skipped and named in
  the log. It is left in place.

The `last2h` counts in `/horae/health` start from zero.

## The file drop

You can add an item without HTTP by writing a JSON file into a store's
`.horae/files/`. horaed scans every 2 seconds.

Write to a temporary name that starts with `.` (or does not end in `.json`),
then rename it to `{id}.json`, so horaed never reads half a file.

```json
{
  "id": "abc12345wxyz",
  "createdDate": "2030-01-01T09:00:00-08:00",
  "process": "image",
  "origin": "direct",
  "payload": { "prompt": "a lighthouse at dusk, wide shot" }
}
```

- `id` must equal the file name without `.json`, and be 1 to 64 of `a-z0-9`.
- `createdDate`, `process` and `origin` are required.
- `updatedDate` defaults to `createdDate`, `priority` to 1, `status` to
  `queued`. A `running` status is set back to `queued`.
- The payload is cleaned the same way as at the HTTP door.
- When `step` is left out, the door decides it, and refuses what it refuses
  over HTTP. A `step` the file names is kept, except `compose`, which is
  refused; a `dream` item is refused whatever its step.
- Only ids horaed does not already hold are taken.

A file that cannot be taken is left untouched and named once in the log.

A dropped item carries no caller token. horaed uses its own service token
when it talks to pand for that item.

## What is on disk

Inside each store folder:

| Path | What | Removed |
|---|---|---|
| `.horae/files/{id}.json` | The item, as the API shows it. The record. | Never. |
| `.horae/files/.{id}.json.tmp` | Brief temporary copy while a change is written. | Renamed over the file at once. |
| `.horae/spool/{moment}.png` | A rendered picture waiting for delivery. | When the item completes or is cancelled. |
| `.horae/spool/{moment}.jpg`, `.webp`, `.png` | A picture from `see_only`, waiting for delivery. | When the item completes or is cancelled. |
| `.horae/spool/{id}.mp4` | A rendered clip waiting for delivery. | When the item completes or is cancelled. |
| `.horae/tokens/{id}` | The bearer token the caller sent, mode `0600`, so delivery can act as the caller. Never in the item file or the graph. | When the item completes, fails or is cancelled. |

Every change writes the file first (temporary file, then rename), then updates
the graph, then memory. The graph is never written to disk.

### Payload keys horaed writes

| Key | When |
|---|---|
| `requestedBy`, `requestedThrough` | At the door, when the caller sent a token: its subject and actor. |
| `spool` | After render, or at the door for `see_only`: the files waiting for delivery. |
| `delivered` | During delivery of a JPEG or WebP: moment to pand id. |
| `comfyJob` | While a clip renders: `{server, promptId}`. |
| `comfyFiles` | Files horaed put on, or made on, a clip server. |
| `renderedOn` | After a clip renders: the server. |
| `tokenRefused` | When pand refused the caller's token and horaed delivered with its own service token instead. |
