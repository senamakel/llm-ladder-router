//! Configuration types deserialized from `config.toml`.
//!
//! Credentials are named by environment variable rather than inlined, so a
//! `config.toml` stays safe to commit while `.env` holds the secret.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

/// The whole router configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the proxy listens.
    #[serde(default)]
    pub server: Server,
    /// Marketplaces the ladders may draw on, keyed by the name rungs refer to.
    pub providers: BTreeMap<String, Provider>,
    /// How often price data is refreshed and when it goes stale.
    #[serde(default)]
    pub pricing: Pricing,
    /// How often account balances are polled, and the floor below which a
    /// provider is considered spent.
    #[serde(default)]
    pub credits: Credits,
    /// How long a conversation stays pinned to the rung that served it.
    #[serde(default)]
    pub sessions: Sessions,
    /// How a rate-limited rung is taken out of service and put back.
    #[serde(default)]
    pub rate_limits: RateLimits,
    /// How a request's caller identities are recognised, for counting how many
    /// one request carries. Off unless a prefix is set.
    #[serde(default)]
    pub markers: crate::markers::Markers,
    /// Requests refused before any upstream call, by the start of their
    /// system prompt. Off unless a prefix is listed.
    #[serde(default)]
    pub refuse: crate::refusal::Refuse,
    /// Where per-call cost records are posted. Off when absent: served calls
    /// are logged with their figures either way.
    #[serde(default)]
    pub usage_sink: Option<crate::usage::UsageSink>,
    /// The ladders, in no particular order; requests select one by name.
    pub ladders: Vec<Ladder>,
}

/// Proxy listener settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The socket address to bind.
    #[serde(default = "Server::default_bind")]
    pub bind: String,
    /// How long an upstream may go without sending a byte before the attempt
    /// is considered failed and the ladder advances.
    ///
    /// A silence deadline, not a total one. Before streams were relayed as
    /// they arrive this bounded the whole call, which was the same thing; now
    /// a total bound would cut a long answer that is still arriving — a
    /// ten-thousand-token completion runs for over a minute — while a silence
    /// bound only ends an upstream that has actually stalled. A buffered answer
    /// sends nothing until it is done, so for it this is still the whole call.
    #[serde(default = "Server::default_request_timeout", with = "humantime_serde")]
    pub request_timeout: Duration,
    /// How long opening a connection to an upstream may take.
    ///
    /// Without its own bound a connection that never opens waits out the whole
    /// [`Server::request_timeout`], once per rung: measured 2026-10-12, a
    /// thirty-minute loss of outbound network turned every request into a
    /// 680–780 s walk down the ladder before it failed. A connection that has
    /// not opened in this long is not going to, and the next rung deserves the
    /// time instead.
    #[serde(default = "Server::default_connect_timeout", with = "humantime_serde")]
    pub connect_timeout: Duration,
    /// The key callers must present to use this router.
    ///
    /// Accepted as `Authorization: Bearer <key>` or, for the Anthropic surface,
    /// `x-api-key: <key>`. When unset the router accepts every caller, which is
    /// only appropriate on a loopback bind.
    pub api_key: Option<String>,
    /// An environment variable to read the caller key from instead of writing
    /// it into the file.
    ///
    /// Takes precedence over [`Server::api_key`] when the variable is set and
    /// non-empty.
    pub api_key_env: Option<String>,
}

impl Server {
    /// The key callers must present, resolved from the environment first and
    /// the configuration file second.
    ///
    /// Returns `None` when neither is set, meaning the router is unauthenticated.
    #[must_use]
    pub fn resolved_api_key(&self) -> Option<String> {
        self.api_key_env
            .as_ref()
            .and_then(|variable| std::env::var(variable).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.api_key
                    .as_ref()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            })
    }
}

impl Server {
    fn default_bind() -> String {
        "127.0.0.1:6969".to_string()
    }

    fn default_request_timeout() -> Duration {
        Duration::from_secs(120)
    }

    fn default_connect_timeout() -> Duration {
        Duration::from_secs(10)
    }
}

impl Default for Server {
    fn default() -> Self {
        Self {
            bind: Self::default_bind(),
            request_timeout: Self::default_request_timeout(),
            connect_timeout: Self::default_connect_timeout(),
            api_key: None,
            api_key_env: None,
        }
    }
}

