//! Unit tests for configuration loading and validation.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

/// A configuration exercising both dialects, both ceiling levels, and both
/// ladders.
const EXAMPLE: &str = r#"
[server]
bind = "0.0.0.0:9000"
request_timeout = "30s"

[pricing]
refresh = "10m"
stale_after = "45m"

[credits]
refresh = "2m"
min_balance_usd = 1.5

[providers.surplus]
kind = "surplus"
base_url = "https://api.surplusintelligence.ai"
api_key_env = "SURPLUS_API_KEY"
max_cost_per_1m = 0.50

[providers.openrouter]
kind = "open_router"
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
headers = { "HTTP-Referer" = "https://example.test/" }

[[ladders]]
name = "flash"
cost_basis = "completion"

  [[ladders.rungs]]
  provider = "surplus"
  model = "deepseek-v4-flash"
  max_cost_per_1m = 0.15

  [[ladders.rungs]]
  provider = "openrouter"
  model = "deepseek/deepseek-v4-flash"
  max_cost_per_1m = 0.30
  prefer = ["deepinfra"]

[[ladders]]
name = "reasoning"

  [[ladders.rungs]]
  provider = "surplus"
  model = "deepseek-v4-pro"

  [ladders.fallback]
  provider = "surplus"
  model = "deepseek-v4-flash"
"#;

#[test]
fn parses_a_full_configuration() {
    let config = Config::parse(EXAMPLE).unwrap();

    assert_eq!(config.server.bind, "0.0.0.0:9000");
    assert_eq!(
        config.server.request_timeout,
        std::time::Duration::from_secs(30)
    );
    assert_eq!(
        config.pricing.stale_after,
        std::time::Duration::from_secs(45 * 60)
    );
    assert!((config.credits.min_balance_usd - 1.5).abs() < f64::EPSILON);

    assert_eq!(config.providers["surplus"].kind, ProviderKind::Surplus);
    assert_eq!(
        config.providers["openrouter"].kind,
        ProviderKind::OpenRouter
    );
    assert_eq!(
        config.providers["openrouter"].headers["HTTP-Referer"],
        "https://example.test/"
    );

    let flash = config.ladder("flash").unwrap();
    assert_eq!(flash.cost_basis, CostBasis::Completion);
    assert_eq!(flash.rungs.len(), 2);
    assert_eq!(flash.rungs[1].prefer, vec!["deepinfra"]);

    let fallback = config
        .ladder("reasoning")
        .unwrap()
        .fallback
        .as_ref()
        .unwrap();
    assert_eq!(fallback.provider, "surplus");
    assert_eq!(fallback.model, "deepseek-v4-flash");
}

#[test]
fn rejects_a_fallback_with_a_price_ceiling() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "http://127.0.0.1:1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "surplus"
          model = "regular"

          [ladders.fallback]
          provider = "surplus"
          model = "emergency"
          max_cost_per_1m = 1.0
        "#,
    )
    .unwrap_err();

    assert!(matches!(error, Error::FallbackCeiling { .. }));
}

#[test]
fn rejects_a_fallback_naming_an_unknown_provider() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "http://127.0.0.1:1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "surplus"
          model = "regular"

          [ladders.fallback]
          provider = "missing"
          model = "emergency"
        "#,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        Error::UnknownFallbackProvider { ladder, provider }
            if ladder == "only" && provider == "missing"
    ));
}

#[test]
fn defaults_the_cost_basis_to_completion() {
    let config = Config::parse(EXAMPLE).unwrap();
    // The reasoning ladder omits `cost_basis` entirely.
    assert_eq!(
        config.ladder("reasoning").unwrap().cost_basis,
        CostBasis::Completion
    );
}

#[test]
fn applies_defaults_when_optional_sections_are_absent() {
    let config = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "m"
        "#,
    )
    .unwrap();

    assert_eq!(config.server.bind, "127.0.0.1:6969");
    assert_eq!(
        config.pricing.refresh,
        std::time::Duration::from_secs(15 * 60)
    );
    assert_eq!(
        config.credits.refresh,
        std::time::Duration::from_secs(5 * 60)
    );
    assert!(config.credits.min_balance_usd.abs() < f64::EPSILON);
}

#[test]
fn the_tighter_of_the_rung_and_provider_ceilings_applies() {
    let config = Config::parse(EXAMPLE).unwrap();
    let flash = config.ladder("flash").unwrap();

    // Rung 0.15 against provider 0.50: the rung is tighter.
    assert_eq!(config.cap_for(flash, &flash.rungs[0]), Some(0.15));
    // Rung 0.30 with no provider ceiling on OpenRouter.
    assert_eq!(config.cap_for(flash, &flash.rungs[1]), Some(0.30));
}

#[test]
fn a_rung_without_a_ceiling_inherits_the_providers() {
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"
        max_cost_per_1m = 0.40

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "surplus"
          model = "glm-5.2"
        "#,
    )
    .unwrap();
    let only = config.ladder("only").unwrap();
    assert_eq!(config.cap_for(only, &only.rungs[0]), Some(0.40));
}

