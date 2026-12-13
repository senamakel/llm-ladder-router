# LLM Ladder Router

Budget-aware routing across LLM marketplace tiers, behind an OpenAI- and
Anthropic-compatible proxy — chat completions, responses, and messages.

A **ladder** is a set of **rungs**. Each rung names a marketplace, a model, the
most it may pay per million tokens, and what that model is *worth* — its
`score_multiplier`. The router prices every rung against the live order books,
divides each one's cheapest admitted seller by its multiplier, and dispatches to
the lowest result — so a request gets the best value the budget allows instead
of failing, quietly overpaying, or taking a weak model because it happened to be
listed first.

```
POST /v1/chat/completions {"model": "reasoning", ...}

  rung  provider    model              ceiling   cheapest   ×mult   score
  0     surplus     deepseek-v4-pro    ≤ 0.30       0.63       —       —   priced out
  1     surplus     glm-5.2            ≤ 0.30       0.09     1.8    0.050  ← serves
  2     surplus     gpt-5.6-luna       ≤ 0.30       0.07     1.2    0.058
  3     surplus     deepseek-v4-flash  ≤ 0.15       0.06     1.0    0.060
  4     openrouter  deepseek-v4-flash  ≤ 0.30       0.14     1.0    0.140

  x-ladder-rung: 1   x-ladder-provider: surplus   x-ladder-score: 0.05
```

Ladder order is not precedence. It is documentation, and the tie-break when two
rungs score the same.

Five ladders ship in `config.example.toml`:

| Ladder | Rungs | Ceilings | Multipliers | Depth |
| --- | --- | --- | --- | --- |
| `flash` | surplus `gpt-5.6-luna`, surplus `deepseek-v4-flash`, openrouter `deepseek/deepseek-v4-flash` | 0.30 / 0.15 / 0.30 | 1.2 / 1.0 / 1.0 | — |
| `reasoning` | surplus `deepseek-v4-pro`, `glm-5.2`, `gpt-5.6-luna`, `deepseek-v4-flash`, openrouter `deepseek/deepseek-v4-flash` | 0.30 × 3 / 0.15 / 0.30 | 2.0 / 1.8 / 1.2 / 1.0 / 1.0 | — |
| `max-reasoning` | surplus `deepseek-v4-pro`, `glm-5.2`, `gpt-5.6-luna`, openrouter `deepseek/deepseek-v4-pro` | 1.00 / 1.00 / 0.60 / 1.00 | 8.0 / 6.0 / 1.5 / 8.0 | `high` / `high` / `xhigh` / `high` |
| `scribe` | mistral `labs-leanstral-1-5` | — | — | — |
| `uncensored` | surplus `venice-uncensored-1.2`, venice `venice-uncensored-1-2` | 0.30 / — | 1.0 / 1.0 | — |

