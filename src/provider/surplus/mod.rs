//! The Surplus Intelligence dialect.
//!
//! Surplus publishes a full order book without authentication, which makes
//! local admission checks cheap and accurate. What it does not offer is a
//! working absolute price ceiling: `max_price_per_1m` and `X-Max-Price-Per-1M`
//! are both documented and both observably inert. The mechanism that does bind
//! is the `/min{N}/` path prefix, which filters sellers by their discount
//! against the model's direct price — so a rung's dollar ceiling is restated as
//! the equivalent discount before dispatch. See `docs/specs/marketplace-apis.md`.

pub mod cost;

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::ladder::Chosen;
use crate::pricing::{ListPrice, ModelPrices, Offer};
use crate::provider::types::{Disposition, Wire};

/// Surplus quotes money as an integer number of micro-USD, as a string.
const MICRO_USD: f64 = 1_000_000.0;

/// `GET /api/markets/{model}`.
#[derive(Debug, Deserialize)]
struct OrderBook {
    offers: Vec<MarketOffer>,
}

#[derive(Debug, Deserialize)]
struct MarketOffer {
    /// The seller's display name, such as `Venice AI`.
    provider: Option<String>,
    /// The seller's family id, such as `venice`: the spelling Surplus's
    /// `provider` and `provider_order` request fields accept.
    provider_id: Option<String>,
    /// Micro-USD per million tokens.
    price_input_per_1m: Option<f64>,
    /// Micro-USD per million tokens.
    price_output_per_1m: Option<f64>,
    /// The undiscounted input price the offer is quoted against, micro-USD
    /// per million tokens: the model's list price, the same on every offer.
    direct_input_per_1m: Option<f64>,
    /// The undiscounted price the offer is quoted against, micro-USD per
    /// million tokens.
    direct_output_per_1m: Option<f64>,
    /// Micro-USD per [`MarketOffer::media_unit`], for a model that is not
    /// billed per prompt and completion token.
    media_unit_price: Option<f64>,
    /// The undiscounted counterpart of [`MarketOffer::media_unit_price`].
    direct_media_unit_price: Option<f64>,
    /// What a media unit is: `1M tokens` for an embedding model, `image` or
    /// `megapixel` for an image one, `job` for a video one. See
    /// [`MarketOffer::price`].
    media_unit: Option<String>,
    #[serde(default)]
    available: bool,
    #[serde(default)]
    healthy: bool,
}

impl MarketOffer {
    /// One of this offer's prices, in micro-USD per unit, falling back to the
    /// media-unit price when the per-token fields are zero.
    ///
    /// A model that is not billed per prompt and completion token is quoted in
    /// `media_unit_price` with `price_input_per_1m` and `price_output_per_1m`
    /// left at zero — measured across all 175 offers on `venice-embed-1`, where
    /// the unit is `1M tokens`, and across every image and video model, where
    /// it is `image`, `megapixel` or `job`. Read naively that is a market full
    /// of free sellers, which would give the rung a floor of zero and rank it
    /// ahead of every honestly-priced rung it competes with.
    ///
    /// The unit is not checked, only that one was published: a ladder's rungs
    /// share a surface and therefore a unit, so a per-image price is compared
    /// only against other per-image prices and a per-token one only against
    /// per-token ones. A per-megapixel image model beside a per-image one is
    /// the single mixed case, and at the square default one image is 1.05
    /// megapixels, close enough to treat as the same unit. An offer that
    /// publishes neither form is left at zero, exactly as a chat offer with
    /// missing fields is today — the marketplace does carry genuinely free
    /// models.
    ///
    /// The caller decides what `media` is, which is how a seller quoting no
    /// price of its own falls back to the undiscounted one rather than to zero:
    /// five of the 175 live offers on `venice-embed-1` are in that state, and
    /// one usable seller reading as free is enough to make the whole rung's
    /// floor zero and rank it ahead of every priced rung it competes with. The
    /// direct price is the honest reading of "this seller published no
    /// discount", and it errs upward, which is the safe direction for a number
    /// a ceiling is compared against.
    fn price(&self, per_token: Option<f64>, media: Option<f64>) -> f64 {
        let per_token = per_token.unwrap_or(0.0);
        if per_token > 0.0 {
            return per_token;
        }
        if self.media_unit.is_some() {
            return media.unwrap_or(0.0);
        }
        per_token
    }
}