#[test]
fn a_rung_with_neither_ceiling_is_uncapped() {
    let config = Config::parse(EXAMPLE).unwrap();
    let reasoning = config.ladder("reasoning").unwrap();
    // Surplus carries a 0.50 provider ceiling, so this rung is not uncapped.
    assert_eq!(config.cap_for(reasoning, &reasoning.rungs[0]), Some(0.50));

    let uncapped = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "m"
        "#,
    )
    .unwrap();
    let only = uncapped.ladder("only").unwrap();
    assert_eq!(uncapped.cap_for(only, &only.rungs[0]), None);
}

#[test]
fn rejects_a_rung_naming_an_undefined_provider() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"

        [[ladders]]
        name = "typo"
          [[ladders.rungs]]
          provider = "openrouetr"
          model = "m"
        "#,
    )
    .unwrap_err();

    match error {
        Error::UnknownProvider {
            ladder,
            rung,
            provider,
        } => {
            assert_eq!(ladder, "typo");
            assert_eq!(rung, 0);
            assert_eq!(provider, "openrouetr");
        }
        other => panic!("expected UnknownProvider, got {other:?}"),
    }
}

#[test]
fn rejects_ceilings_that_are_not_usable_amounts_of_money() {
    for bad in ["0.0", "-1.0", "nan", "inf"] {
        let text = format!(
            r#"
            [providers.openrouter]
            kind = "open_router"
            base_url = "https://openrouter.ai/api/v1"
            api_key_env = "OPENROUTER_API_KEY"

            [[ladders]]
            name = "only"
              [[ladders.rungs]]
              provider = "openrouter"
              model = "m"
              max_cost_per_1m = {bad}
            "#
        );
        let error = Config::parse(&text)
            .err()
            .unwrap_or_else(|| panic!("{bad} should be rejected"));
        assert!(
            matches!(error, Error::InvalidPrice { .. } | Error::ConfigParse(_)),
            "{bad} produced {error:?}"
        );
    }
}

#[test]
fn rejects_a_negative_provider_ceiling() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"
        max_cost_per_1m = -0.5

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "m"
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, Error::InvalidPrice { .. }), "{error:?}");
}

#[test]
fn rejects_duplicate_ladder_names() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"

        [[ladders]]
        name = "same"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "a"

        [[ladders]]
        name = "same"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "b"
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, Error::DuplicateLadder(name) if name == "same"));
}

#[test]
fn rejects_an_empty_ladder_list() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"
        ladders = []
        "#,
    );
    assert!(error.is_err());
}

#[test]
fn rejects_a_ladder_with_no_rungs() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"

        [[ladders]]
        name = "hollow"
        rungs = []
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, Error::Empty { .. }), "{error:?}");
}

#[test]
fn rejects_an_unknown_field() {
    let error = Config::parse(
        r#"
        [providers.openrouter]
        kind = "open_router"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "OPENROUTER_API_KEY"
        surprise = true

        [[ladders]]
        name = "only"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "m"
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, Error::ConfigParse(_)), "{error:?}");
}

#[test]
fn reports_the_path_when_the_file_is_missing() {
    let error = Config::load("/nonexistent/llm-ladder-router/config.toml").unwrap_err();
    match error {
        Error::ConfigRead { path, .. } => assert!(path.contains("config.toml")),
        other => panic!("expected ConfigRead, got {other:?}"),
    }
}

/// The shipped example, parsed once for every test that asserts on it.
fn shipped_example() -> Config {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config.example.toml"))
        .unwrap();
    Config::parse(&text).unwrap()
}

/// The rungs of one ladder, as `(provider, model)` pairs in declaration order.
fn rungs_of<'a>(config: &'a Config, ladder: &str) -> Vec<(&'a str, &'a str)> {
    config
        .ladder(ladder)
        .unwrap()
        .rungs
        .iter()
        .map(|rung| (rung.provider.as_str(), rung.model.as_str()))
        .collect()
}

#[test]
fn the_shipped_example_config_is_valid() {
    let config = shipped_example();

    // Every interface, not loopback: the example is what the container image
    // ships, and a container that binds loopback answers nobody.
    assert_eq!(config.server.bind, "0.0.0.0:6969");
}

/// The shipped config names its credentials and never carries one.
///
/// This file is committed, copied between machines, and installed onto
/// deployments, so a literal key in it is a key in git history and in every
/// copy. It used to carry one on `server.api_key`. Every credential is now a
/// variable name, which is also what lets one file serve every deployment.
#[test]
fn the_shipped_example_config_holds_no_inline_credential() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config.example.toml"))
        .unwrap();

    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        assert!(
            !line.starts_with("api_key ") && !line.starts_with("api_key="),
            "config.example.toml:{} inlines a credential: {line}",
            number + 1
        );
    }

    // The caller key is still required, just named rather than written out.
    // Without this the router accepts every caller, and the shipped bind is
    // every interface rather than loopback.
    let config = shipped_example();
    assert_eq!(
        config.server.api_key_env.as_deref(),
        Some("LADDER_API_KEY"),
        "the shipped config must name a caller key variable"
    );
    assert!(config.server.api_key.is_none());
}