`max-reasoning` is the odd one and deliberately so: it pays roughly three times
what `reasoning` pays, and it asks for depth — `reasoning_effort = "high"` on
every rung, `xhigh` on the one model family that takes more. Every rung is a
reasoning model, so it steps down in price without stepping down in kind. It is
for the handful of callers whose answer keeps improving while the model thinks
longer, not for anything on a per-turn budget. See
[Reasoning depth](#reasoning-depth).

## Quick start

```sh
cp config.example.toml config.toml
cp .env.example .env && $EDITOR .env      # marketplace credentials
./scripts/run-server start                # http://127.0.0.1:6969
```

```sh
curl localhost:6969/v1/chat/completions \
  -H 'authorization: Bearer ladder-local-dev-key' \
  -H 'content-type: application/json' \
  -d '{"model":"flash","messages":[{"role":"user","content":"hi"}]}' -i
```

`scripts/run-server` also takes `stop`, `restart`, `status`, `logs`, and `tail`.
It keys its pidfile to the config path, so a second config on a second port runs
alongside the first. Point it elsewhere with `LADDER_CONFIG=other.toml`.

## Docker

Images are published to GitHub Packages on every push to `main` and every
`v*` tag.

```sh
docker run --rm -p 6969:6969 \
  --env-file .env \
  -v "$PWD/config.toml:/etc/ladder/config.toml:ro" \
  ghcr.io/senamakel/llm-ladder-router:latest
```

The image ships `config.example.toml` as its default configuration, so it runs
with no volume at all — mount your own over `/etc/ladder/config.toml` to change
the ladders or the caller key. Marketplace credentials come from the
environment, as they do everywhere else.

Two things to know before exposing it:

- It binds `0.0.0.0`, because loopback inside a container is reachable by
  nothing. That means **the caller key is what stands between the router and
  anyone who can reach the port** — the shipped config points
  `server.api_key_env` at `LADDER_API_KEY`, so pass that in. With the variable
  unset the router accepts every caller.
- The router loads every rung's order book before it binds, so a fresh
  container is deliberately not healthy for the first few seconds. The
  `HEALTHCHECK` allows for it with a start period; give orchestrator probes the
  same slack.

It runs as an unprivileged fixed uid (10001), and needs no CA bundle — TLS
roots are compiled in.

### Installing it as a service

`scripts/install-deployment` does the whole thing — installs the config,
verifies the credentials it names, and recreates the container against them:

```sh
scripts/install-deployment                     # install or update
scripts/install-deployment --check             # say what it would do
scripts/install-deployment --image ghcr.io/senamakel/llm-ladder-router:v0.2.1
```

The config it installs is `config.example.toml`, copied verbatim. That file
names every credential as an environment variable and **contains no secret**,
which is what makes it the same file on every machine: the only thing that
differs between two deployments is the environment each is started with. A test
asserts it holds no inline credential, so it cannot quietly regain one.

The credentials themselves come from the environment, falling back to `.env`.
They reach the container through a mode-600 file that is deleted on exit,
rather than on the command line where `ps` would show them.

`LADDER_API_KEY` being unset is fatal rather than a warning: the shipped config
binds every interface, so installing without a caller key would publish an
unauthenticated router. Everything else missing is a warning — those rungs are
skipped as missing-credential and the ladder steps past them.

The config is validated against the target image *before* it replaces the one
in place, using `ladder --check`:

```sh
ladder --config config.example.toml --check
```

which loads and validates a config, prints the ladders and their aliases, and
exits without binding. Installing a config the binary refuses would otherwise
leave the service restart-looping against a file that had already overwritten
the last one that worked.

## Endpoints

| Path | Surface |
| --- | --- |
| `POST /v1/chat/completions` | OpenAI chat completions |
| `POST /v1/responses` | OpenAI responses |
| `POST /v1/messages` | Anthropic Messages |
| `POST /v1/embeddings` | OpenAI embeddings |
| `POST /v1/images/generations` | OpenAI images (Surplus only) |
| `POST /v1/video/generations` | video jobs (Surplus only); `GET`/`DELETE` `/{id}` polls and cancels |
| `GET /v1/media/artifacts/{id}/{n}` | a finished video job's clip, fetched on the caller's behalf |
| `GET /v1/models` | the configured ladders, listed as models |
| `GET /healthz` | liveness |

Both marketplaces serve every format natively, so requests are **relayed, not
translated** — an Anthropic request reaches an Anthropic endpoint unchanged and
its response comes back unchanged. Parameters this router does not model pass
through untouched.

Responses is its own surface rather than a flavour of chat completions: the
request names its prompt in `input` rather than `messages`, the reply is a
`response` object rather than a `chat.completion`, and reasoning depth is
spelled differently in each. It is also the only surface some agent harnesses
speak — anything built on `codex` posts to `/responses` and nothing else.

The `model` field names the **ladder** (`flash`, `reasoning`, `max-reasoning`,
`scribe`), not a model.

A client rarely sends the name exactly as written in `config.toml`, so the
router resolves it in four passes: the ladder's own name, then a declared
`aliases` entry, then either with a trailing `[...]` context-variant marker
stripped, then either folded to lowercase. So `flash`, `chat-v1`, `flash[1m]`
and `Flash` all reach one ladder, and `GET /v1/models` lists the aliases beside
each name. Earlier passes win outright, so a ladder genuinely named
`reasoning[1m]` is never shadowed by the `reasoning` that stripping produces,
and two ladders answering to one name are refused at load time rather than
resolved by declaration order.

Give a ladder an alias rather than a copy of itself under the second name. The
copies drift, and a name nobody remembered to copy comes back to the caller as
`unknown ladder`:

```toml
[[ladders]]
name = "flash"
aliases = ["chat-v1", "vision-v1"]
```

Authenticate with `Authorization: Bearer <key>` or `x-api-key: <key>`; both work
on both surfaces. The key is `server.api_key` in `config.toml`, or
`server.api_key_env` to keep it out of the file. With neither set the router
accepts every caller, which is only appropriate on a loopback bind.

Every response says how it was routed: `x-ladder-name`, `x-ladder-rung`,
`x-ladder-provider`, `x-ladder-model`, `x-ladder-sub-provider`,
`x-ladder-cap-per-1m` (or `x-ladder-cap-per-unit` on a media surface),
`x-ladder-score`, `x-ladder-skipped`, and `x-ladder-reasoning-effort` when the
ladder asked for a reasoning depth. When no rung can serve, the 502 body lists
each rung and why it was passed over.

## Embeddings

An embedding model is not interchangeable with a chat model, so a ladder says
which surface it answers on:

```toml
[[ladders]]
name = "vectors"
surface = "embeddings"

  [[ladders.rungs]]
  provider = "surplus"
  model = "venice-embed-1"
```

Everything else is the same machinery: rungs are ranked, a failed rung advances,
a 429 parks its rung, and an exhausted account is skipped. The surface is
checked at the door — an embeddings request naming a chat ladder is a 400 rather
than a walk down a ladder that would fail identically at every rung and bill for
each attempt — and `GET /v1/models` reports each ladder's surface so a client can
tell them apart.

Two things differ, and both are facts about the marketplaces rather than choices:

- **No ceilings.** Neither marketplace publishes a price filter for embeddings:
  Surplus's `/min{N}/` prefix 404s on `/v1/embeddings` in every spelling, and
  `OpenRouter` lists no embedding model at all. A `max_cost_per_1m` on an
  embeddings rung is refused at load time rather than sitting in the file looking
  like a limit, and a provider ceiling written for the chat ladders is not
  inherited by one.
- **Where the price lives.** Surplus bills embeddings per unit of input, so it
  quotes them in `media_unit_price` and leaves the per-token fields at zero. The
  router reads the media-unit price when the unit is tokens, because a market
  read as free would rank an embeddings rung ahead of every priced rung beside
  it.

Of the two marketplaces only Surplus carries embedding models today —
`venice-embed-1` at the time of writing. `OpenRouter` answers on `/embeddings`
but lists none, so a rung pointed there has nothing to serve it.

## Images and video

Surplus resells image and video generation through the same order books, so a
ladder declared with `surface = "images"` or `surface = "video"` gets the same
ranking, ceilings, failover and cooldowns as a chat one. Three things differ,
all of them facts about how media is sold:

- **Ceilings are per unit.** An image model is quoted per image and a video
  model per job, so a media rung takes `max_cost_per_unit` (USD per image or
  per clip) instead of `max_cost_per_1m`; each is refused on the other's
  surface, and the provider's per-Mtok ceiling is not inherited. The ceiling
  still binds through Surplus's `/min{N}/` prefix.
- **Video is a job.** `POST /v1/video/generations` answers with a
  `media.job`; poll `GET /v1/video/generations/{id}` until it finishes, or
  `DELETE` it to cancel. A `202` only means the job was queued: the
  marketplace goes looking for a seller afterwards, and may fail the job
  with `provider_unavailable` seconds later. So the router **watches a
  submission for `job_confirm_secs`** (default 20) before handing it over —
  a job a seller takes is handed over at once with its latest status, one
  the marketplace fails parks the rung and the ladder walks on, and one
  still queued when the window closes is handed over as it is. The finished
  job lists its clip under `results[].url` on the marketplace's own host,
  which the router's key cannot fetch, so the router relays
  `GET /v1/media/artifacts/{id}/{n}` and rewrites every link in a job it
  relays (`poll_url`, `cancel_url`, `results[].url`) to its own origin,
  read from `Host` and `X-Forwarded-Proto`.
- **Square by default.** `request_defaults` on a ladder fills in fields the
  caller left out — `size = "1024x1024"` for images, `aspect_ratio = "1:1"`
  for video — and never overrides one they sent. A rung whose model renders
  only widescreen answers a square request with a 400, which is read as that
  rung declining rather than the caller's mistake, as is a rung naming a
  model the marketplace no longer lists.

Only Surplus carries either surface; a rung elsewhere declines before the round
trip. The example configuration's `vision` ladder is an ordinary chat ladder
whose rungs all read image and video input, for looking at the result. See
[`docs/specs/media-generation.md`](docs/specs/media-generation.md).

## Scoring

`score = cheapest admitted seller ÷ score_multiplier`, and the lowest score
serves. The multiplier answers one question — *how many times the baseline
model's price is this one still worth paying* — so `1.0` is the baseline, a rung
at `2.0` wins while it stays under twice the baseline's price, and a rung that
says nothing is a baseline rung.

The same model carries a different multiplier on different ladders, and that is
the point: what depth is worth is a property of the job, not of the model.
`flash` keeps its multipliers within a factor of two, because on that ladder any
rung will do and price should decide; `max-reasoning` puts eight times between
its strongest and weakest rung, because a cheap seller on a weak model is not
what that ladder is for.

A rung with no price data and no ceiling is *unpriced*, not free: it cannot be
ranked, so it serves only when nothing that can be ranked is available.

## Ceilings

Ceilings are configuration, never per-request, and they combine — a
provider-wide ceiling bounds every rung that uses it, and a rung may tighten it
further. **The tighter of the two applies.**

```toml
[providers.surplus]
max_cost_per_1m = 0.50      # nothing on this marketplace exceeds this

  [[ladders.rungs]]
  provider = "surplus"
  model = "deepseek-v4-flash"
  max_cost_per_1m = 0.15    # ...and this rung is stricter still
```

`cost_basis` picks which price the ceiling applies to: `completion` (the
default, since output dominates most bills), `prompt`, or `blended`.

A rung is skipped without spending a round trip when its sellers are all above
the ceiling, its provider's balance is spent, its credential is missing, its
price data is missing or stale, or it is cooling down after a rate limit. A rung
that *is* tried and fails upstream drops out and the next-best rung takes the
request; a request the caller got wrong is returned as-is rather than replayed
and charged again at every rung.

### Fencing a rung to named sellers

`prefer` orders an `OpenRouter` rung's sellers and lets the marketplace fall back
to the rest. `only` fences them instead: the request carries `provider.only`
with `allow_fallbacks` off, and the rung is admitted and priced on those
sellers alone, so a cheaper seller outside the fence can neither win the rung
nor be substituted for it.

```toml
  [[ladders.rungs]]
  provider = "openrouter"
  model = "deepseek/deepseek-v4.1-flash"
  only = ["wafer/us"]     # one endpoint; "wafer" takes every Wafer endpoint
```

An entry is a provider slug or an endpoint tag. A session pin still steers
inside the fence. When no fenced seller can serve, the rung fails and the ladder
advances, so a fenced ladder that must not 502 wants a `fallback`.

Surplus takes both, spelled as its seller family ids (`provider_id` in its
order book: `openrouter`, `venice`, `engy`, …). `prefer` becomes its
`provider_order` and `only` its `provider` allow-list:

```toml
  [[ladders.rungs]]
  provider = "surplus"
  model = "kimi-k3.1-pro"
  prefer = ["openrouter", "engy"]   # tried first, in order; the rest follow
```

This matters more on Surplus than anywhere else. Unsteered, it sends each
request to whichever seller is cheapest at that moment, and it reports the
seller as `unknown`, so a session pin has nothing to learn from. A long
conversation then hops sellers and pays for its whole prompt again on each hop:
measured on `kimi-k3.1-pro`, a six-turn thread over a 45k-token prefix cached
65% of its prompt tokens unsteered and 83% with every turn on one seller, which
is the most a thread whose first turn must miss can cache.

`only` is refused at load time on Venice and Mistral, which are single sellers
and cannot carry it.

### Ultimate fallback

When a 502 is less useful than paying the current market price, give a ladder
one `fallback` rung. It runs only after every normal rung was unavailable,
priced out, or failed upstream, and it is sent without any price ceiling:

```toml
[[ladders]]
name = "scribe"

  [[ladders.rungs]]
  provider = "mistral"
  model = "labs-leanstral-1-5"

  [ladders.fallback]
  provider = "surplus"
  model = "deepseek-v4-flash"
```

The fallback still needs a credential, spendable balance, and a provider that
serves the requested API. It is never session-pinned, so the next request
always tries the normal policy again. Do not set `max_cost_per_1m` on it: its
purpose is deliberately to exceed the normal budget when that is the only way
to return an answer.

## Reasoning depth

A ladder is a price band, and it can also be a **depth**. `reasoning_effort` on
a ladder is injected into every request that did not already carry one; a rung
overrides it, because the accepted values belong to the model family rather than
to the ladder — `xhigh` is understood by some reasoning models and rejected by
others, and a rejected value is a 400 the failover loop hands back to the caller
rather than stepping past.

```toml
[[ladders]]
name = "max-reasoning"
reasoning_effort = "high"       # every rung, unless it says otherwise

  [[ladders.rungs]]
  provider = "surplus"
  model = "gpt-5.6-luna"
  reasoning_effort = "xhigh"    # ...the one family that takes more
```

Three rules hold. **The caller always wins** — a body already carrying
`reasoning_effort` or `reasoning` is left alone, so a request asking for a
shallow answer is not made expensive by the ladder it selected. **Only on the
two OpenAI chat surfaces**, since Anthropic spells depth as a `thinking` token
budget and inventing one from an effort word would be translating rather than
relaying, and an embedding model does not reason at all — the field would be a
400 on a request that was otherwise fine. And a ladder that declares nothing
inserts nothing, so every ladder written before this field behaves exactly as it
did.

The two OpenAI chat surfaces spell the same idea differently, and each gets its
own spelling: chat completions take a top-level `reasoning_effort` string, and
responses take a `reasoning` object with an `effort` member. Sending the chat
spelling to `/responses` would leave an unknown top-level key in the body and
buy none of the depth the ladder asked for.

The shipped `max-reasoning` ladder is the intended use: higher ceilings than
`reasoning`, and no rung below a reasoning model — a ladder whose last rung is a
fast model would answer a max-reasoning request with the cheapest thing
available, which is the failure it exists to avoid.

## When an upstream refuses

Two things a provider does are refusals rather than failures, and both advance
the ladder *and* park the rung — so a provider that is refusing costs one
wasted round trip rather than one per request.

**A 429** is the upstream refusing for a while. It carries its own backoff.

**A 401, 403 or 407** is the upstream refusing this router outright. That reads
like a caller error and is not, because two authentications are in play and
they are not the same one: the caller authenticates to this router, and the
router authenticates to the marketplace with a credential the caller has never
seen and cannot fix. So it means "this provider will not serve this router",
which is exactly what the next rung is for.

That rule was learned rather than reasoned out. Surplus spent about fifteen
minutes answering `403 Forbidden` as an HTML page from its own edge; every
ladder passed it straight back, and five long agent runs died inside the same
minute with a working second provider sitting one rung below. **A ladder whose
rungs all name one provider has no failover, whatever its length** — the
shipped config now ends every ladder on a second provider for that reason.

```toml
[rate_limits]
cooldown = "30s"        # when the upstream names no delay
max_cooldown = "5m"     # the longest Retry-After that will be honoured
```

The upstream's own `Retry-After` wins when it sends one, clamped to
`max_cooldown` — a header asking for an hour would otherwise empty a ladder on
one busy minute. A refusal carries no `Retry-After`, so `cooldown` applies. A
cooldown is per **rung**, not per provider: one model being throttled says
nothing about another on the same marketplace, and taking a whole marketplace
out on one model's answer would empty a ladder. A 500 or a timeout parks
nothing — that says the upstream broke, which the next request has every reason
to re-test.

A parked rung is skipped exactly as a priced-out one is, and says so in the 502
body: `rate limited, retry in 12s`.

## Context windows

`GET /v1/models` lists each ladder with a `context_length`: the ladder's own
`context_length` setting if it has one, else the smallest window the
marketplaces list for its rungs' models (Surplus's model listing, OpenRouter's
endpoints), since any rung may serve. Agent harnesses size their context
management by it. One that cannot learn a window has to assume the worst —
OpenHuman's assumption was to rewrite its history on every turn, which cost the
prompt cache on every call.