/// `GET /v1/buyer/me`.
///
/// Field names are the wire's, suffix and all.
#[derive(Debug, Deserialize)]
#[allow(clippy::struct_field_names)]
struct BuyerProfile {
    /// Micro-USD, as a string.
    balance_usdc: Option<String>,
    /// Micro-USD, as a string. A spending allowance below the balance is the
    /// real limit.
    allowance_usdc: Option<String>,
    /// Micro-USD, as a string: prepaid credit, spent before the wallet is.
    ///
    /// A top-up lands here, not in `balance_usdc`, and every media job on
    /// 2026-09-14 was billed from it. A profile reading
    /// `balance_usdc: "0", credit_balance_usdc: "18812853"` is a buyer with
    /// nineteen dollars to spend, and a floor that reads only the wallet
    /// turned that into "balance $0.00 is below the $0.50 floor" on every
    /// rung while the marketplace would have served.
    credit_balance_usdc: Option<String>,
}

/// Parses an order book into normalized offers.
///
/// # Errors
///
/// Returns [`Error::UnreadablePayload`] if the body does not match the schema.
pub fn parse_order_book(body: &[u8]) -> Result<ModelPrices> {
    let book: OrderBook = serde_json::from_slice(body).map_err(|_| Error::UnreadablePayload {
        provider: "surplus".to_string(),
        what: "order book".to_string(),
    })?;

    let list_price = list_price(&book.offers);
    let offers = book
        .offers
        .into_iter()
        .map(|offer| {
            let quoted = offer.media_unit_price.or(offer.direct_media_unit_price);
            let prompt = offer.price(offer.price_input_per_1m, quoted);
            let completion = offer.price(offer.price_output_per_1m, quoted);
            let direct = offer.price(offer.direct_output_per_1m, offer.direct_media_unit_price);
            Offer {
                provider: offer
                    .provider
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                // Surplus steers on a seller family, not an individual offer,
                // so the family id is the slug a fence or a pin names.
                tag: offer.provider_id.clone().filter(|id| !id.trim().is_empty()),
                prompt_per_1m: prompt / MICRO_USD,
                completion_per_1m: completion / MICRO_USD,
                // Kept as `None` when nothing was published, so
                // `discount_floor_pct` still skips an offer it cannot compute a
                // ratio against rather than dividing by a zero it invented.
                direct_completion_per_1m: (offer.direct_output_per_1m.is_some()
                    || offer.direct_media_unit_price.is_some())
                .then_some(direct / MICRO_USD),
                usable: offer.available && offer.healthy,
            }
        })
        .collect();

    Ok(ModelPrices::new(offers).with_list_price(list_price))
}

/// The model's list price per token, from the undiscounted prices its offers
/// are quoted against.
///
/// Every offer quotes the same reference price — measured across all 252
/// offers on `glm-5.3-flash`, at the model's published 0.15 / 0.50 USD per
/// million — so the first offer that publishes both is the model's. A model
/// priced per media unit (an embedding, image or video model) publishes its
/// per-token direct prices as zero, and has no per-token list price.
fn list_price(offers: &[MarketOffer]) -> Option<ListPrice> {
    offers
        .iter()
        .filter(|offer| offer.media_unit.is_none())
        .find_map(|offer| {
            let prompt = offer.direct_input_per_1m?;
            let completion = offer.direct_output_per_1m?;
            let usable = |price: f64| price.is_finite() && price >= 0.0;
            (usable(prompt) && usable(completion) && prompt + completion > 0.0).then(|| ListPrice {
                prompt_per_1m: prompt / MICRO_USD,
                completion_per_1m: completion / MICRO_USD,
            })
        })
}

/// Parses a buyer profile into the spendable balance in USD: the wallet
/// (or the allowance on it, whichever is less) plus any prepaid credit.
///
/// # Errors
///
/// Returns [`Error::UnreadablePayload`] if the body does not match the schema.
pub fn parse_balance(body: &[u8]) -> Result<f64> {
    let profile: BuyerProfile =
        serde_json::from_slice(body).map_err(|_| Error::UnreadablePayload {
            provider: "surplus".to_string(),
            what: "buyer profile".to_string(),
        })?;

    let micro = |value: Option<String>| {
        value
            .as_deref()
            .and_then(|text| text.parse::<f64>().ok())
            .map(|amount| amount / MICRO_USD)
    };

    // An allowance below the balance is what actually limits spending from
    // the wallet; credit is spent regardless of the allowance.
    let credit = micro(profile.credit_balance_usdc);
    let wallet = match (micro(profile.balance_usdc), micro(profile.allowance_usdc)) {
        (Some(balance), Some(allowance)) => Some(balance.min(allowance)),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    };
    match (wallet, credit) {
        (Some(wallet), Some(credit)) => Ok(wallet + credit),
        (Some(only), None) | (None, Some(only)) => Ok(only),
        (None, None) => Err(Error::UnreadablePayload {
            provider: "surplus".to_string(),
            what: "buyer profile".to_string(),
        }),
    }
}