/// Every price band can fall back to an uncapped rung.
///
/// The ceilings above it are a cost policy, and a cost policy that cannot be
/// suspended turns a bad hour on the marketplace into a 502. The fallback is
/// the ladder's answer to `no rung of ladder X could serve the request`: it
/// carries no ceiling and is reached only once every normal rung has been
/// priced out or has failed, so it costs nothing in an ordinary hour.
#[test]
fn every_shipped_price_band_ends_in_an_uncapped_fallback() {
    let config = shipped_example();

    for name in ["flash", "reasoning", "max-reasoning"] {
        let ladder = config.ladder(name).unwrap();
        let fallback = ladder
            .fallback
            .as_ref()
            .unwrap_or_else(|| panic!("ladder `{name}` has no fallback rung"));
        assert!(
            fallback.max_cost_per_1m.is_none(),
            "ladder `{name}` caps its fallback, which is the one rung that must not be"
        );
    }
}

/// The example is the documentation for the ladders the router ships with, so
/// a change to any of their rungs should be deliberate rather than incidental.
#[test]
fn the_shipped_cheap_ladders_are_what_they_claim_to_be() {
    let config = shipped_example();

    assert_eq!(
        rungs_of(&config, "flash"),
        vec![
            ("surplus", "gpt-5.6-luna"),
            ("surplus", "deepseek-v4-flash"),
            ("surplus", "glm-5.3-flash"),
            ("surplus", "minimax-m2.5"),
            ("openrouter", "deepseek/deepseek-v4-flash"),
            ("openrouter", "deepseek/deepseek-v4-flash"),
        ]
    );

    assert_eq!(
        rungs_of(&config, "reasoning"),
        vec![
            ("surplus", "deepseek-v4-pro"),
            ("surplus", "glm-5.3"),
            ("surplus", "glm-5.2"),
            ("surplus", "minimax-m2.7"),
            ("surplus", "gpt-5.6-luna"),
            ("surplus", "deepseek-v4-flash"),
            ("openrouter", "deepseek/deepseek-v4-pro"),
            ("openrouter", "deepseek/deepseek-v4-flash"),
        ]
    );
}

/// Every ladder ends on a provider other than the one it starts on.
///
/// A ladder whose rungs share one marketplace has no failover, whatever its
/// length: the fifteen minutes Surplus spent answering `403` from its own edge
/// took every rung of every ladder with it. The two direct-provider ladders are
/// the deliberate exceptions — `scribe` and `uncensored` say "this model or
/// nothing", and `vectors` has only one marketplace carrying the model at all.
#[test]
fn every_shipped_price_band_can_fail_over_to_a_second_provider() {
    let config = shipped_example();

    for name in ["flash", "reasoning", "max-reasoning"] {
        let providers: std::collections::BTreeSet<&str> = rungs_of(&config, name)
            .into_iter()
            .map(|(provider, _)| provider)
            .collect();
        assert!(
            providers.len() > 1,
            "ladder `{name}` has no rung to fail over to: {providers:?}"
        );
    }
}

/// A ladder of one is how this router says "this model or nothing".
#[test]
fn the_shipped_single_seller_ladders_carry_no_ceiling() {
    let config = shipped_example();

    let scribe = config.ladder("scribe").unwrap();
    assert_eq!(scribe.rungs.len(), 1);
    assert_eq!(scribe.rungs[0].model, "labs-leanstral-1-5");
    assert!(config.cap_for(scribe, &scribe.rungs[0]).is_none());
    assert!(!config.providers["mistral"].kind.is_marketplace());

    // Two rungs, one model: the priced one first, the house it comes from
    // behind it as the rung that cannot be outbid, only fallen back to.
    let uncensored = config.ladder("uncensored").unwrap();
    assert_eq!(
        rungs_of(&config, "uncensored"),
        vec![
            ("surplus", "venice-uncensored-1.2"),
            ("venice", "venice-uncensored-1-2"),
        ]
    );
    assert!(config.cap_for(uncensored, &uncensored.rungs[1]).is_none());
    assert!(!config.providers["venice"].kind.is_marketplace());

    // The embeddings ladder, on its own surface and deliberately uncapped:
    // no marketplace publishes a price filter there, so a ceiling would be
    // refused at load time.
    let vectors = config.ladder("vectors").unwrap();
    assert_eq!(vectors.surface, Surface::Embeddings);
    assert_eq!(vectors.rungs[0].model, "venice-embed-1");
    assert_eq!(config.cap_for(vectors, &vectors.rungs[0]), None);
}

#[test]
fn the_shipped_deepest_ladder_never_steps_down_to_a_fast_model() {
    let config = shipped_example();

    assert_eq!(
        rungs_of(&config, "max-reasoning"),
        vec![
            ("surplus", "gpt-5.6-terra"),
            ("surplus", "deepseek-v4-pro"),
            ("surplus", "glm-5.3"),
            ("surplus", "glm-5.2"),
            ("surplus", "gpt-5.6-luna"),
            ("openrouter", "deepseek/deepseek-v4-pro"),
        ],
        "no rung of the deepest ladder may be a fast model"
    );
}

#[test]
fn every_rung_of_the_shipped_deepest_ladder_asks_for_depth_itself() {
    let config = shipped_example();
    let max = config.ladder("max-reasoning").unwrap();

    // The effort each rung asks for is the one its model family accepts, named
    // on the rung rather than inherited, so that reading a rung tells you what
    // it will send.
    assert_eq!(
        max.rungs
            .iter()
            .map(|rung| max.effort_for(rung))
            .collect::<Vec<_>>(),
        ["high", "high", "high", "high", "xhigh", "high"]
            .map(|effort| Some(effort.to_string()))
            .to_vec()
    );
    for rung in &max.rungs {
        assert!(
            rung.reasoning_effort.is_some(),
            "`{}` leaves its depth to the ladder default",
            rung.model
        );
    }
}