/// Which marketplace dialect a provider speaks.
///
/// This is not cosmetic: each marketplace has its own price-cap mechanism, its
/// own order-book endpoint, and its own set of errors that mean "advance the
/// ladder". Sending one dialect's request shape to the other is a bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `OpenRouter`, which enforces `provider.max_price` directly.
    ///
    /// Spelled as one word, which is how the marketplace spells itself;
    /// `open_router` is accepted too so a `snake_case` habit is not punished.
    #[serde(rename = "openrouter", alias = "open_router")]
    OpenRouter,
    /// Surplus Intelligence, whose cap is expressed as a minimum discount.
    Surplus,
    /// Mistral's own API, reached directly rather than through a reseller.
    ///
    /// The odd one out, and the reason [`ProviderKind::is_marketplace`] exists:
    /// there is one seller, so there is no order book to read, no balance to
    /// poll, and nothing for a price ceiling to bind against. A rung on it is a
    /// choice of model, not a price. It is here for models no marketplace
    /// carries — Leanstral being the one that prompted it.
    Mistral,
    /// Venice's own API, reached directly rather than through a reseller.
    ///
    /// Direct for the same reasons as [`ProviderKind::Mistral`] — one seller,
    /// no order book, no balance to poll — but it is here for a different one.
    /// The model it serves is the uncensored one, whose presence on any given
    /// marketplace is a matter of that marketplace's policy this week, so a
    /// rung at the house that publishes it is the floor under a tier that would
    /// otherwise disappear when a reseller changes its mind.
    Venice,
}

impl ProviderKind {
    /// Whether this provider resells many sub-providers at prices that move.
    ///
    /// The whole of the price machinery — order books, ceilings, discounts,
    /// balance polling — applies to a marketplace and is meaningless against a
    /// direct endpoint. Asking the question once here keeps every caller from
    /// growing its own `match`.
    #[must_use]
    pub fn is_marketplace(self) -> bool {
        match self {
            Self::OpenRouter | Self::Surplus => true,
            Self::Mistral | Self::Venice => false,
        }
    }
}

/// One marketplace the router can dispatch to.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// The dialect this provider speaks.
    pub kind: ProviderKind,
    /// The API root, without a trailing slash.
    pub base_url: String,
    /// The environment variable holding this provider's bearer token.
    pub api_key_env: String,
    /// The most any rung on this provider may pay, in USD per million tokens.
    ///
    /// Both marketplaces resell many sub-providers at prices that move
    /// independently, so this is the ceiling that holds regardless of which
    /// ladder a request took. It combines with [`Rung::max_cost_per_1m`] by
    /// taking the tighter of the two.
    pub max_cost_per_1m: Option<f64>,
    /// Extra headers sent on every request, such as `OpenRouter` attribution.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

/// Price-refresh policy.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    /// How often to re-read every referenced model's price data.
    #[serde(default = "Pricing::default_refresh", with = "humantime_serde")]
    pub refresh: Duration,
    /// How old price data may be before a capped rung is skipped rather than
    /// admitted on a guess.
    #[serde(default = "Pricing::default_stale_after", with = "humantime_serde")]
    pub stale_after: Duration,
}

impl Pricing {
    fn default_refresh() -> Duration {
        Duration::from_secs(15 * 60)
    }

    fn default_stale_after() -> Duration {
        Duration::from_secs(60 * 60)
    }
}

impl Default for Pricing {
    fn default() -> Self {
        Self {
            refresh: Self::default_refresh(),
            stale_after: Self::default_stale_after(),
        }
    }
}

/// Balance-polling policy.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credits {
    /// How often to re-read every provider's remaining balance.
    #[serde(default = "Credits::default_refresh", with = "humantime_serde")]
    pub refresh: Duration,
    /// A provider whose remaining balance is below this is skipped entirely.
    #[serde(default)]
    pub min_balance_usd: f64,
}

impl Credits {
    fn default_refresh() -> Duration {
        Duration::from_secs(5 * 60)
    }
}

impl Default for Credits {
    fn default() -> Self {
        Self {
            refresh: Self::default_refresh(),
            min_balance_usd: 0.0,
        }
    }
}