/// The path a model's listing lives at, relative to the base URL.
#[must_use]
pub fn model_path(model: &str) -> String {
    format!("/v1/models/{model}")
}

/// A model's context window from its `/v1/models/{model}` listing.
///
/// The order book prices a model but does not size it; the model listing
/// does, as `context_length`. `None` when the body is not a listing or names
/// no window (Surplus lists `0` for a model it has no window for).
#[must_use]
pub fn parse_context_length(body: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("context_length")?
        .as_u64()
        .filter(|tokens| *tokens > 0)
}

/// The path a model's order book lives at, relative to the base URL.
#[must_use]
pub fn order_book_path(model: &str) -> String {
    format!("/api/markets/{model}")
}

/// The path a buyer's profile lives at, relative to the base URL.
#[must_use]
pub fn balance_path() -> &'static str {
    "/v1/buyer/me"
}

/// Whether Surplus can usefully serve this surface for this request.
///
/// Everything except a **streamed** responses request. Surplus serves that
/// surface, and the non-streaming form is complete, but its event stream is
/// not: it emits `response.created`, `response.output_item.added`,
/// `response.output_text.delta` and `response.completed`, and stops there. It
/// never sends `response.output_item.done`, and the `response` on
/// `response.completed` carries no `output` array.
///
/// An agent client assembles its turn from the finished items, so it sees a
/// turn with no output and ends silently — the model's answer arrives in the
/// deltas and is discarded. That is worse than an error: the run looks like it
/// completed and produced nothing. Codex is the case in hand, and it speaks
/// only this surface, so refusing here is what lets the ladder step down to a
/// provider whose stream is complete (`OpenRouter` emits all nine events).
///
/// Refused before the round trip, in the manner of [`super::mistral::serves`],
/// so the failover loop reads it as this rung failing rather than as the
/// caller's mistake.
#[must_use]
pub fn serves(wire: Wire, streaming: bool) -> bool {
    !(wire == Wire::Responses && streaming)
}

/// The inference path for a chosen rung on a given wire format.
///
/// A rung with a ceiling routes through the `/min{N}/` prefix, which is the
/// only Surplus filter that actually binds. Note the prefix sits in a different
/// place on each surface: `/min{N}/v1/chat/completions` for `OpenAI`, but
/// `/anthropic/min{N}/v1/messages` for Anthropic. Both were verified against
/// the live API; the other orderings 404.
///
/// Embeddings have no discounted form at all. `/v1/embeddings` serves, and
/// every prefixed spelling of it — `/min{N}/v1/embeddings`,
/// `/v1/min{N}/embeddings`, `/embeddings/min{N}` — 404s, measured against the
/// live API on 2026-08-24 while `/min50/v1/chat/completions` answered on the
/// same run. That is why an embeddings ladder carries no ceiling: there is
/// nothing to express one with, and [`crate::config::Surface::is_cappable`]
/// says so at load time rather than letting a number sit in the file looking
/// like a limit.
///
/// The two media routes do take the prefix, in the leading position:
/// `/min50/v1/images/generations` answers 402 and `/min50/v1/video/generations`
/// answers 401 to an unauthenticated request, where a route that does not
/// exist answers 404. Measured 2026-09-14.
#[must_use]
pub fn inference_path(chosen: &Chosen, wire: Wire) -> String {
    let discount = match chosen.min_discount_pct {
        Some(pct) if pct > 0 => Some(pct),
        _ => None,
    };
    match (wire, discount) {
        (Wire::OpenAi, Some(pct)) => format!("/min{pct}/v1/chat/completions"),
        (Wire::OpenAi, None) => "/v1/chat/completions".to_string(),
        (Wire::Anthropic, Some(pct)) => format!("/anthropic/min{pct}/v1/messages"),
        (Wire::Anthropic, None) => "/anthropic/v1/messages".to_string(),
        // The responses surface sits under the same root as chat completions,
        // not under the `/anthropic` one, and takes the discount prefix in the
        // same leading position.
        (Wire::Responses, Some(pct)) => format!("/min{pct}/v1/responses"),
        (Wire::Responses, None) => "/v1/responses".to_string(),
        // Embeddings have no discounted spelling at all; see above.
        (Wire::Embeddings, _) => "/v1/embeddings".to_string(),
        (Wire::Images, Some(pct)) => format!("/min{pct}/v1/images/generations"),
        (Wire::Images, None) => IMAGES_PATH.to_string(),
        (Wire::Video, Some(pct)) => format!("/min{pct}/v1/video/generations"),
        (Wire::Video, None) => VIDEO_PATH.to_string(),
    }
}