/// The provider ceilings must not clamp the deepest ladder.
///
/// The tighter of the two wins, so a marketplace ceiling below a rung's own
/// would silently undo the price this ladder was written to pay — and the
/// ladder would step down to a cheaper model while reading as though it had
/// not. This is the check that caught the `openrouter` backstop sitting at
/// 1.00 while its cheapest `deepseek-v4-pro` endpoint listed at 1.20, which
/// made every `OpenRouter` reasoning rung ineligible and unreachable.
#[test]
fn no_shipped_provider_ceiling_clamps_the_deepest_ladders_rungs() {
    let config = shipped_example();
    let max = config.ladder("max-reasoning").unwrap();

    for rung in &max.rungs {
        let cap = config.cap_for(max, rung).unwrap();
        assert!(
            (cap - rung.max_cost_per_1m.unwrap()).abs() < f64::EPSILON,
            "`{}` is clamped to {cap} by its provider's ceiling",
            rung.model
        );
    }
}

/// A ladder-level effort reaches every rung, and a rung's own overrides it.
///
/// Both halves matter: without the default a max-reasoning ladder would have to
/// repeat itself on every rung, and without the override it could not say
/// `xhigh` on the one model family that accepts it.
#[test]
fn reasoning_effort_defaults_down_the_ladder_and_a_rung_overrides_it() {
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "max-reasoning"
        reasoning_effort = "high"
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"
          [[ladders.rungs]]
          provider = "surplus"
          model = "gpt-5.6-luna"
          reasoning_effort = "xhigh"
        "#,
    )
    .unwrap();

    let ladder = config.ladder("max-reasoning").unwrap();
    assert_eq!(ladder.effort_for(&ladder.rungs[0]).as_deref(), Some("high"));
    assert_eq!(
        ladder.effort_for(&ladder.rungs[1]).as_deref(),
        Some("xhigh")
    );
}

/// A ladder that declares nothing asks for nothing, so every ladder written
/// before this field behaves exactly as it did.
#[test]
fn a_ladder_without_an_effort_asks_for_none() {
    let config = Config::parse(EXAMPLE).unwrap();
    let flash = config.ladder("flash").unwrap();
    assert!(flash.effort_for(&flash.rungs[0]).is_none());
}

/// A blank effort is a configuration mistake, not "unset": relayed as an empty
/// string it is a 400 the failover loop attributes to the caller, so the ladder
/// would stop rather than step down.
#[test]
fn a_blank_reasoning_effort_is_rejected() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "max-reasoning"
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"
          reasoning_effort = "  "
        "#,
    )
    .unwrap_err();

    assert!(
        matches!(&error, Error::Empty { what } if what.contains("reasoning_effort")),
        "unexpected error: {error}"
    );
}

/// A rate limit parks a rung for as long as the upstream asked, and for the
/// configured default when it asked for nothing.
#[test]
fn the_upstream_backoff_wins_and_the_default_fills_in() {
    let limits = RateLimits::default();

    let asked = limits.cooldown_for(Some(std::time::Duration::from_secs(90)));
    assert_eq!(asked.duration, std::time::Duration::from_secs(90));
    assert!(asked.requested);

    let silent = limits.cooldown_for(None);
    assert_eq!(silent.duration, limits.cooldown);
    assert!(!silent.requested);
}

/// A header asking for an hour would take a rung out of its ladder for an hour
/// on one busy minute, and a ladder whose good rungs are parked serves from its
/// worst.
#[test]
fn an_outsized_backoff_is_clamped() {
    let limits = RateLimits::default();
    let cooled = limits.cooldown_for(Some(std::time::Duration::from_secs(3600)));

    assert_eq!(cooled.duration, limits.max_cooldown);
}

/// A direct provider publishes no order book, so a ceiling on it can never be
/// checked and every rung under it would be skipped for missing price data —
/// a ladder that silently serves nothing.
#[test]
fn a_ceiling_on_a_direct_provider_is_refused() {
    let with_provider_cap = Config::parse(
        r#"
        [providers.mistral]
        kind = "mistral"
        base_url = "https://api.mistral.ai"
        api_key_env = "MISTRAL_API_KEY"
        max_cost_per_1m = 0.50

        [[ladders]]
        name = "scribe"
          [[ladders.rungs]]
          provider = "mistral"
          model = "labs-leanstral-1-5"
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&with_provider_cap, Error::UnpriceableCeiling { provider, .. } if provider == "mistral"),
        "unexpected error: {with_provider_cap}"
    );

    let with_rung_cap = Config::parse(
        r#"
        [providers.mistral]
        kind = "mistral"
        base_url = "https://api.mistral.ai"
        api_key_env = "MISTRAL_API_KEY"

        [[ladders]]
        name = "scribe"
          [[ladders.rungs]]
          provider = "mistral"
          model = "labs-leanstral-1-5"
          max_cost_per_1m = 0.50
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&with_rung_cap, Error::UnpriceableCeiling { field, .. } if field.contains("rung 0")),
        "unexpected error: {with_rung_cap}"
    );
}