/// Sticky-routing policy for conversations.
///
/// Prompt caches are warm only where the prefix was already seen, so keeping a
/// thread on one rung and one sub-provider is usually worth more than the small
/// price differences between rungs the budget already allows.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sessions {
    /// Whether to pin conversations at all.
    #[serde(default = "Sessions::default_enabled")]
    pub enabled: bool,
    /// How long an idle session keeps its pin. Every request refreshes it, so
    /// this expires abandoned conversations rather than active ones.
    #[serde(default = "Sessions::default_ttl", with = "humantime_serde")]
    pub ttl: Duration,
    /// The most sessions to remember at once, oldest evicted first.
    ///
    /// Sessions are named by callers and never explicitly closed, so without a
    /// bound this would grow for the life of the process.
    #[serde(default = "Sessions::default_max_entries")]
    pub max_entries: usize,
    /// The request header carrying the session or thread identifier.
    #[serde(default = "Sessions::default_header")]
    pub header: String,
}

impl Sessions {
    fn default_enabled() -> bool {
        true
    }

    fn default_ttl() -> Duration {
        Duration::from_secs(30 * 60)
    }

    fn default_max_entries() -> usize {
        10_000
    }

    fn default_header() -> String {
        "x-ladder-session".to_string()
    }
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            enabled: Self::default_enabled(),
            ttl: Self::default_ttl(),
            max_entries: Self::default_max_entries(),
            header: Self::default_header(),
        }
    }
}

/// What to do with a rung that answers 429.
///
/// A rate limit is the upstream saying "not now", which is a fact about the
/// next few seconds rather than about this one request. Remembering it is the
/// difference between one wasted round trip and one per request until the
/// limit lifts.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimits {
    /// How long a rate-limited rung is skipped when the upstream did not say.
    #[serde(default = "RateLimits::default_cooldown", with = "humantime_serde")]
    pub cooldown: Duration,
    /// The longest `Retry-After` that will be honoured.
    ///
    /// A header asking for an hour would otherwise take a rung out of its
    /// ladder for an hour on the strength of one busy minute, and a ladder
    /// whose good rungs are all parked is one serving from its worst.
    #[serde(default = "RateLimits::default_max_cooldown", with = "humantime_serde")]
    pub max_cooldown: Duration,
}

impl RateLimits {
    fn default_cooldown() -> Duration {
        Duration::from_secs(30)
    }

    fn default_max_cooldown() -> Duration {
        Duration::from_secs(5 * 60)
    }

    /// The cooldown to apply, given whatever the upstream asked for.
    ///
    /// The upstream's own number wins when it gave one, clamped to
    /// [`Self::max_cooldown`]; otherwise the configured default applies.
    #[must_use]
    pub fn cooldown_for(&self, retry_after: Option<Duration>) -> crate::cooldown::Cooled {
        match retry_after {
            Some(requested) => crate::cooldown::Cooled {
                duration: requested.min(self.max_cooldown),
                requested: true,
            },
            None => crate::cooldown::Cooled {
                duration: self.cooldown,
                requested: false,
            },
        }
    }
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            cooldown: Self::default_cooldown(),
            max_cooldown: Self::default_max_cooldown(),
        }
    }
}

/// Which token price a rung's ceiling applies to.
///
/// Output tokens dominate the bill for most workloads, so that is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// Compare against the completion (output) price alone.
    #[default]
    Completion,
    /// Compare against the prompt (input) price alone.
    Prompt,
    /// Compare against the mean of prompt and completion prices.
    Blended,
}

/// Which API surface a ladder answers on.
///
/// A ladder is a set of interchangeable models, and an embedding model is not
/// interchangeable with a chat model: the request bodies differ, the responses
/// differ, and pointing one at the other's endpoint is a 400 nothing downstream
/// can recover from. Declaring the surface is what lets the router refuse that
/// at the door — and at load time, refuse a ceiling the embeddings surface
/// cannot enforce, or one written in the wrong unit for a media surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    /// Chat completions and Anthropic messages, the default.
    #[default]
    Chat,
    /// `OpenAI`-format embeddings, at `/v1/embeddings`.
    ///
    /// There is no Anthropic counterpart, so this surface has exactly one wire
    /// format.
    Embeddings,
    /// `OpenAI`-format image generation, at `/v1/images/generations`.
    ///
    /// Priced per image (or per megapixel) rather than per token, which is why
    /// its rungs carry [`Rung::max_cost_per_unit`] and not
    /// [`Rung::max_cost_per_1m`].
    Images,
    /// Video generation, at `/v1/video/generations`.
    ///
    /// Asynchronous upstream: the request answers with a job, and the job is
    /// polled and cancelled through `GET` and `DELETE` on the same path plus
    /// its id. Priced per job.
    Video,
}