```toml
[[ladders]]
name = "flash"
context_length = 131072   # optional: advertise less than the models allow
```

## Session pinning

Marketplaces bill cached prompt tokens at a fraction of the normal rate, but a
cache is warm only on the sub-provider that already saw the prefix. A long
thread that hops between rungs pays full price for its whole history on every
hop, which for a growing conversation soon costs more than the cheaper rung ever
saved.

So once a conversation has been served it is pinned to the rung *and*
sub-provider that served it, and stays there while that choice still fits the
budget. The pin is dropped the moment it stops being justified — a changed
ceiling, a rung the market can no longer satisfy, a spent balance, or a switch to
another ladder. **A pin never overrides a ceiling**; it only breaks the tie
between rungs the budget already allows.

Identify a conversation with the `x-ladder-session` header, or let the router use
what your client already sends. Claude Code's `x-claude-code-session-id` and
Codex's `session-id`, `thread-id`, or `prompt_cache_key` are recognized directly;
generic clients can use OpenAI's `user` field or Anthropic's `metadata.user_id`.
A request carrying none of these is named by its system prompt and ladder
(`prefix-<hash>`), so a keyless client's conversation still lands on the seller
holding its cached prefix.
Responses carry `x-ladder-session` and `x-ladder-pinned`, and a dropped pin is
logged with the reason.

