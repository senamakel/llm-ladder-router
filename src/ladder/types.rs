//! What the selection engine decides, and why.

/// Why a rung was passed over.
///
/// Every skip is recorded rather than discarded: a request that exhausts its
/// ladder has to be able to say what happened at each step, and "the ceiling
/// was $0.30 and the cheapest seller was $0.63" is the only useful form of that
/// answer.
#[derive(Debug, Clone, PartialEq)]
pub enum SkipReason {
    /// The provider's credential was not set in the environment.
    MissingCredential {
        /// The environment variable that should have carried it.
        variable: String,
    },
    /// The provider's spendable balance was below the configured floor.
    ExhaustedBalance {
        /// What remained, in USD.
        remaining_usd: f64,
        /// The floor it fell below, in USD.
        floor_usd: f64,
    },
    /// No price refresh has succeeded for this model yet.
    NoPriceData,
    /// The price snapshot was older than the configured tolerance.
    StalePriceData,
    /// Every seller was above the ceiling.
    NoSellerUnderCap {
        /// The ceiling that applied, in USD per `unit`.
        cap_per_1m: f64,
        /// The cheapest usable seller, in USD per `unit`, when there was one
        /// at all.
        cheapest_per_1m: Option<f64>,
        /// What the two figures are per: a million tokens on a text surface,
        /// an image or a job on a media one.
        unit: crate::config::PriceUnit,
    },
    /// The rung answered 429 recently and is still cooling down.
    RateLimited {
        /// How much longer it is out for, in seconds.
        retry_in_secs: u64,
    },
    /// The rung was tried and the upstream failed in a way that warrants
    /// falling through.
    UpstreamFailed {
        /// What the upstream said.
        detail: String,
    },
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingCredential { variable } => {
                write!(formatter, "credential {variable} is unset")
            }
            Self::ExhaustedBalance {
                remaining_usd,
                floor_usd,
            } => write!(
                formatter,
                "balance ${remaining_usd:.2} is below the ${floor_usd:.2} floor"
            ),
            Self::NoPriceData => write!(formatter, "no price data"),
            Self::StalePriceData => write!(formatter, "price data is stale"),
            Self::NoSellerUnderCap {
                cap_per_1m,
                cheapest_per_1m,
                unit,
            } => match cheapest_per_1m {
                Some(cheapest) => write!(
                    formatter,
                    "no seller under ${cap_per_1m}/{unit}; cheapest is ${cheapest}/{unit}"
                ),
                None => write!(formatter, "no usable seller under ${cap_per_1m}/{unit}"),
            },
            Self::RateLimited { retry_in_secs } => {
                write!(formatter, "rate limited, retry in {retry_in_secs}s")
            }
            Self::UpstreamFailed { detail } => write!(formatter, "upstream failed: {detail}"),
        }
    }
}

/// A rung that was passed over, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Skipped {
    /// The rung's position in its ladder.
    pub rung: usize,
    /// The provider the rung named.
    pub provider: String,
    /// The model the rung named.
    pub model: String,
    /// Why it was passed over.
    pub reason: SkipReason,
}

/// A rung the engine is willing to try.
#[derive(Debug, Clone, PartialEq)]
pub struct Chosen {
    /// The rung's position in its ladder.
    pub rung: usize,
    /// The provider to dispatch to.
    pub provider: String,
    /// The model slug to ask for.
    pub model: String,
    /// The ceiling that applies, once the provider's ceiling has been folded
    /// into the rung's.
    ///
    /// In USD per million tokens on a text surface. On a media surface it is
    /// the rung's [`max_cost_per_unit`][crate::config::Rung::max_cost_per_unit],
    /// in USD per image or per job, and nothing is folded in; the field keeps
    /// one name because every consumer — the pin, the discount, the headers —
    /// treats it as "the ceiling" and the surface says what that is per.
    pub cap_per_1m: Option<f64>,
    /// The sub-providers that fit under the ceiling, cheapest first.
    pub admitted: Vec<String>,
    /// The cheapest admitted price, in the same unit as
    /// [`Chosen::cap_per_1m`].
    pub cheapest_per_1m: Option<f64>,
    /// The minimum discount that expresses the ceiling, for marketplaces that
    /// filter by discount rather than by absolute price.
    pub min_discount_pct: Option<u8>,
    /// Sub-providers the rung asked to prefer.
    pub prefer: Vec<String>,
    /// The only sub-providers the rung may be served by, from
    /// [`Rung::only`][crate::config::Rung::only]. Empty leaves the choice open.
    pub only: Vec<String>,
    /// How hard this rung should be asked to think, when the ladder or the rung
    /// declared it and the caller did not.
    pub reasoning_effort: Option<String>,
    /// What this rung's model is worth relative to a baseline, from
    /// [`Rung::score_multiplier`][crate::config::Rung::score_multiplier].
    pub score_multiplier: f64,
    /// The rung's rank, in USD per million tokens of baseline-equivalent
    /// quality: the cheapest admitted seller divided by the multiplier. Lowest
    /// wins.
    ///
    /// `None` when the rung has no price data and no ceiling to need any — it
    /// cannot be ranked, so it is the last resort rather than the best offer.
    pub score: Option<f64>,
}

/// The outcome of walking a ladder.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    /// The rungs that were passed over, in the order they were considered.
    pub skipped: Vec<Skipped>,
    /// The rung to try, or `None` when every rung was passed over.
    pub chosen: Option<Chosen>,
    /// Why the session's pin was not honored, when it had one and it was not.
    pub pin_rejected: Option<crate::session::PinRejected>,
    /// Whether the chosen rung came from the session's pin rather than from
    /// walking the ladder.
    pub pinned: bool,
}