/// What a ceiling on a surface is denominated in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceUnit {
    /// USD per million tokens, the token surfaces' unit.
    MillionTokens,
    /// USD per media unit — an image, a megapixel, or a video job.
    MediaUnit,
}

impl std::fmt::Display for PriceUnit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MillionTokens => formatter.write_str("Mtok"),
            Self::MediaUnit => formatter.write_str("unit"),
        }
    }
}

impl Surface {
    /// Whether a ceiling on this surface can actually be enforced.
    ///
    /// Neither marketplace publishes a price filter for embeddings — Surplus's
    /// `/min{N}/` prefix 404s on `/v1/embeddings`, and `OpenRouter` has no
    /// embedding models at all — so a ceiling here would be a number that reads
    /// like a limit and binds nothing. The same prefix does exist on both media
    /// routes, so those are capped like chat, only in a different unit.
    #[must_use]
    pub fn is_cappable(self) -> bool {
        match self {
            Self::Chat | Self::Images | Self::Video => true,
            Self::Embeddings => false,
        }
    }

    /// Whether this surface is billed per media unit rather than per token.
    ///
    /// Decides which ceiling field a rung may carry, whether the provider's
    /// per-token ceiling is inherited, and how a price is labelled when a skip
    /// is explained.
    #[must_use]
    pub fn is_media(self) -> bool {
        match self {
            Self::Images | Self::Video => true,
            Self::Chat | Self::Embeddings => false,
        }
    }

    /// The unit a ceiling on this surface is written in.
    #[must_use]
    pub fn price_unit(self) -> PriceUnit {
        if self.is_media() {
            PriceUnit::MediaUnit
        } else {
            PriceUnit::MillionTokens
        }
    }
}

/// An ordered list of rungs tried in sequence.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ladder {
    /// The name a request uses to select this ladder.
    pub name: String,
    /// Other names this ladder also answers to.
    ///
    /// A client names the model it wants, and different clients name the same
    /// intent differently — `chat-v1` and `flash` are one ladder, not two. The
    /// alternative, a copy of the whole ladder under each name, is what this
    /// exists to replace: the copies drift, and a name nobody remembered to
    /// copy is a request the router refuses outright.
    ///
    /// An alias never shadows a real ladder name; see [`super::Config::ladder`]
    /// for the resolution order, and validation refuses a collision at load
    /// time rather than resolving one silently.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Which API surface this ladder answers on.
    ///
    /// Unset means [`Surface::Chat`], so every ladder written before embeddings
    /// existed keeps behaving exactly as it did.
    #[serde(default)]
    pub surface: Surface,
    /// Which price the rung ceilings apply to.
    #[serde(default)]
    pub cost_basis: CostBasis,
    /// How hard every rung of this ladder should think, when the caller did not
    /// say.
    ///
    /// This is what makes a ladder a *reasoning depth* rather than only a price
    /// band: a caller selects `max-reasoning` and gets the deepest setting each
    /// rung's model supports, without having to know which model served. A rung
    /// overrides it with [`Rung::reasoning_effort`], which is the point — the
    /// accepted values differ by model family, so the one place that knows
    /// which model is about to serve is the rung naming it.
    ///
    /// A caller that sets `reasoning_effort` (or `reasoning`) itself always
    /// wins; see [`Rung::effective_reasoning_effort`].
    pub reasoning_effort: Option<String>,
    /// Fields injected into every request that did not already carry them.
    ///
    /// A default rather than an override: a caller who sets the field keeps
    /// their value. It exists so a media ladder can be square by policy —
    /// `size = "1024x1024"` on an images ladder, `aspect_ratio = "1:1"` on a
    /// video one — without every caller having to know each surface's spelling
    /// of it, but nothing restricts it to those fields or those surfaces.
    #[serde(default)]
    pub request_defaults: BTreeMap<String, toml::Value>,
    /// How long, in seconds, a video submission is watched before its job is
    /// handed to the caller, so a marketplace that accepts the job and then
    /// fails it seconds later still gets the ladder walked.
    ///
    /// A video job is accepted with a 202 before any seller has looked at it,
    /// and the marketplace may then fail it with `provider_unavailable` ten
    /// seconds on -- which is what the cheapest rung did on every job on
    /// 2026-09-14 while the rung beside it rendered fine. Without this the
    /// router's failover ends at the 202 and the caller is left polling a
    /// job that was dead on arrival. Within the window the job is polled
    /// every couple of seconds; one that fails on the marketplace's account
    /// parks the rung and the walk continues, one that a seller has picked
    /// up is handed over at once, and one still queued when the window ends
    /// is handed over as it is. Zero turns the watch off. Ignored on any
    /// surface but video.
    #[serde(default = "default_job_confirm_secs")]
    pub job_confirm_secs: u64,
    /// The context window, in tokens, this ladder advertises on `/v1/models`.
    ///
    /// Unset, the router advertises the smallest window the marketplaces list
    /// for this ladder's rungs, since any rung may serve. Clients size their
    /// own context management by it: an agent harness that cannot learn a
    /// model's window has to assume the worst, and `OpenHuman`'s assumes it by
    /// rewriting its history on every turn, which costs the prompt cache on
    /// every call. Set it to pin a smaller window than the models allow.
    #[serde(default)]
    pub context_length: Option<u64>,
    /// The rungs, tried first to last.
    pub rungs: Vec<Rung>,
    /// An uncapped rung attempted only after every normal rung is unavailable
    /// or has failed upstream.
    ///
    /// It never participates in normal ranking and does not inherit any
    /// provider ceiling, but it remains subject to credential, balance,
    /// cooldown, and wire-format availability checks.
    pub fallback: Option<Rung>,
}