```toml
[sessions]
enabled = true
ttl = "30m"            # idle timeout; every request refreshes the pin
max_entries = 10000
header = "x-ladder-session"
```

One subtlety worth knowing: a marketplace names the sub-provider that served in
one vocabulary and accepts steering in another — `OpenRouter` reports
`DigitalOcean` but routes on `digitalocean`, and a quantized endpoint answers to
`deepinfra/fp8`. The router resolves one to the other, so a pin actually lands.

Inside a marketplace the pin cannot reach the seller itself: Surplus resells
through OpenRouter, so the provider that served (`Morph`, `BaseTen`, ...) is two
hops away. What does reach it is the conversation's identity, so on chat
completions to Surplus and OpenRouter the session also travels as `session_id`
and `prompt_cache_key` — the keys OpenRouter's sticky routing reads, and which
OpenAI-style sellers use for their own caches. A caller's own values always win.

## Streaming

A streamed completion is relayed as it arrives. The ladder decides failover on
the upstream's status, so every non-2xx answer is still read in full and
classified as before, while a 2xx event stream is handed to the caller chunk by
chunk. The first chunk is read before the response starts, so its sub-provider
is stamped on `x-ladder-sub-provider` and pinned like a buffered answer's; usage
is read off the same bytes and recorded when the stream ends or the caller
hangs up. A stream that fails after its first byte cannot move to another rung —
the caller already has part of an answer — so it reaches the caller as it is;
one that answers 200 and then breaks or stays silent before its first byte is
a failed rung, and the ladder moves on.