/// The response header in which Surplus states what it charged for a call,
/// in micro-USD. The body's `usage.buyer_cost_micro` says the same and is
/// preferred; this is read when a body carries no usage.
pub const HEADER_BUYER_COST_MICRO: &str = "x-si-buyer-cost-micro";

/// `POST /v1/images/generations`, the undiscounted images route.
pub const IMAGES_PATH: &str = "/v1/images/generations";

/// `POST /v1/video/generations`, the undiscounted video route.
///
/// A video request answers with a `media.job` rather than a clip, and the job
/// is polled and cancelled at [`video_job_path`].
pub const VIDEO_PATH: &str = "/v1/video/generations";

/// The path a video job is polled (`GET`) and cancelled (`DELETE`) at.
///
/// Un-prefixed on purpose: the discount was applied when the job was
/// submitted, and the marketplace's own `poll_url` and `cancel_url` name this
/// spelling. Verified 2026-09-14 — `GET` on a submitted job returned the job,
/// `DELETE` moved it to `canceled`, and an unknown id is a 404 `not_found`.
#[must_use]
pub fn video_job_path(id: &str) -> String {
    format!("{VIDEO_PATH}/{id}")
}

/// Whether a 400 body is the marketplace saying it does not carry the model
/// the rung named, in either of the spellings seen on 2026-09-14:
/// `venice-recraft-v4-pro is not a valid model ID` for a model still in
/// `/v1/models`, and `The model 'gpt-5-image-mini' does not exist` for one
/// that is not. Neither is going to change by the next request, so a rung
/// that says it is parked rather than merely stepped past.
#[must_use]
pub fn is_delisted(body: &str) -> bool {
    body.contains("is not a valid model ID") || body.contains("does not exist")
}

/// The path one artifact of a finished video job is fetched from.
///
/// A finished job lists its outputs under `results[].url`, each spelled
/// `/v1/media/artifacts/{job}/{index}` on the marketplace's own host, with a
/// `content_type` beside it. Measured 2026-09-14 on a `kling-o3-standard`
/// job: one `video/mp4` artifact of about two megabytes at index 0.
#[must_use]
pub fn video_artifact_path(id: &str, index: &str) -> String {
    format!("/v1/media/artifacts/{id}/{index}")
}

/// Where a submitted video job has got to, as far as failover is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobProgress {
    /// A seller has taken it, or it is already done. Nothing more for the
    /// ladder to decide.
    Taken,
    /// Still waiting for the marketplace to place it.
    Waiting,
    /// The marketplace gave up on it, for the reason given.
    Failed(String),
}