/// The price machinery applies to a marketplace and is meaningless against a
/// direct endpoint; asking once here is what keeps every caller from growing
/// its own match.
#[test]
fn only_the_marketplaces_are_marketplaces() {
    assert!(ProviderKind::OpenRouter.is_marketplace());
    assert!(ProviderKind::Surplus.is_marketplace());
    assert!(!ProviderKind::Mistral.is_marketplace());
    assert!(!ProviderKind::Venice.is_marketplace());
}

/// Venice is direct too, so the same refusal applies to a ceiling on it.
#[test]
fn a_ceiling_on_venice_is_refused() {
    let error = Config::parse(
        r#"
        [providers.venice]
        kind = "venice"
        base_url = "https://api.venice.ai"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "uncensored"
          [[ladders.rungs]]
          provider = "venice"
          model = "venice-uncensored-1-2"
          max_cost_per_1m = 0.50
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&error, Error::UnpriceableCeiling { provider, .. } if provider == "venice"),
        "unexpected error: {error}"
    );
}

/// The shipped multipliers must express the ladders' intent, not just parse.
///
/// `max-reasoning` is the one that would fail silently: with mild multipliers a
/// cheap seller on the weakest rung outranks the strongest model and the ladder
/// quietly stops being about depth, while every test about *parsing* still
/// passes.
#[test]
fn the_shipped_multipliers_keep_each_ladder_about_what_it_is_for() {
    fn multipliers(ladder: &Ladder) -> Vec<f64> {
        ladder
            .rungs
            .iter()
            .map(Rung::effective_score_multiplier)
            .collect()
    }

    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config.example.toml"))
        .unwrap();
    let config = Config::parse(&text).unwrap();

    let max = config.ladder("max-reasoning").unwrap();
    let pro = max.rungs[0].effective_score_multiplier();
    let weakest = multipliers(max).into_iter().fold(f64::INFINITY, f64::min);
    assert!(
        pro / weakest >= 4.0,
        "the deepest ladder tolerates only a {}x premium for its strongest \
         model, so a cheap seller on a weaker rung would win it",
        pro / weakest
    );

    // The cheap ladder is the opposite bet: any of these will do, so nothing
    // should be able to outrank price by much.
    let flash = multipliers(config.ladder("flash").unwrap());
    let spread = flash.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        / flash.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(
        spread <= 2.0,
        "the throughput ladder has grown a {spread}x quality preference"
    );
}

/// An embeddings ladder is a different surface, not a different price band, and
/// the router has to know which endpoint it answers on.
#[test]
fn a_ladder_declares_the_surface_it_answers_on() {
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "vectors"
        surface = "embeddings"
          [[ladders.rungs]]
          provider = "surplus"
          model = "venice-embed-1"

        [[ladders]]
        name = "prose"
          [[ladders.rungs]]
          provider = "surplus"
          model = "glm-5.2"
        "#,
    )
    .unwrap();

    assert_eq!(
        config.ladder("vectors").unwrap().surface,
        Surface::Embeddings
    );
    // Unset means chat, so every ladder written before embeddings existed keeps
    // behaving exactly as it did.
    assert_eq!(config.ladder("prose").unwrap().surface, Surface::Chat);
}

/// No marketplace publishes a price filter for embeddings — Surplus's
/// `/min{N}/` prefix 404s there — so a ceiling on that surface is a number that
/// reads like a limit and binds nothing.
#[test]
fn rejects_a_ceiling_on_an_embeddings_rung() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "vectors"
        surface = "embeddings"
          [[ladders.rungs]]
          provider = "surplus"
          model = "venice-embed-1"
          max_cost_per_1m = 0.30
        "#,
    )
    .unwrap_err();

    assert!(
        matches!(&error, Error::UncappableSurface { field } if field.contains("vectors")),
        "{error:?}"
    );
}

/// A provider ceiling was written for the chat ladders and is inherited by an
/// embeddings rung by accident. Dropping it beats skipping every rung for want
/// of a filter that does not exist.
#[test]
fn an_embeddings_rung_does_not_inherit_the_providers_ceiling() {
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"
        max_cost_per_1m = 1.00

        [[ladders]]
        name = "vectors"
        surface = "embeddings"
          [[ladders.rungs]]
          provider = "surplus"
          model = "venice-embed-1"

        [[ladders]]
        name = "prose"
          [[ladders.rungs]]
          provider = "surplus"
          model = "glm-5.2"
        "#,
    )
    .unwrap();

    let vectors = config.ladder("vectors").unwrap();
    assert_eq!(config.cap_for(vectors, &vectors.rungs[0]), None);

    // The same provider ceiling still binds on the chat ladder beside it.
    let prose = config.ladder("prose").unwrap();
    assert_eq!(config.cap_for(prose, &prose.rungs[0]), Some(1.00));
}

/// One media provider, for the ceiling-unit checks below.
const MEDIA_PROVIDER: &str = r#"
[providers.surplus]
kind = "surplus"
base_url = "https://api.surplusintelligence.ai"
api_key_env = "SURPLUS_API_KEY"
max_cost_per_1m = 1.00
"#;