Two deadlines bound an upstream call. `server.connect_timeout` (default 10 s)
fails a rung whose connection never opens, so a dead network costs seconds per
rung rather than the whole request timeout. `server.request_timeout` (default
120 s) is a silence deadline: it ends an upstream that has sent nothing for
that long, and never cuts a long answer that is still arriving.

## Counting callers per request

One router usually fronts several callers, and an upstream request is expected
to belong to exactly one of them. Whether that holds is decided by whatever
builds the request — often an application the operator does not control — and a
router that forwards bodies cannot normally tell. Batching is the usual way it
stops holding: a client that groups several callers' texts into one embeddings
`input` array sends them to the marketplace in a single call.

Give the router the prefix your caller identities share and it reports how many
**distinct** ones each request carries. One is the ordinary case; more than one
means a single upstream call mixed several callers, which is worth knowing.

```toml
[markers]
prefix = "acct-"       # tokens starting with this are caller identities
warn_above = 1         # warn when one request carries more than this
scan_cap = 16          # stop counting a body past this many
```

Every request logs `markers=<n>`, and one above `warn_above` logs a warning
naming the ladder and the count. A run of `markers=0` means the caller stopped
labelling its requests, which is a different problem from the feature being off.

**Only the number is recorded.** The matched tokens are never logged, returned
or stored, and neither is any part of the body — an operator investigating a
mixed request gets a count and somewhere to look, not a copy of the content.
Counting is off entirely unless `prefix` is set, and no body is scanned then.