/// Reads a polled `media.job` for whether the marketplace has placed it.
///
/// The live shapes, 2026-09-14: a fresh job is `queued` with `served_by`,
/// `provider_family` and `marketplace_status` all `"unknown"` and
/// `marketplace_attempts` at 0; one a seller took reads `running` with
/// `served_by = "api.venice.ai"` and `marketplace_status = "submitted"`; one
/// no seller would take reads `failed` with `error.type =
/// "provider_unavailable"`, still `unknown` everywhere else, after one
/// attempt; and one a seller took and then broke reads `failed` with
/// `error.type = "provider_error"`. Only the failed-before-placement case is
/// a fact about the rung, but a seller that breaks on the render is not the
/// caller's fault either, and the walk is the only thing that can serve the
/// prompt, so every failure the marketplace reports is one to step past.
#[must_use]
pub fn job_progress(job: &serde_json::Value) -> JobProgress {
    let status = job
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("queued")
        .to_ascii_lowercase();
    match status.as_str() {
        "failed" | "error" | "canceled" | "cancelled" | "expired" | "rejected" => {
            let error = job.get("error");
            let kind = error
                .and_then(|error| error.get("type"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&status);
            let message = error
                .and_then(|error| error.get("message"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("no detail");
            JobProgress::Failed(format!(
                "{kind}: {}",
                message.chars().take(200).collect::<String>()
            ))
        }
        "queued" | "pending" | "submitted" | "accepted" => {
            let known = |key: &str| {
                job.get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| !value.is_empty() && value != "unknown")
            };
            if known("served_by") || known("provider_family") {
                JobProgress::Taken
            } else {
                JobProgress::Waiting
            }
        }
        _ => JobProgress::Taken,
    }
}

/// Whether a polled job is over, for better or worse.
#[must_use]
pub fn job_is_finished(job: &serde_json::Value) -> bool {
    let status = job
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("queued")
        .to_ascii_lowercase();
    matches!(
        status.as_str(),
        "succeeded" | "success" | "completed" | "done" | "finished" | "ready"
    ) || matches!(job_progress(job), JobProgress::Failed(_))
}

/// Applies a chosen rung to an outgoing request body.
///
/// The model is rewritten - the ceiling travels in the path, not the body -
/// and the `developer` role is folded back to `system`; see
/// `fold_developer_role` for why that one exception exists.
///
/// A rung's sellers are steered in Surplus's own fields, which it strips
/// before the upstream call: `prefer` becomes `provider_order`, tried first
/// and in order with every other seller still reachable behind them, and
/// `only` becomes the `provider` allow-list. Left unsteered, Surplus sends
/// each request to whichever seller is cheapest at that moment, so a long
/// conversation hops sellers and pays for its whole prompt again on each hop.
pub fn apply_routing(body: &mut serde_json::Value, chosen: &Chosen) {
    if let Some(object) = body.as_object_mut() {
        object.insert("model".to_string(), chosen.model.clone().into());
        if !chosen.prefer.is_empty() {
            object.insert("provider_order".to_string(), chosen.prefer.clone().into());
        }
        if !chosen.only.is_empty() {
            object.insert("provider".to_string(), chosen.only.clone().into());
        }
    }
    fold_developer_role(body);
}

/// Rewrites every `developer` role in an outgoing body to `system`.
///
/// This is the one place the router edits a caller's content rather than
/// relaying it, and it is here because the alternative is not relaying at all.
/// Surplus's request schema predates the `developer` role and rejects it
/// outright, on every surface:
///
/// ```text
/// 400 Failed to deserialize the JSON body into the target type:
///     messages[1].role: unknown variant `developer`,
///     expected one of `system`, `user`, `assistant`, `tool`
/// ```
///
/// The `codex` harness opens every turn with a `developer` message, so without
/// this no Codex session can reach a Surplus rung - not a step down to the next
/// one either, because a 400 is a statement about the request and
/// [`super::types::classify_status`] deliberately hands those straight back.
/// The role is also not a real distinction here: `developer` is `system`
/// renamed, and Surplus's own schema still spells it the old way. `OpenRouter`
/// accepts either, so nothing else needs this.
///
/// Both the chat shape (`messages`) and the responses shape (`input`) are
/// covered; Surplus converts the latter internally and reports its complaint
/// against `messages` regardless.
fn fold_developer_role(body: &mut serde_json::Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    for key in ["messages", "input"] {
        let Some(items) = object
            .get_mut(key)
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        for item in items {
            let Some(role) = item.get_mut("role") else {
                continue;
            };
            if role.as_str() == Some("developer") {
                *role = serde_json::Value::String("system".to_string());
            }
        }
    }
}

/// Whether an error response is Surplus's way of saying the rung cannot be
/// served, rather than the caller's mistake.
#[must_use]
pub fn classify(status: reqwest::StatusCode, body: &[u8]) -> Disposition {
    let text = String::from_utf8_lossy(body);

    // The discount filter matched nothing, no seller carries the model, or the
    // balance ran out. All three mean this rung cannot serve, and all three
    // arrive with a status that would otherwise read as a caller error.
    if text.contains("minimum_discount_not_met")
        || text.contains("no_sellers_for_model")
        || status == reqwest::StatusCode::PAYMENT_REQUIRED
    {
        return Disposition::Advance;
    }

    // A sub-provider rejecting the request's SHAPE, relayed as a 400. This is
    // not the caller's mistake and it is not uniform across rungs, which is the
    // assumption `classify_status` makes when it refuses to advance on a 400:
    // that the request is the same everywhere, so every rung would refuse it
    // identically. Surplus resells many sub-providers behind one endpoint and
    // they do not all accept the same dialect - one that only takes a string
    // `content` answers an Anthropic block array with
    //
    //   {"error":"2 request validation errors: Input should be a valid string,
    //             field: 'messages[1].content.str', ...}
    //
    // while the very next rung serves the identical body. On 2026-08-24 that
    // stopped every `reasoning` and `max-reasoning` request from Claude Code
    // for about five hours: each one carries a `<system-reminder>` block array,
    // each was refused by one sub-provider, and the ladder handed the 400 back
    // instead of stepping to a rung that would have served it. `flash` was
    // unaffected only because its rungs happened to sit on other sub-providers.
    //
    // Matched narrowly on purpose. A 400 that Surplus itself raises about the
    // request - `invalid_request_error` and its neighbours - is still a caller
    // error and still stops the ladder, because that one IS uniform.
    if status == reqwest::StatusCode::BAD_REQUEST
        && (text.contains("request validation errors") || text.contains("Provider returned"))
    {
        return Disposition::Advance;
    }

    // A model refusing to stop thinking. Whether reasoning can be switched off
    // is a property of the model, not of the request, so the rung beside it
    // serves the identical body — the same reason the sub-provider case above
    // advances, arriving under a different code.
    //
    // The caller here is anything that asks for a cheap, shallow answer:
    // `reasoning: {enabled: false}` and `thinking: {type: "disabled"}` are what
    // a commit-message generator sends so a one-line subject does not spend its
    // whole budget thinking. On 2026-09-09 four models reachable from `flash`
    // and `reasoning` — `glm-5.3-flash`, `minimax-m2.5`, `minimax-m2.7` and
    // `glm-5.3` — began answering those requests with
    //
    //   400 {"code":"request_rejected",
    //        "message":"Reasoning is mandatory for this endpoint and cannot be
    //                   disabled."}
    //
    // and because a 400 is handed back rather than stepped past, every
    // checkpoint that happened to land on one of them fell back to a generic
    // subject. The rungs on either side would have answered.
    if status == reqwest::StatusCode::BAD_REQUEST && text.contains("Reasoning is mandatory") {
        return Disposition::Advance;
    }

    // A rung naming a model the marketplace no longer lists, or a media
    // model refusing a frame it does not render. Both are facts about the
    // rung -- the request is fine and the rung beside it serves the identical
    // body -- and both arrive as a 400 that would otherwise end the walk.
    //
    //   400 {"error":{"type":"invalid_request_error",
    //        "message":"venice-recraft-v4-pro is not a valid model ID. ..."}}
    //   400 {"error":{"type":"invalid_request_error",
    //        "message":"Unsupported aspect_ratio '1:1' for model
    //                   'veo3-1-fast-text-to-video'. Supported: 16:9, 9:16. ..."}}
    //
    // Both seen on 2026-09-14: the first stopped every `image` request for
    // the morning once the two rungs above it were out of sellers, and the
    // second is what a square video ladder gets from every 16:9-only rung.
    if status == reqwest::StatusCode::BAD_REQUEST
        && (is_delisted(&text) || text.contains("Unsupported aspect_ratio"))
    {
        return Disposition::Advance;
    }

    // The mirror image: a model that will not stop thinking, refusing a turn
    // that does not carry its previous thinking back.
    //
    //   400 {"error":{"message":"The reasoning_content in the thinking mode
    //                 must be passed back to the API.",
    //                 "type":"invalid_request_error",...}}
    //
    // Seen on 2026-09-09. A thinking sub-provider expects the
    // `reasoning_content` it emitted to be echoed on the assistant messages of
    // the follow-up request, and an ordinary `OpenAI`-dialect client — Claude
    // Code among them — does not keep that field. The router relays the
    // caller's messages rather than authoring content on their behalf, so
    // there is nothing it can add to satisfy this, and every later turn of the
    // conversation would be refused the same way.
    //
    // Advancing is the only thing that serves the request: whether a model
    // demands its own reasoning back is a fact about that model, so the rung
    // beside it accepts the identical body. Matched on the field name because
    // the type is `invalid_request_error`, which is otherwise exactly the
    // shape this function hands straight back as the caller's mistake.
    if status == reqwest::StatusCode::BAD_REQUEST
        && text.contains("reasoning_content")
        && text.contains("must be passed back")
    {
        return Disposition::Advance;
    }

    super::types::classify_status(status)
}

#[cfg(test)]
mod test;