/// An image model is billed per image and a video model per job, so a
/// per-Mtok ceiling on either is a number compared against prices it does not
/// describe. It is the likelier slip, since every other ladder spells its
/// ceiling that way, and is refused where it is still a typo.
#[test]
fn rejects_a_per_token_ceiling_on_a_media_rung() {
    for surface in ["images", "video"] {
        let error = Config::parse(&format!(
            r#"
            {MEDIA_PROVIDER}
            [[ladders]]
            name = "media"
            surface = "{surface}"
              [[ladders.rungs]]
              provider = "surplus"
              model = "seedream-4.5"
              max_cost_per_1m = 0.02
            "#
        ))
        .unwrap_err();

        assert!(
            matches!(
                &error,
                Error::WrongCeilingUnit { field, expected }
                    if field.contains("max_cost_per_1m") && *expected == "max_cost_per_unit"
            ),
            "{surface}: {error:?}"
        );
    }
}

/// The reverse slip: a per-unit ceiling on a rung that is billed per token.
#[test]
fn rejects_a_per_unit_ceiling_on_a_token_rung() {
    for surface in ["chat", "embeddings"] {
        let error = Config::parse(&format!(
            r#"
            {MEDIA_PROVIDER}
            [[ladders]]
            name = "text"
            surface = "{surface}"
              [[ladders.rungs]]
              provider = "surplus"
              model = "glm-5.2"
              max_cost_per_unit = 0.02
            "#
        ))
        .unwrap_err();

        assert!(
            matches!(
                &error,
                Error::WrongCeilingUnit { field, expected }
                    if field.contains("max_cost_per_unit") && *expected == "max_cost_per_1m"
            ),
            "{surface}: {error:?}"
        );
    }
}

/// A per-unit ceiling is money too: zero, negative and `NaN` are refused for
/// the same reason a per-token one is.
#[test]
fn rejects_a_per_unit_ceiling_that_is_not_a_usable_amount() {
    let error = Config::parse(&format!(
        r#"
        {MEDIA_PROVIDER}
        [[ladders]]
        name = "image"
        surface = "images"
          [[ladders.rungs]]
          provider = "surplus"
          model = "seedream-4.5"
          max_cost_per_unit = 0.0
        "#
    ))
    .unwrap_err();

    assert!(
        matches!(&error, Error::InvalidPrice { field } if field.contains("max_cost_per_unit")),
        "{error:?}"
    );
}

/// A media rung's ceiling is its own, in its own unit. The provider's per-Mtok
/// ceiling is neither inherited nor folded in: a number in the wrong unit is
/// not a looser limit, and a small one would silently price out every seller.
#[test]
fn a_media_rung_takes_its_own_ceiling_and_not_the_providers() {
    let config = Config::parse(&format!(
        r#"
        {MEDIA_PROVIDER}
        [[ladders]]
        name = "image"
        surface = "images"
          [[ladders.rungs]]
          provider = "surplus"
          model = "seedream-4.5"
          max_cost_per_unit = 0.02
          [[ladders.rungs]]
          provider = "surplus"
          model = "venice-flux-2-max"
        "#
    ))
    .unwrap();

    let image = config.ladder("image").unwrap();
    assert_eq!(config.cap_for(image, &image.rungs[0]), Some(0.02));
    // Uncapped, rather than capped at the provider's $1.00/Mtok.
    assert_eq!(config.cap_for(image, &image.rungs[1]), None);
    assert!(image.surface.is_media());
    assert_eq!(image.surface.price_unit(), PriceUnit::MediaUnit);
    assert_eq!(PriceUnit::MediaUnit.to_string(), "unit");
    assert_eq!(PriceUnit::MillionTokens.to_string(), "Mtok");
}

/// A fallback is uncapped by definition, in either unit; a direct provider has
/// no order book to check a per-unit ceiling against any more than a per-token
/// one.
#[test]
fn a_per_unit_ceiling_is_refused_where_a_per_token_one_would_be() {
    let on_fallback = Config::parse(&format!(
        r#"
        {MEDIA_PROVIDER}
        [[ladders]]
        name = "image"
        surface = "images"
          [[ladders.rungs]]
          provider = "surplus"
          model = "seedream-4.5"
          [ladders.fallback]
          provider = "surplus"
          model = "seedream-4.5"
          max_cost_per_unit = 0.02
        "#
    ))
    .unwrap_err();
    assert!(
        matches!(&on_fallback, Error::FallbackCeiling { .. }),
        "{on_fallback:?}"
    );

    let on_direct = Config::parse(
        r#"
        [providers.venice]
        kind = "venice"
        base_url = "https://api.venice.ai"
        api_key_env = "VENICE_INFERENCE_KEY"

        [[ladders]]
        name = "image"
        surface = "images"
          [[ladders.rungs]]
          provider = "venice"
          model = "flux"
          max_cost_per_unit = 0.02
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&on_direct, Error::UnpriceableCeiling { provider, .. } if provider == "venice"),
        "{on_direct:?}"
    );
}