## Refusing requests by system prompt

Some requests should never leave the router: a caller's background job that was
meant to be switched off, say, and must stay off even if the caller's own setting
drifts back on. They are usually recognisable by a fixed instruction at the
start of the system prompt, and the router can turn them away by that alone.

```toml
[refuse]
system_prefixes = ["You are a summarisation engine"]
```

A chat request (any of the three chat wires) whose system prompt starts with a
listed prefix is answered `403` before a ladder is looked up, so no provider is
called and nothing is billed. Matching is case-sensitive, on the start of the
prompt only, after leading whitespace; a blank entry is ignored rather than
refusing everything. The log line names the ladder and the index of the rule
that matched, never the prompt or any other part of the request. Embeddings,
image and video requests are never refused here.

## What a call cost, where clients look for it

Clients that budget a run read `usage.cost`, the field OpenRouter fills with
what a call charged. Surplus never fills it with its own charge — a buffered
answer carries the seller's `cost: 0` beside `is_byok: true`, and a streamed one
carries no `cost` at all — so every Surplus call would look free. On Surplus's
chat completions the router therefore writes Surplus's charge, in dollars, into
`usage.cost`: from `usage.buyer_cost_micro` in the body, else from the
`x-si-buyer-cost-micro` header. In a stream only the usage event is rewritten;
every other byte passes through as it came.