fn default_job_confirm_secs() -> u64 {
    20
}

impl Ladder {
    /// The ceiling that applies to one of this ladder's rungs, once the
    /// surface has had its say.
    ///
    /// An embeddings ladder has no ceiling at any rung: an explicit one is
    /// refused at load time, and an inherited provider ceiling is dropped here
    /// rather than silently skipping every rung for want of a filter that does
    /// not exist.
    ///
    /// A media ladder's ceiling is the rung's own [`Rung::max_cost_per_unit`],
    /// in USD per image or per job. The provider ceiling is in USD per million
    /// tokens and is not inherited: a number in the wrong unit is not a looser
    /// limit, it is no limit at all, and one that happened to be small would
    /// silently price out every seller.
    #[must_use]
    pub fn cap_for(&self, rung: &Rung, provider_cap: Option<f64>) -> Option<f64> {
        if !self.surface.is_cappable() {
            return None;
        }
        if self.surface.is_media() {
            return rung.max_cost_per_unit;
        }
        rung.effective_cap(provider_cap)
    }

    /// Fills in every [`Ladder::request_defaults`] field the body lacks.
    ///
    /// Only a JSON object is touched, and only keys it does not already have;
    /// a caller's own value always wins.
    pub fn apply_request_defaults(&self, body: &mut serde_json::Value) {
        let Some(object) = body.as_object_mut() else {
            return;
        };
        for (key, value) in &self.request_defaults {
            if object.contains_key(key) {
                continue;
            }
            // A TOML value is a strict subset of what JSON can carry, so this
            // conversion cannot fail for anything the parser accepted; the
            // fallback is unreachable and only keeps the signature total.
            let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
            object.insert(key.clone(), value);
        }
    }

    /// The effort that applies to one of this ladder's rungs.
    #[must_use]
    pub fn effort_for(&self, rung: &Rung) -> Option<String> {
        rung.effective_reasoning_effort(self.reasoning_effort.as_deref())
    }
}