/// A video ladder watches its submissions for twenty seconds unless told
/// otherwise, and zero switches the watch off.
#[test]
fn a_video_ladder_confirms_its_jobs_for_twenty_seconds_by_default() {
    let config = Config::parse(&format!(
        r#"
        {MEDIA_PROVIDER}
        [[ladders]]
        name = "video"
        surface = "video"
          [[ladders.rungs]]
          provider = "surplus"
          model = "kling-o3-standard-text-to-video"
        [[ladders]]
        name = "impatient"
        surface = "video"
        job_confirm_secs = 0
          [[ladders.rungs]]
          provider = "surplus"
          model = "kling-o3-standard-text-to-video"
        "#
    ))
    .unwrap();
    assert_eq!(config.ladder("video").unwrap().job_confirm_secs, 20);
    assert_eq!(config.ladder("impatient").unwrap().job_confirm_secs, 0);
}

/// `request_defaults` fills in what the caller left out and nothing else: a
/// field the caller sent keeps its value, whatever the ladder would have
/// preferred, and every TOML type comes through as its JSON counterpart.
#[test]
fn request_defaults_fill_only_the_fields_the_caller_omitted() {
    let config = Config::parse(&format!(
        r#"
        {MEDIA_PROVIDER}
        [[ladders]]
        name = "image"
        surface = "images"
          [ladders.request_defaults]
          size = "1024x1024"
          n = 1
          quality = "high"
          [[ladders.rungs]]
          provider = "surplus"
          model = "seedream-4.5"
        "#
    ))
    .unwrap();
    let image = config.ladder("image").unwrap();

    let mut body = serde_json::json!({ "prompt": "x", "quality": "low" });
    image.apply_request_defaults(&mut body);
    assert_eq!(body["size"], "1024x1024");
    assert_eq!(body["n"], 1);
    assert_eq!(body["quality"], "low");
    assert_eq!(body["prompt"], "x");

    // A body that is not an object is left alone rather than replaced.
    let mut not_an_object = serde_json::json!("prompt");
    image.apply_request_defaults(&mut not_an_object);
    assert_eq!(not_an_object, serde_json::json!("prompt"));

    // A ladder that declares none changes nothing.
    let flash = Config::parse(EXAMPLE).unwrap();
    let mut untouched = serde_json::json!({ "messages": [] });
    flash
        .ladder("flash")
        .unwrap()
        .apply_request_defaults(&mut untouched);
    assert_eq!(untouched, serde_json::json!({ "messages": [] }));
}

/// A ladder answers to the name a request used, to a declared alias, and to
/// either with a context-variant marker appended.
const ALIASED: &str = r#"
[providers.surplus]
kind = "surplus"
base_url = "https://api.surplusintelligence.ai"
api_key_env = "SURPLUS_API_KEY"

[[ladders]]
name = "reasoning"
aliases = ["reasoning-v1", "deepseek"]
  [[ladders.rungs]]
  provider = "surplus"
  model = "deepseek-v4-pro"

[[ladders]]
name = "flash"
aliases = ["chat-v1"]
  [[ladders.rungs]]
  provider = "surplus"
  model = "deepseek-v4-flash"
"#;

#[test]
fn resolves_a_ladder_by_its_own_name() {
    let config = Config::parse(ALIASED).unwrap();

    assert_eq!(config.ladder("reasoning").unwrap().name, "reasoning");
    assert_eq!(config.ladder("flash").unwrap().name, "flash");
}

#[test]
fn resolves_a_ladder_by_a_declared_alias() {
    let config = Config::parse(ALIASED).unwrap();

    assert_eq!(config.ladder("reasoning-v1").unwrap().name, "reasoning");
    assert_eq!(config.ladder("deepseek").unwrap().name, "reasoning");
    assert_eq!(config.ladder("chat-v1").unwrap().name, "flash");
}

#[test]
fn resolves_a_ladder_through_a_context_variant_marker() {
    let config = Config::parse(ALIASED).unwrap();

    // The ACP client appends the variant before the request leaves it.
    assert_eq!(config.ladder("reasoning[1m]").unwrap().name, "reasoning");
    assert_eq!(config.ladder("flash[1m]").unwrap().name, "flash");
    // An alias carrying one resolves the same way.
    assert_eq!(config.ladder("chat-v1[1m]").unwrap().name, "flash");
}

#[test]
fn resolves_a_ladder_regardless_of_case_and_surrounding_space() {
    let config = Config::parse(ALIASED).unwrap();

    assert_eq!(config.ladder("Reasoning").unwrap().name, "reasoning");
    assert_eq!(config.ladder("  flash  ").unwrap().name, "flash");
}

#[test]
fn prefers_an_exact_alias_over_a_variant_stripped_name() {
    // An exact match — on a name or an alias — is more deliberate than one
    // reached by stripping a marker, so the ladder that spells the whole name
    // out wins even though the other would match after stripping.
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "reasoning"
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"

        [[ladders]]
        name = "long-context"
        aliases = ["reasoning[1m]"]
          [[ladders.rungs]]
          provider = "surplus"
          model = "glm-5.3"
        "#,
    )
    .unwrap();

    assert_eq!(config.ladder("reasoning[1m]").unwrap().name, "long-context");
    assert_eq!(config.ladder("reasoning").unwrap().name, "reasoning");
}