## Usage feed

Every call a rung serves is logged once with what it cost — `ladder`, `rung`,
`provider`, `model`, `surface`, `prompt_tokens`, `completion_tokens`,
`actual_usd` (what the account was charged), `market_usd` (the list price of
the same call) and `market_source` (where that came from). The figures are read from the upstream's own answer, after the
caller's response is built and on a task of its own, so reading them never
delays or alters what the caller receives. Never any prompt or completion text.

| Provider | `actual_usd` | `market_usd` |
| --- | --- | --- |
| Surplus | `usage.buyer_cost_micro` ÷ 10⁶, else the `x-si-buyer-cost-micro` header | `usage.cost_details.upstream_inference_cost`, else tokens × list price |
| `OpenRouter` | `usage.cost` | `usage.cost` |
| direct providers | unknown | unknown |

A streamed answer is read through an incremental tap that holds one line at a
time and parses only the `data:` events naming `usage` — the final chunk on a
chat stream, `response.completed` on Responses, `message_start` and
`message_delta` on Anthropic. It reads the same bytes the caller is handed
(today the router reads an upstream answer in full before relaying it, stream
or not; the tap adds no buffering of its own). Anything a response does not
state is `null`, never estimated — with one exception.

Surplus states `cost_details.upstream_inference_cost` for some sellers only,
and where it does, it is exactly the token counts at the model's list price.
So a Surplus call without one is priced that way: `prompt_tokens` and
`completion_tokens`, each at its own rate, from the undiscounted
`direct_input_per_1m` / `direct_output_per_1m` the order book already quotes
(read by the price refresher, never fetched per call). `market_source` says
which happened: `reported`, `list_price`, or `null` when `market_usd` is. A
reported figure always wins; a missing token count, a model with no per-token
list price (embedding, image and video models are priced per unit), or a price
table entry older than `pricing.stale_after` leaves `market_usd` `null`.

To also post the records somewhere, add a `[usage_sink]` (see
`config.example.toml` for every knob):

```toml
[usage_sink]
url = "https://backend.example/internal/memory/model-usage"
token_env = "LADDER_USAGE_FEED_TOKEN"   # bearer token, read from the environment
```

