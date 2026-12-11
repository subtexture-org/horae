# Querying Horae with SPARQL

Each store's queue is also an RDF graph, held in memory and rebuilt from the
item files when horaed starts. You can query it, read-only, with SPARQL 1.1.

## How to ask

Over HTTP (needs read access to the store; see the
[HTTP API](2026_12_10_HORAE_HTTP_API.md#authentication)):

```sh
curl -s -G http://127.0.0.1:1220/horae/example-squad/alice/sparql \
  --data-urlencode 'query=SELECT ?item WHERE { ?item a horae:QueueItem } LIMIT 5'

curl -s -X POST http://127.0.0.1:1220/horae/example-squad/alice/sparql \
  -H "Content-Type: application/sparql-query" --data-binary @query.rq
```

From the command line, inside the store folder:

```sh
horae sparql 'SELECT ?item WHERE { ?item a horae:QueueItem } LIMIT 5'
horae sparql - < query.rq
horae sparql --json 'ASK { ?i horae:status "failed" }'
```

`horae sparql` prints a tab-separated table of N-Triples terms, `true` or
`false` for `ASK`, or N-Triples for `CONSTRUCT`. With `--json` it prints the
W3C SPARQL JSON results as they came. It sends `HORAE_TOKEN`, or the output of
`git lex identity token`, as the bearer token.

`horae query '<id>' [name=value ...]` runs a stored query: a Query document
fetched from gitlexd with its parameters filled in. Only queries whose service
is `horae` run; any other is refused. `horae query` with no id lists your
stored queries.

`SELECT` and `ASK` answer `application/sparql-results+json`. `CONSTRUCT` and
`DESCRIBE` answer `application/n-triples`. Updates are refused.

## Prefixes

These four are declared for you:

```sparql
PREFIX horae:      <https://subtexture.org/ontology/horae/>
PREFIX subtexture: <https://subtexture.org/ontology/subtexture/>
PREFIX rdf:        <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX xsd:        <http://www.w3.org/2001/XMLSchema#>
```

They are added as four lines before your query. A parse error's line number
still counts from the first line of your own text.

## Base address

Every query is parsed with the store's base address,
`https://subtexture.org/{org}/{store}/`. Relative addresses resolve against it:

| Written | Means |
|---|---|
| `<horae/QueueItem/abc12345wxyz>` | `https://subtexture.org/example-squad/alice/horae/QueueItem/abc12345wxyz` |
| `<horae/NamedGraph/horae>` | the store's queue graph |
| `<soul/Soul/alice>` | the store's owner |

## What the graph holds

The query sees two graphs together, as one default graph:

- the queue graph `<horae/NamedGraph/horae>`, with one `horae:QueueItem` per
  item;
- the unnamed graph, with one description of the queue graph:
  `horae:NamedGraph`, `horae:visibility`, `horae:owner`, and
  `horae:readableBy` when readers are listed.

Each item `<horae/QueueItem/{id}>` has:

| Property | Value |
|---|---|
| `rdf:type` | `horae:QueueItem` |
| `horae:id` | the item's own address |
| `horae:process` | `"image"`, `"clip"` or `"dream"` (plain string) |
| `horae:status` | `"queued"`, `"running"`, `"completed"`, `"failed"`, `"cancelled"` |
| `horae:step` | `"compose"`, `"render"`, `"deliver"` (absent once completed) |
| `horae:origin` | `"direct"`, `"conversational"`, `"chevron"`, `"import"` |
| `horae:priority` | `xsd:integer` |
| `horae:attempts` | `xsd:integer` |
| `horae:createdDate`, `horae:updatedDate` | `xsd:dateTime` |
| `horae:claimedDate` | `xsd:dateTime`, only while running |
| `horae:claimedBy` | string, only while running |
| `horae:title`, `horae:description` | string, when set |
| `horae:lastError` | string, when set |
| `horae:relatedToId` | an address, such as a delivered `pan/Image/{id}`; one per link |
| `horae:payload` | the payload as one JSON string |

The vocabulary is in [`ontology/horae.ttl`](../ontology/horae.ttl).

Queries are rewritten with calamus against the Horae and Subtexture
ontologies before they run. So the shared Subtexture names work too:
`subtexture:Thing` finds queue items, and `subtexture:title`,
`subtexture:createdDate`, `subtexture:relatedToId` and the other shared
properties find their `horae:` equivalents. A query calamus cannot rewrite is
refused with 400, never run as written.

## Examples

### Items by status

```sparql
SELECT ?status (COUNT(?item) AS ?n)
WHERE { ?item a horae:QueueItem ; horae:status ?status . }
GROUP BY ?status
ORDER BY ?status
```

### What runs next

Queued items in the order workers take them: lowest priority first, then
oldest.

```sparql
SELECT ?item ?process ?step ?priority ?created
WHERE {
  ?item a horae:QueueItem ;
        horae:status "queued" ;
        horae:process ?process ;
        horae:step ?step ;
        horae:priority ?priority ;
        horae:createdDate ?created .
}
ORDER BY ?priority ?created
LIMIT 10
```

### Waiting work by process and step

```sparql
SELECT ?process ?step (COUNT(?item) AS ?n)
WHERE { ?item horae:status "queued" ; horae:process ?process ; horae:step ?step . }
GROUP BY ?process ?step
```

### Failures and why

```sparql
SELECT ?item ?attempts ?error
WHERE {
  ?item horae:status "failed" ;
        horae:attempts ?attempts .
  OPTIONAL { ?item horae:lastError ?error }
}
ORDER BY DESC(?attempts)
```

### What a completed item produced

```sparql
SELECT ?item ?media
WHERE {
  ?item horae:status "completed" ;
        horae:relatedToId ?media .
}
LIMIT 10
```

### Changed since a moment

```sparql
SELECT ?item ?status ?updated
WHERE {
  ?item a horae:QueueItem ;
        horae:status ?status ;
        horae:updatedDate ?updated .
  FILTER(?updated >= "2030-01-01T00:00:00+00:00"^^xsd:dateTime)
}
ORDER BY DESC(?updated)
```

### One item, by address

```sparql
ASK { <horae/QueueItem/abc12345wxyz> horae:status "queued" }
```

### Who may read this queue

```sparql
SELECT ?graph ?visibility ?owner
WHERE { ?graph a horae:NamedGraph ; horae:visibility ?visibility ; horae:owner ?owner . }
```

### The same, in Subtexture's shared names

```sparql
SELECT ?item ?created
WHERE { ?item a subtexture:Thing ; subtexture:createdDate ?created . }
ORDER BY DESC(?created)
LIMIT 3
```