#[test]
fn prefers_an_exact_name_over_a_variant_stripped_match() {
    // A ladder genuinely named `reasoning[1m]` still answers to it, rather
    // than being shadowed by the `reasoning` the marker strips down to.
    let config = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "reasoning"
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"

        [[ladders]]
        name = "reasoning[1m]"
          [[ladders.rungs]]
          provider = "surplus"
          model = "glm-5.3"
        "#,
    )
    .unwrap();

    assert_eq!(
        config.ladder("reasoning[1m]").unwrap().name,
        "reasoning[1m]"
    );
    assert_eq!(config.ladder("reasoning").unwrap().name, "reasoning");
}

#[test]
fn rejects_an_unknown_name_that_matches_nothing() {
    let config = Config::parse(ALIASED).unwrap();

    assert!(config.ladder("nope").is_none());
    assert!(config.ladder("nope[1m]").is_none());
    assert!(config.ladder("").is_none());
    // A marker is stripped off a name, never taken as the whole of one: `[1m]`
    // alone asks for no ladder in particular and must not resolve to the first
    // one declared.
    assert!(config.ladder("[1m]").is_none());
    assert!(config.ladder("[reasoning]").is_none());
}

#[test]
fn rejects_an_alias_that_collides_with_another_ladder() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "reasoning"
        aliases = ["flash"]
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"

        [[ladders]]
        name = "flash"
        aliases = ["reasoning"]
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-flash"
        "#,
    )
    .unwrap_err();

    assert!(matches!(error, Error::DuplicateLadder(name) if name == "flash"));
}

#[test]
fn rejects_two_ladders_sharing_an_alias() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "reasoning"
        aliases = ["deep"]
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"

        [[ladders]]
        name = "flash"
        aliases = ["deep"]
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-flash"
        "#,
    )
    .unwrap_err();

    assert!(matches!(error, Error::DuplicateLadder(name) if name == "deep"));
}

#[test]
fn rejects_a_blank_alias() {
    let error = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "SURPLUS_API_KEY"

        [[ladders]]
        name = "reasoning"
        aliases = ["  "]
          [[ladders.rungs]]
          provider = "surplus"
          model = "deepseek-v4-pro"
        "#,
    )
    .unwrap_err();

    assert!(matches!(error, Error::Empty { what } if what.contains("alias")));
}

#[test]
fn a_ladder_without_aliases_still_parses() {
    let config = Config::parse(EXAMPLE).unwrap();

    assert_eq!(
        config.ladder("flash").unwrap().aliases,
        [] as [std::string::String; 0]
    );
}

#[test]
fn the_connect_deadline_defaults_to_ten_seconds_and_can_be_set() {
    assert_eq!(
        Server::default().connect_timeout,
        std::time::Duration::from_secs(10)
    );
    let config = Config::parse(&EXAMPLE.replace(
        "request_timeout = \"30s\"",
        "request_timeout = \"30s\"\nconnect_timeout = \"3s\"",
    ))
    .unwrap();
    assert_eq!(
        config.server.connect_timeout,
        std::time::Duration::from_secs(3)
    );
}

#[test]
fn a_seller_fence_is_read_and_held_to_the_marketplaces() {
    let config = Config::parse(
        r#"
        [providers.openrouter]
        kind = "openrouter"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "fast"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "deepseek/deepseek-v4.1-flash"
          only = ["wafer/us"]
        "#,
    )
    .unwrap();
    assert_eq!(
        config.ladder("fast").unwrap().rungs[0].only,
        vec!["wafer/us"]
    );

    // Surplus carries a fence as its own `provider` allow-list.
    let on_surplus = Config::parse(
        r#"
        [providers.surplus]
        kind = "surplus"
        base_url = "https://api.surplusintelligence.ai"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "fast"
          [[ladders.rungs]]
          provider = "surplus"
          model = "kimi-k3.1-pro"
          only = ["openrouter", "venice"]
        "#,
    )
    .unwrap();
    assert_eq!(
        on_surplus.ladder("fast").unwrap().rungs[0].only,
        vec!["openrouter", "venice"]
    );

    // Venice is a single seller and cannot carry a fence, and ignoring one
    // would unfence the rung.
    let on_venice = Config::parse(
        r#"
        [providers.venice]
        kind = "venice"
        base_url = "https://api.venice.ai/api/v1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "fast"
          [[ladders.rungs]]
          provider = "venice"
          model = "kimi-k3.1-pro"
          only = ["wafer"]
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&on_venice, Error::UnenforceableOnly { field, provider }
            if field.contains("rung 0") && provider == "venice"),
        "unexpected error: {on_venice}"
    );

    let on_fallback = Config::parse(
        r#"
        [providers.openrouter]
        kind = "openrouter"
        base_url = "https://openrouter.ai/api/v1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [providers.venice]
        kind = "venice"
        base_url = "https://api.venice.ai/api/v1"
        api_key_env = "LADDER_TEST_UNSET_KEY"

        [[ladders]]
        name = "fast"
          [[ladders.rungs]]
          provider = "openrouter"
          model = "deepseek/deepseek-v4.1-flash"
          [ladders.fallback]
          provider = "venice"
          model = "deepseek-v4.1-flash"
          only = ["wafer"]
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(&on_fallback, Error::UnenforceableOnly { field, .. } if field.contains("fallback")),
        "unexpected error: {on_fallback}"
    );
}