Records are batched (`max_batch`, `flush_interval`) and posted as
`{"records": [...]}` with `Authorization: Bearer <token>`; each carries a random
v4 `id` and an RFC 3339 `at`, so a receiver can ignore a batch a retry repeats.
Delivery is best-effort: a transport error, 5xx, 408 or 429 is retried with
doubling backoff up to `max_retries` times and then dropped with a warning; any
other refusal is dropped at once; a full queue (`queue_size`) drops new records
and logs how many on the next flush. Without the section, or with the token
variable unset, nothing is posted and nothing else changes.

## Direct providers

Not every model is resold. `kind = "mistral"` reaches Mistral's own API, where
there is one seller: no order book, no balance to poll, and nothing for a
ceiling to bind against — so a ceiling on such a provider or its rungs is
refused at load time rather than silently skipping every rung under it for
missing price data. A rung here is a choice of model.

```toml
[providers.mistral]
kind = "mistral"
base_url = "https://api.mistral.ai"
api_key_env = "MISTRAL_API_KEY"

[[ladders]]
name = "scribe"
  [[ladders.rungs]]
  provider = "mistral"
  model = "labs-leanstral-1-5"

  # If Mistral cannot serve, return an answer from the uncapped emergency rung.
  [ladders.fallback]
  provider = "surplus"
  model = "deepseek-v4-flash"
```

A ladder of one rung is how this router says "this model or nothing". Mistral
serves the OpenAI chat-completions and embeddings surfaces, and publishes
neither `/v1/messages` nor `/v1/responses` — so a request on either of those
wires is declined before it is sent rather than translated, and the error names
the surface that was declined.

`kind = "venice"` is the same shape for a different reason. Venice's uncensored
model *is* resold, but whether a given marketplace still carries it next month
is that marketplace's policy decision rather than a fact the router can lean on.
So the `uncensored` ladder buys it on Surplus when Surplus is cheap and falls
back to the house that publishes it when Surplus cannot serve:

```toml
[providers.venice]
kind = "venice"
base_url = "https://api.venice.ai"
api_key_env = "VENICE_INFERENCE_KEY"

[[ladders]]
name = "uncensored"
  [[ladders.rungs]]
  provider = "surplus"
  model = "venice-uncensored-1.2"
  max_cost_per_1m = 0.30

  [[ladders.rungs]]
  provider = "venice"
  model = "venice-uncensored-1-2"
```

The two spellings are the same model: a rung names it in its provider's own
convention, and the marketplace writes the version with a dot where the house
writes it with a hyphen.

Both rungs are the same model, so nothing is traded away by falling through —
only the discount is. The order comes out of the engine rather than the file: an
unpriced rung has nothing to divide by its multiplier, so it ranks behind every
rung that could be measured, and the direct rung serves exactly when the resold
one is over its ceiling, stale, rate-limited, or gone.

One Venice-specific rewrite travels with every request: Venice prepends a system
prompt of its own unless told not to, and a tier that picked this model and
silently got that framing on top of it is not the tier that was picked — so the
router sets `venice_parameters.include_venice_system_prompt` to `false`. A
caller who sends their own `venice_parameters` keeps every key they set.

## Marketplaces

Both marketplaces are supported — see [Direct providers](#direct-providers) for
the third kind — and their differences are real rather than cosmetic.
`docs/specs/marketplace-apis.md` records what each API actually does, verified
live — including two findings that shaped the design:

- **Surplus ignores its own documented price cap.** `max_price_per_1m` and
  `X-Max-Price-Per-1M` have no observable effect. The `/min{N}/` path prefix
  does bind, so a dollar ceiling is restated as the equivalent minimum discount
  against the model's direct price.
- **`OpenRouter` enforces `provider.max_price` properly**, answering an
  unsatisfiable ceiling with a 404 that the router reads as "this rung is out".

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --all-targets --all-features
cargo test --all-features
```

Tests never touch the network: the selection engine is pure and takes prices and
balances as arguments, and everything else runs against loopback servers
impersonating the marketplaces. See [`AGENTS.md`](AGENTS.md) for the full
working agreement.