/// One (provider, model, ceiling) step of a ladder.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rung {
    /// The key into [`Config::providers`].
    pub provider: String,
    /// The model slug, in that provider's own naming convention.
    pub model: String,
    /// The most this rung may pay, in USD per million tokens. A rung with no
    /// ceiling of its own inherits the provider's, and a rung with neither
    /// admits any seller and is the quality preference.
    ///
    /// Only on a token surface; a media rung is refused at load time for
    /// carrying one, because per-Mtok is not the unit it is billed in.
    pub max_cost_per_1m: Option<f64>,
    /// The most this rung may pay per media unit — per image on an images
    /// ladder, per job on a video ladder — in USD.
    ///
    /// Only on a media surface, and never inherited from the provider, whose
    /// ceiling is per million tokens. Enforced the same way as the token
    /// ceiling: restated as a minimum discount off the model's direct price.
    pub max_cost_per_unit: Option<f64>,
    /// Sub-providers to prefer when the marketplace supports steering.
    ///
    /// On `OpenRouter` this is `provider.order`, an endpoint slug or tag; on
    /// Surplus it is `provider_order`, a seller family id such as `venice`.
    /// Either way the named sellers are tried first and the rest stay
    /// reachable behind them.
    #[serde(default)]
    pub prefer: Vec<String>,
    /// The only sub-providers this rung may be served by, on `OpenRouter` or
    /// Surplus.
    ///
    /// Where [`Rung::prefer`] is an order with fallbacks allowed, this is a
    /// fence, and admission and pricing consider only these sellers. On
    /// `OpenRouter` the request carries `provider.only` with `allow_fallbacks`
    /// off, and an entry is a provider slug (`wafer`, every endpoint it runs)
    /// or an endpoint tag (`wafer/us`, that one). On Surplus it carries the
    /// `provider` allow-list, and an entry is a seller family id (`venice`).
    ///
    /// When none of them can serve, the rung fails and the ladder advances,
    /// rather than the marketplace quietly substituting a seller. That is the
    /// point, and also the cost: a fenced rung has no in-marketplace failover,
    /// so a ladder that must not 502 wants a `fallback` beside it.
    ///
    /// Refused at load time on any other provider, which has no way to carry
    /// it; ignoring it there would quietly unfence the rung.
    #[serde(default)]
    pub only: Vec<String>,
    /// What this rung's model is worth, as a multiple of a baseline model's
    /// price.
    ///
    /// The engine ranks rungs by `price / score_multiplier` and takes the
    /// lowest, so this is the answer to "how many times the cheap model's price
    /// is this one still worth paying". A rung at `2.0` wins over a baseline
    /// rung whenever it is under twice the price, and loses when it is not.
    ///
    /// It is a property of the rung rather than of the model on purpose: the
    /// same model is worth more on a ladder built for depth than on one built
    /// for throughput, and that difference is exactly what a ladder is for.
    ///
    /// Unset means `1.0`, so a ladder that never mentions it ranks purely on
    /// price.
    pub score_multiplier: Option<f64>,
    /// How hard this rung's model should think, overriding the ladder's default.
    ///
    /// Spelled per rung because the accepted values are a property of the model
    /// family, not of the ladder: `xhigh` is understood by some reasoning
    /// models and rejected by others, and a rejected value is a 400 the caller
    /// owns — which the failover loop returns rather than stepping past. So the
    /// rung that names the model names the value that model accepts.
    pub reasoning_effort: Option<String>,
}

impl Rung {
    /// What this rung's model is worth relative to a baseline, defaulting to
    /// `1.0` for a rung that does not say.
    #[must_use]
    pub fn effective_score_multiplier(&self) -> f64 {
        self.score_multiplier.unwrap_or(1.0)
    }

    /// The effort that actually applies to this rung, the rung's own overriding
    /// the ladder's default.
    ///
    /// `None` means neither was set and the request is relayed with whatever
    /// the caller sent, which is the behaviour every ladder had before this
    /// field existed.
    #[must_use]
    pub fn effective_reasoning_effort(&self, ladder_default: Option<&str>) -> Option<String> {
        self.reasoning_effort
            .clone()
            .or_else(|| ladder_default.map(str::to_string))
    }

    /// The ceiling that actually applies to this rung, in USD per million
    /// tokens.
    ///
    /// A rung ceiling and a provider ceiling are both upper bounds, so the
    /// tighter one wins. `None` means neither was set and any seller is
    /// admitted.
    #[must_use]
    pub fn effective_cap(&self, provider_cap: Option<f64>) -> Option<f64> {
        match (self.max_cost_per_1m, provider_cap) {
            (Some(rung), Some(provider)) => Some(rung.min(provider)),
            (rung, None) => rung,
            (None, provider) => provider,
        }
    }
}
