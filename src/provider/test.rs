//! Unit tests for the provider dispatch layer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::config::ProviderKind;

fn provider(kind: ProviderKind) -> Provider {
    Provider {
        kind,
        base_url: "https://example.test/v1".to_string(),
        api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
        max_cost_per_1m: None,
        headers: std::collections::BTreeMap::new(),
    }
}

#[test]
fn an_injected_credential_is_used() {
    let client = Client::with_credential(
        "surplus",
        provider(ProviderKind::Surplus),
        reqwest::Client::new(),
        Some("secret".to_string()),
    );

    assert_eq!(client.name(), "surplus");
    assert!(client.has_credential());
    assert_eq!(client.credential_variable(), "LADDER_TEST_UNSET_KEY");
}

#[test]
fn a_blank_credential_counts_as_absent() {
    // An empty or whitespace-only variable is a misconfiguration, not a key.
    for blank in ["", "   ", "\n"] {
        let client = Client::with_credential(
            "surplus",
            provider(ProviderKind::Surplus),
            reqwest::Client::new(),
            Some(blank.to_string()),
        );
        assert!(
            !client.has_credential(),
            "{blank:?} should not count as a key"
        );
    }
}

#[test]
fn an_absent_environment_variable_leaves_the_client_without_a_credential() {
    // The variable name is deliberately one nothing sets.
    let client = Client::new(
        "surplus",
        provider(ProviderKind::Surplus),
        reqwest::Client::new(),
    );
    assert!(!client.has_credential());
}

#[test]
fn a_credential_is_trimmed() {
    let client = Client::with_credential(
        "surplus",
        provider(ProviderKind::Surplus),
        reqwest::Client::new(),
        Some("  secret  ".to_string()),
    );
    assert!(client.has_credential());
}

#[test]
fn the_serving_sub_provider_is_read_from_the_response_body() {
    assert_eq!(
        served_by(br#"{"provider":"DeepInfra","choices":[]}"#),
        Some("DeepInfra".to_string())
    );
}

/// A Surplus media job names its seller as `served_by`, and as `unknown` until
/// one has picked the job up — which is nobody, not a seller called "unknown".
#[test]
fn a_media_jobs_seller_is_read_from_served_by() {
    assert_eq!(
        served_by(br#"{"object":"media.job","served_by":"api.venice.ai"}"#),
        Some("api.venice.ai".to_string())
    );
    assert_eq!(
        served_by(br#"{"object":"media.job","served_by":"unknown"}"#),
        None
    );
    // `provider` still wins where both are present.
    assert_eq!(
        served_by(br#"{"provider":"DeepInfra","served_by":"x"}"#),
        Some("DeepInfra".to_string())
    );
}

#[test]
fn a_body_without_a_provider_field_names_nobody() {
    // Anthropic responses carry no top-level `provider`, and guessing is worse
    // than reporting nothing.
    assert_eq!(served_by(br#"{"type":"message","content":[]}"#), None);
    assert_eq!(served_by(b"not json"), None);
    assert_eq!(served_by(br#"{"provider":42}"#), None);
}

#[test]
fn statuses_are_classified_by_who_is_at_fault() {
    assert_eq!(
        classify_status(reqwest::StatusCode::OK),
        Disposition::Served
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::NO_CONTENT),
        Disposition::Served
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::BAD_GATEWAY),
        Disposition::Advance
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::TOO_MANY_REQUESTS),
        Disposition::Advance
    );
    // The router holds the marketplace credential, not the caller, so an
    // upstream refusing to authenticate us is a rung that cannot serve rather
    // than a request that cannot be made. A live Surplus outage answered 403
    // to every ladder and killed five runs that had a second provider one rung
    // below.
    assert_eq!(
        classify_status(reqwest::StatusCode::UNAUTHORIZED),
        Disposition::Advance
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::FORBIDDEN),
        Disposition::Advance
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED),
        Disposition::Advance
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::REQUEST_TIMEOUT),
        Disposition::Advance
    );
    // The rest of 4xx describes the request, which every rung would refuse
    // identically, so walking the ladder would only report the last refusal.
    assert_eq!(
        classify_status(reqwest::StatusCode::UNPROCESSABLE_ENTITY),
        Disposition::CallerError
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::BAD_REQUEST),
        Disposition::CallerError
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::NOT_FOUND),
        Disposition::CallerError
    );
    assert_eq!(
        classify_status(reqwest::StatusCode::PAYLOAD_TOO_LARGE),
        Disposition::CallerError
    );
}

/// A loopback upstream that answers every route this crate calls.
async fn upstream() -> String {
    use axum::routing::{get, post};

    let app = axum::Router::new()
        .route(
            "/models/{author}/{model}/endpoints",
            get(|| async {
                axum::Json(serde_json::json!({
                    "data": { "endpoints": [{
                        "provider_name": "DeepInfra", "tag": "deepinfra", "status": 0,
                        "pricing": { "prompt": "0.0000001", "completion": "0.0000002" },
                    }]}
                }))
            }),
        )
        .route(
            "/credits",
            get(|| async {
                axum::Json(serde_json::json!({
                    "data": { "total_credits": 20.0, "total_usage": 8.0 }
                }))
            }),
        )
        .route(
            "/chat/completions",
            post(|headers: axum::http::HeaderMap| async move {
                // Echo back what the client sent, so the test can assert on it.
                axum::Json(serde_json::json!({
                    "provider": "DeepInfra",
                    "authorization": headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default(),
                    "referer": headers
                        .get("http-referer")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default(),
                    "anthropic_version": headers
                        .get("anthropic-version")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default(),
                }))
            }),
        )
        // Mistral's own path, which carries the version in the path rather than
        // in the base URL. Echoes the body so a test can see the rewrite.
        .route(
            "/v1/chat/completions",
            post(|body: axum::Json<serde_json::Value>| async move {
                axum::Json(serde_json::json!({ "sent": body.0 }))
            }),
        )
        // Mistral's embeddings surface, echoing the body for the same reason.
        .route(
            "/v1/embeddings",
            post(|body: axum::Json<serde_json::Value>| async move {
                axum::Json(serde_json::json!({ "sent": body.0 }))
            }),
        )
        // Venice's own path, which roots its version at `/api/v1`. Echoes the
        // body for the same reason.
        .route(
            "/api/v1/chat/completions",
            post(|body: axum::Json<serde_json::Value>| async move {
                axum::Json(serde_json::json!({ "sent": body.0 }))
            }),
        )
        .merge(video_job_routes())
        .route(
            "/messages",
            post(|headers: axum::http::HeaderMap| async move {
                axum::Json(serde_json::json!({
                    "anthropic_version": headers
                        .get("anthropic-version")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default(),
                }))
            }),
        )
        // The OpenAI responses surface. Echoes both the body and the version
        // header, so a test can see the rewrite and see that this surface is
        // not mistaken for the Anthropic one.
        .route(
            "/responses",
            post(
                |headers: axum::http::HeaderMap, body: axum::Json<serde_json::Value>| async move {
                    axum::Json(serde_json::json!({
                        "provider": "DeepInfra",
                        "sent": body.0,
                        "anthropic_version": headers
                            .get("anthropic-version")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default(),
                    }))
                },
            ),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

/// Surplus's video job, polled and cancelled at one path. Each answer names
/// the job it was asked about and what the method did to it, so a test can see
/// which was relayed.
fn video_job_routes() -> axum::Router {
    use axum::extract::Path;
    use axum::routing::get;

    axum::Router::new().route(
        "/v1/video/generations/{id}",
        get(|Path(id): Path<String>| async move {
            axum::Json(serde_json::json!({
                "id": id, "status": "completed", "served_by": "api.venice.ai",
            }))
        })
        .delete(|Path(id): Path<String>| async move {
            axum::Json(serde_json::json!({ "id": id, "status": "canceled" }))
        }),
    )
}

fn openrouter_client(base_url: &str) -> Client {
    let mut headers = std::collections::BTreeMap::new();
    headers.insert(
        "HTTP-Referer".to_string(),
        "https://example.test/".to_string(),
    );
    Client::with_credential(
        "openrouter",
        Provider {
            kind: ProviderKind::OpenRouter,
            base_url: base_url.to_string(),
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers,
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    )
}

fn chosen() -> Chosen {
    Chosen {
        rung: 0,
        provider: "openrouter".to_string(),
        model: "deepseek/deepseek-v4-flash".to_string(),
        cap_per_1m: Some(0.30),
        admitted: Vec::new(),
        cheapest_per_1m: None,
        min_discount_pct: None,
        prefer: vec!["deepinfra".to_string()],
        only: Vec::new(),
        reasoning_effort: None,
        score_multiplier: 1.0,
        score: None,
    }
}

#[tokio::test]
async fn openrouter_prices_and_balance_are_fetched_and_parsed() {
    let client = openrouter_client(&upstream().await);

    let prices = client
        .fetch_prices("deepseek/deepseek-v4-flash")
        .await
        .unwrap();
    assert_eq!(prices.offers[0].provider, "DeepInfra");
    assert!((prices.offers[0].completion_per_1m - 0.2).abs() < 1e-9);

    // total_credits 20 minus total_usage 8.
    let balance = client.fetch_balance().await.unwrap();
    assert!((balance - 12.0).abs() < 1e-9);
}

#[tokio::test]
async fn the_credential_and_configured_headers_reach_the_upstream() {
    let client = openrouter_client(&upstream().await);

    let dispatched = client
        .infer(
            &chosen(),
            Wire::OpenAi,
            &serde_json::json!({ "messages": [] }),
        )
        .await
        .unwrap();

    let body: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    assert_eq!(body["authorization"], "Bearer test-key");
    assert_eq!(body["referer"], "https://example.test/");
    // The OpenAI surface must not carry an Anthropic version header.
    assert_eq!(body["anthropic_version"], "");
    assert_eq!(dispatched.served_by, Some("DeepInfra".to_string()));
    assert_eq!(client.classify(&dispatched), Disposition::Served);
}

#[tokio::test]
async fn the_anthropic_surface_sends_the_version_header() {
    let client = openrouter_client(&upstream().await);

    let dispatched = client
        .infer(
            &chosen(),
            Wire::Anthropic,
            &serde_json::json!({ "messages": [] }),
        )
        .await
        .unwrap();

    let body: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    // Both marketplaces reject a Messages request without it.
    assert_eq!(body["anthropic_version"], "2023-06-01");
}

/// The responses surface reaches the responses endpoint, carries the
/// credential, and must not pick up the Anthropic version header on the way.
#[tokio::test]
async fn the_responses_surface_reaches_the_responses_endpoint() {
    let client = openrouter_client(&upstream().await);

    let dispatched = client
        .infer(
            &chosen(),
            Wire::Responses,
            &serde_json::json!({ "model": "flash", "input": "hello" }),
        )
        .await
        .unwrap();

    assert!(dispatched.status.is_success());
    let echoed: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    // The ladder name the caller sent is replaced by the rung's model...
    assert_eq!(echoed["sent"]["model"], "deepseek/deepseek-v4-flash");
    // ...the prompt is relayed untouched...
    assert_eq!(echoed["sent"]["input"], "hello");
    // ...and this is not the Anthropic surface.
    assert_eq!(echoed["anthropic_version"], "");
    assert_eq!(dispatched.served_by, Some("DeepInfra".to_string()));
    assert_eq!(client.classify(&dispatched), Disposition::Served);
}

#[tokio::test]
async fn an_unreachable_upstream_is_reported_as_an_upstream_error() {
    // Port 1 on loopback refuses connections immediately.
    let client = openrouter_client("http://127.0.0.1:1");

    assert!(matches!(
        client.fetch_prices("m").await.unwrap_err(),
        Error::Upstream { .. }
    ));
    assert!(matches!(
        client.fetch_balance().await.unwrap_err(),
        Error::Upstream { .. }
    ));
    assert!(matches!(
        client
            .infer(&chosen(), Wire::OpenAi, &serde_json::json!({}))
            .await
            .unwrap_err(),
        Error::Upstream { .. }
    ));
}

#[tokio::test]
async fn a_trailing_slash_on_the_base_url_does_not_double_up() {
    let base = upstream().await;
    let client = openrouter_client(&format!("{base}/"));

    // A doubled slash would 404; this succeeding is the assertion.
    assert!(client.fetch_balance().await.is_ok());
}

/// A declared effort reaches the body the upstream actually receives.
#[test]
fn a_declared_effort_is_injected_on_the_openai_surface() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("xhigh".to_string());
    let mut body = serde_json::json!({ "model": "max-reasoning", "messages": [] });

    apply_reasoning_effort(&mut body, &chosen, Wire::OpenAi);

    assert_eq!(body["reasoning_effort"], "xhigh");
}

/// The caller always wins: a request that asked to think less must not be made
/// expensive by the ladder it happened to select.
#[test]
fn a_callers_own_depth_is_never_overwritten() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("xhigh".to_string());

    let mut explicit = serde_json::json!({ "messages": [], "reasoning_effort": "low" });
    apply_reasoning_effort(&mut explicit, &chosen, Wire::OpenAi);
    assert_eq!(explicit["reasoning_effort"], "low");

    // The other spelling counts as the caller having decided, too.
    let mut structured = serde_json::json!({ "messages": [], "reasoning": { "effort": "low" } });
    apply_reasoning_effort(&mut structured, &chosen, Wire::OpenAi);
    assert!(structured.get("reasoning_effort").is_none());
}

/// Anthropic spells depth as a `thinking` budget, so inventing an `OpenAI` field
/// there would be translating between dialects rather than relaying.
#[test]
fn the_anthropic_surface_is_left_alone() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("high".to_string());
    let mut body = serde_json::json!({ "messages": [] });

    apply_reasoning_effort(&mut body, &chosen, Wire::Anthropic);

    assert!(body.get("reasoning_effort").is_none());
}

/// An embedding model does not reason, so a ladder's declared depth stops at
/// this surface rather than becoming a 400 on a request that was otherwise
/// fine.
#[test]
fn the_embeddings_surface_is_left_alone() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("high".to_string());
    let mut body = serde_json::json!({ "input": "hello" });

    apply_reasoning_effort(&mut body, &chosen, Wire::Embeddings);

    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("reasoning").is_none());
}

/// An image or video model does not think, and the field would be a 400 from
/// a request that was otherwise fine.
#[test]
fn the_media_surfaces_are_left_alone() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("high".to_string());
    for wire in [Wire::Images, Wire::Video] {
        let mut body = serde_json::json!({ "prompt": "a cat" });
        apply_reasoning_effort(&mut body, &chosen, wire);
        assert_eq!(body, serde_json::json!({ "prompt": "a cat" }), "{wire:?}");
    }
    assert!(Wire::Images.is_media());
    assert!(Wire::Video.is_media());
    assert!(!Wire::OpenAi.is_media());
    assert!(!Wire::Embeddings.is_media());
}

/// A ladder that declares nothing changes nothing.
#[test]
fn no_declared_effort_inserts_nothing() {
    let mut body = serde_json::json!({ "messages": [] });
    apply_reasoning_effort(&mut body, &chosen(), Wire::OpenAi);
    assert!(body.get("reasoning_effort").is_none());
}

/// The responses surface spells depth as a `reasoning` object. Sending the chat
/// spelling would leave an unknown top-level key in the body and buy none of
/// the depth the ladder declared.
#[test]
fn a_declared_effort_takes_the_responses_spelling_on_that_surface() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("high".to_string());
    let mut body = serde_json::json!({ "model": "reasoning", "input": "hello" });

    apply_reasoning_effort(&mut body, &chosen, Wire::Responses);

    assert_eq!(body["reasoning"]["effort"], "high");
    assert!(
        body.get("reasoning_effort").is_none(),
        "the chat-completions spelling must not also be sent"
    );
}

/// The caller wins on the responses surface too, in either spelling.
#[test]
fn a_callers_own_depth_survives_on_the_responses_surface() {
    let mut chosen = chosen();
    chosen.reasoning_effort = Some("xhigh".to_string());

    let mut structured = serde_json::json!({ "input": "", "reasoning": { "effort": "low" } });
    apply_reasoning_effort(&mut structured, &chosen, Wire::Responses);
    assert_eq!(structured["reasoning"]["effort"], "low");

    let mut flat = serde_json::json!({ "input": "", "reasoning_effort": "low" });
    apply_reasoning_effort(&mut flat, &chosen, Wire::Responses);
    assert!(flat.get("reasoning").is_none());
}

/// Each surface is relayed to the marketplace's own native endpoint for that
/// format, so no field is lost translating between them.
#[test]
fn each_surface_maps_to_its_own_native_path() {
    assert_eq!(
        openrouter::inference_path(Wire::OpenAi),
        "/chat/completions"
    );
    assert_eq!(openrouter::inference_path(Wire::Anthropic), "/messages");
    assert_eq!(openrouter::inference_path(Wire::Responses), "/responses");

    let mut capped = chosen();
    capped.min_discount_pct = Some(40);
    // Surplus puts the responses surface under the same root as chat
    // completions, not under the `/anthropic` one, and takes the discount
    // prefix in the same leading position.
    assert_eq!(
        surplus::inference_path(&chosen(), Wire::Responses),
        "/v1/responses"
    );
    assert_eq!(
        surplus::inference_path(&capped, Wire::Responses),
        "/min40/v1/responses"
    );

    // The media arms on the providers that decline both surfaces are never
    // consulted; they are spelled the `OpenAI` way for want of a better one.
    assert_eq!(
        openrouter::inference_path(Wire::Images),
        "/images/generations"
    );
    assert_eq!(
        openrouter::inference_path(Wire::Video),
        "/video/generations"
    );
    assert_eq!(
        mistral::inference_path(Wire::Images),
        "/v1/images/generations"
    );
    assert_eq!(
        mistral::inference_path(Wire::Video),
        "/v1/video/generations"
    );
    assert_eq!(
        venice::inference_path(Wire::Images),
        "/api/v1/images/generations"
    );
    assert_eq!(
        venice::inference_path(Wire::Video),
        "/api/v1/video/generations"
    );
}

/// The upstream's own backoff is read when it gives one, and only in the form
/// that is unambiguous.
#[test]
fn retry_after_is_read_in_its_delta_seconds_form() {
    assert_eq!(
        parse_retry_after(Some("45")),
        Some(std::time::Duration::from_secs(45))
    );
    assert_eq!(
        parse_retry_after(Some("  45  ")),
        Some(std::time::Duration::from_secs(45))
    );
    // "Retry immediately" is not a request to be parked.
    assert_eq!(parse_retry_after(Some("0")), None);
    // The HTTP-date form is legal and would need a clock-skew guess to convert;
    // the configured default is a better answer than a guess.
    assert_eq!(
        parse_retry_after(Some("Wed, 21 Oct 2026 07:28:00 GMT")),
        None
    );
    assert_eq!(parse_retry_after(None), None);
}

fn mistral_client(base_url: &str) -> Client {
    Client::with_credential(
        "mistral",
        Provider {
            kind: ProviderKind::Mistral,
            base_url: base_url.to_string(),
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    )
}

fn scribe_rung() -> Chosen {
    Chosen {
        rung: 0,
        provider: "mistral".to_string(),
        model: "labs-leanstral-1-5".to_string(),
        cap_per_1m: None,
        admitted: Vec::new(),
        cheapest_per_1m: None,
        min_discount_pct: None,
        prefer: Vec::new(),
        only: Vec::new(),
        reasoning_effort: None,
        score_multiplier: 1.0,
        score: None,
    }
}

/// A direct endpoint has one seller, so there is no order book and no balance.
/// Asked for either, it says so rather than inventing an empty answer that the
/// engine would read as "every seller is down".
#[tokio::test]
async fn a_direct_provider_publishes_neither_prices_nor_a_balance() {
    let client = mistral_client(&upstream().await);
    assert!(!client.is_marketplace());

    match client.fetch_prices("labs-leanstral-1-5").await {
        Err(Error::NoMarketData { provider, what }) => {
            assert_eq!(provider, "mistral");
            assert_eq!(what, "order book");
        }
        other => panic!("expected NoMarketData, got {other:?}"),
    }

    match client.fetch_balance().await {
        Err(Error::NoMarketData { what, .. }) => assert_eq!(what, "balance"),
        other => panic!("expected NoMarketData, got {other:?}"),
    }
}

#[tokio::test]
async fn a_direct_provider_serves_the_openai_surface() {
    let client = mistral_client(&upstream().await);

    let dispatched = client
        .infer(
            &scribe_rung(),
            Wire::OpenAi,
            &serde_json::json!({ "model": "scribe", "messages": [] }),
        )
        .await
        .unwrap();

    assert!(dispatched.status.is_success());
    let echoed: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    // The ladder name the caller sent is replaced by the rung's model, and the
    // request went to Mistral's own path rather than a marketplace's.
    assert_eq!(echoed["sent"]["model"], "labs-leanstral-1-5");
}

/// A direct provider publishes embeddings as well as chat, and the two are
/// different endpoints rather than different bodies at one endpoint.
#[tokio::test]
async fn a_direct_provider_serves_the_embeddings_surface() {
    let client = mistral_client(&upstream().await);

    let dispatched = client
        .infer(
            &scribe_rung(),
            Wire::Embeddings,
            &serde_json::json!({ "model": "scribe", "input": "hello" }),
        )
        .await
        .unwrap();

    assert!(dispatched.status.is_success());
    let echoed: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    assert_eq!(echoed["sent"]["model"], "labs-leanstral-1-5");
    // The caller's payload is relayed untouched; only the model is rewritten.
    assert_eq!(echoed["sent"]["input"], "hello");
}

/// Only the chat-completions and embeddings surfaces exist here, so a request
/// on either of the others is declined before the round trip. The failover loop
/// reads that as this rung's failure and takes the next one.
///
/// The declined surface is named in the error rather than assumed: a caller
/// told "mistral does not serve the Anthropic Messages API" when they posted to
/// `/v1/responses` would go looking in the wrong place.
#[tokio::test]
async fn a_direct_provider_declines_every_surface_it_does_not_publish() {
    let client = mistral_client(&upstream().await);

    for (declined, expected) in [
        (Wire::Anthropic, "Anthropic Messages"),
        (Wire::Responses, "OpenAI Responses"),
    ] {
        match client
            .infer(
                &scribe_rung(),
                declined,
                &serde_json::json!({ "input": "" }),
            )
            .await
        {
            Err(Error::UnsupportedWire { provider, wire }) => {
                assert_eq!(provider, "mistral");
                assert_eq!(wire, expected);
            }
            other => panic!("expected UnsupportedWire for {declined:?}, got {other:?}"),
        }
    }
}

/// Surplus publishes the responses surface but its event stream is truncated,
/// so only the *streaming* form is declined - before the round trip, which is
/// what lets the failover loop take a rung whose stream is complete.
///
/// The narrowness is the point, and is asserted in both directions: refusing
/// the non-streaming form too would strand traffic Surplus serves correctly,
/// including the cheapest rungs on every ladder.
#[tokio::test]
async fn surplus_declines_only_a_streaming_responses_request() {
    let base = upstream().await;
    let client = Client::with_credential(
        "surplus",
        Provider {
            kind: ProviderKind::Surplus,
            base_url: base,
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    );

    match client
        .infer(
            &surplus_rung(),
            Wire::Responses,
            &serde_json::json!({ "stream": true, "input": [] }),
        )
        .await
    {
        Err(Error::UnsupportedWire { provider, wire }) => {
            assert_eq!(provider, "surplus");
            // Named precisely: a caller told merely "does not serve the OpenAI
            // Responses API" would conclude the surface is absent, and it is
            // not - only its stream is unusable.
            assert_eq!(wire, "streaming OpenAI Responses");
        }
        other => panic!("expected UnsupportedWire, got {other:?}"),
    }

    // Everything else still dispatches. The mock has no route for these, so
    // what is being asserted is that a request went out at all rather than
    // being refused locally.
    for (wire, body) in [
        (Wire::Responses, serde_json::json!({ "input": [] })),
        (
            Wire::Responses,
            serde_json::json!({ "stream": false, "input": [] }),
        ),
        (
            Wire::OpenAi,
            serde_json::json!({ "stream": true, "messages": [] }),
        ),
        (
            Wire::Anthropic,
            serde_json::json!({ "stream": true, "messages": [] }),
        ),
    ] {
        assert!(
            client.infer(&surplus_rung(), wire, &body).await.is_ok(),
            "{wire:?} with stream={:?} should have been dispatched",
            body.get("stream")
        );
    }
}

/// The media surfaces are Surplus's alone. `OpenRouter` generates images
/// through a chat-completions extension rather than `/v1/images` and has no
/// video route, so a rung there declines before the round trip and the ladder
/// advances — the same shape as a Mistral rung declining a Messages request.
#[tokio::test]
async fn only_surplus_serves_the_media_surfaces() {
    let base = upstream().await;
    let openrouter = openrouter_client(&base);
    let mistral = mistral_client(&base);
    let venice = venice_client(&base);

    for wire in [Wire::Images, Wire::Video] {
        for (client, name) in [
            (&openrouter, "openrouter"),
            (&mistral, "mistral"),
            (&venice, "venice"),
        ] {
            assert!(!client.serves(wire), "{name} {wire:?}");
            match client
                .infer(&chosen(), wire, &serde_json::json!({ "prompt": "x" }))
                .await
            {
                Err(Error::UnsupportedWire { provider, .. }) => assert_eq!(provider, name),
                other => panic!("expected {name} to decline {wire:?}, got {other:?}"),
            }
        }
    }

    let surplus = Client::with_credential(
        "surplus",
        Provider {
            kind: ProviderKind::Surplus,
            base_url: base,
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    );
    assert!(surplus.serves(Wire::Images));
    assert!(surplus.serves(Wire::Video));
}

/// A job's poll and cancel are relayed with the router's credential to the
/// un-prefixed job path, and only a provider that serves the video surface is
/// asked.
#[tokio::test]
async fn a_video_job_is_polled_and_cancelled_through_relay() {
    let base = upstream().await;
    let surplus = Client::with_credential(
        "surplus",
        Provider {
            kind: ProviderKind::Surplus,
            base_url: base.clone(),
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    );
    let path = surplus::video_job_path("job-1");

    let polled = surplus.relay(reqwest::Method::GET, &path).await.unwrap();
    assert_eq!(polled.status, reqwest::StatusCode::OK);
    assert_eq!(polled.served_by.as_deref(), Some("api.venice.ai"));
    let body: serde_json::Value = serde_json::from_slice(&polled.body).unwrap();
    assert_eq!(body["id"], "job-1");
    assert_eq!(body["status"], "completed");

    let cancelled = surplus.relay(reqwest::Method::DELETE, &path).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&cancelled.body).unwrap();
    assert_eq!(body["status"], "canceled");

    match openrouter_client(&base)
        .relay(reqwest::Method::GET, &path)
        .await
    {
        Err(Error::UnsupportedWire { provider, wire }) => {
            assert_eq!(provider, "openrouter");
            assert_eq!(wire, "Video Generations");
        }
        other => panic!("expected UnsupportedWire, got {other:?}"),
    }

    // A transport failure is reported as one rather than swallowed.
    let closed = Client::with_credential(
        "surplus",
        Provider {
            kind: ProviderKind::Surplus,
            base_url: "http://127.0.0.1:1".to_string(),
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    );
    assert!(matches!(
        closed.relay(reqwest::Method::GET, &path).await,
        Err(Error::Upstream { .. })
    ));
}

fn surplus_rung() -> Chosen {
    Chosen {
        rung: 0,
        provider: "surplus".to_string(),
        model: "deepseek-v4-flash".to_string(),
        cap_per_1m: None,
        admitted: Vec::new(),
        cheapest_per_1m: None,
        min_discount_pct: None,
        prefer: Vec::new(),
        only: Vec::new(),
        reasoning_effort: None,
        score_multiplier: 1.0,
        score: None,
    }
}

fn venice_client(base_url: &str) -> Client {
    Client::with_credential(
        "venice",
        Provider {
            kind: ProviderKind::Venice,
            base_url: base_url.to_string(),
            api_key_env: "LADDER_TEST_UNSET_KEY".to_string(),
            max_cost_per_1m: None,
            headers: std::collections::BTreeMap::new(),
        },
        reqwest::Client::new(),
        Some("test-key".to_string()),
    )
}

fn uncensored_rung() -> Chosen {
    Chosen {
        rung: 1,
        provider: "venice".to_string(),
        model: "venice-uncensored-1-2".to_string(),
        cap_per_1m: None,
        admitted: Vec::new(),
        cheapest_per_1m: None,
        min_discount_pct: None,
        prefer: Vec::new(),
        only: Vec::new(),
        reasoning_effort: None,
        score_multiplier: 1.0,
        score: None,
    }
}

/// Venice is direct for the same reasons Mistral is, and answers the same way
/// when asked for market data it does not publish.
#[tokio::test]
async fn venice_publishes_neither_prices_nor_a_balance() {
    let client = venice_client(&upstream().await);
    assert!(!client.is_marketplace());

    match client.fetch_prices("venice-uncensored-1-2").await {
        Err(Error::NoMarketData { provider, what }) => {
            assert_eq!(provider, "venice");
            assert_eq!(what, "order book");
        }
        other => panic!("expected NoMarketData, got {other:?}"),
    }

    match client.fetch_balance().await {
        Err(Error::NoMarketData { provider, what }) => {
            assert_eq!(provider, "venice");
            assert_eq!(what, "balance");
        }
        other => panic!("expected NoMarketData, got {other:?}"),
    }
}

/// The rewrite that matters on this provider travels with the request: the
/// model, and the refusal of Venice's house system prompt.
#[tokio::test]
async fn venice_serves_the_openai_surface_without_its_house_system_prompt() {
    let client = venice_client(&upstream().await);

    let dispatched = client
        .infer(
            &uncensored_rung(),
            Wire::OpenAi,
            &serde_json::json!({ "model": "uncensored", "messages": [] }),
        )
        .await
        .unwrap();

    assert!(dispatched.status.is_success());
    let echoed: serde_json::Value = serde_json::from_slice(&dispatched.body).unwrap();
    assert_eq!(echoed["sent"]["model"], "venice-uncensored-1-2");
    assert_eq!(
        echoed["sent"]["venice_parameters"]["include_venice_system_prompt"],
        false
    );
}

#[tokio::test]
async fn venice_declines_the_anthropic_surface() {
    let client = venice_client(&upstream().await);

    match client
        .infer(
            &uncensored_rung(),
            Wire::Anthropic,
            &serde_json::json!({ "messages": [] }),
        )
        .await
    {
        Err(Error::UnsupportedWire { provider, wire }) => {
            assert_eq!(provider, "venice");
            assert_eq!(wire, "Anthropic Messages");
        }
        other => panic!("expected UnsupportedWire, got {other:?}"),
    }
}

/// The marketplaces both poll; the direct endpoints are the ones that do not.
#[test]
fn only_the_marketplaces_are_polled_for_market_data() {
    for kind in [ProviderKind::OpenRouter, ProviderKind::Surplus] {
        let client = Client::with_credential(
            "market",
            provider(kind),
            reqwest::Client::new(),
            Some("k".to_string()),
        );
        assert!(client.is_marketplace());
    }
}

#[test]
fn only_an_explicit_true_counts_as_a_streaming_request() {
    use crate::provider::types::is_streaming;

    assert!(is_streaming(&serde_json::json!({ "stream": true })));
    // A missing, false, or non-boolean `stream` is every surface's own
    // default, and reading it as streaming would refuse a Surplus rung that
    // can serve the request perfectly well.
    assert!(!is_streaming(&serde_json::json!({ "stream": false })));
    assert!(!is_streaming(&serde_json::json!({ "stream": "true" })));
    assert!(!is_streaming(&serde_json::json!({})));
    assert!(!is_streaming(&serde_json::json!(42)));
}

#[test]
fn a_session_reaches_surplus_and_openrouter_as_both_sticky_routing_keys() {
    for kind in [ProviderKind::Surplus, ProviderKind::OpenRouter] {
        let mut body = serde_json::json!({ "messages": [] });
        apply_session(&mut body, Some("thread-7"), kind, Wire::OpenAi);
        assert_eq!(body["session_id"], "thread-7", "{kind:?}");
        assert_eq!(body["prompt_cache_key"], "thread-7", "{kind:?}");
    }
}

#[test]
fn a_callers_own_session_keys_are_never_overwritten() {
    let mut body = serde_json::json!({ "session_id": "mine", "prompt_cache_key": "cache" });
    apply_session(
        &mut body,
        Some("router"),
        ProviderKind::Surplus,
        Wire::OpenAi,
    );
    assert_eq!(body["session_id"], "mine");
    assert_eq!(body["prompt_cache_key"], "cache");
}

#[test]
fn no_session_key_is_sent_without_a_session_elsewhere_or_off_the_chat_surface() {
    let untouched = |session, kind, wire| {
        let mut body = serde_json::json!({ "messages": [] });
        apply_session(&mut body, session, kind, wire);
        body == serde_json::json!({ "messages": [] })
    };
    assert!(untouched(None, ProviderKind::Surplus, Wire::OpenAi));
    assert!(untouched(Some("s"), ProviderKind::Venice, Wire::OpenAi));
    assert!(untouched(Some("s"), ProviderKind::Mistral, Wire::OpenAi));
    assert!(untouched(Some("s"), ProviderKind::Surplus, Wire::Anthropic));
    assert!(untouched(Some("s"), ProviderKind::Surplus, Wire::Responses));
    assert!(untouched(
        Some("s"),
        ProviderKind::OpenRouter,
        Wire::Embeddings
    ));
}

#[test]
fn a_streams_sub_provider_is_read_from_its_first_event() {
    let chunk = b": OPENROUTER PROCESSING\n\ndata: {\"provider\":\"Morph\",\"choices\":[]}\n\n";
    assert_eq!(super::served_by_in_stream(chunk), Some("Morph".to_string()));
    assert_eq!(super::served_by_in_stream(b"data: [DONE]\n\n"), None);
    assert_eq!(super::served_by_in_stream(b": keep-alive\n"), None);
}

#[test]
fn a_surplus_model_listing_names_its_window_and_a_zero_names_none() {
    assert_eq!(
        surplus::parse_context_length(br#"{"id":"m","context_length":1048576}"#),
        Some(1_048_576)
    );
    assert_eq!(
        surplus::parse_context_length(br#"{"id":"m","context_length":0}"#),
        None
    );
    assert_eq!(surplus::parse_context_length(br#"{"id":"m"}"#), None);
    assert_eq!(surplus::parse_context_length(b"not json"), None);
    assert_eq!(
        surplus::model_path("deepseek-v4.1-flash"),
        "/v1/models/deepseek-v4.1-flash"
    );
}

#[test]
fn openrouter_reports_the_smallest_window_among_usable_endpoints() {
    let body = br#"{"data":{"endpoints":[
        {"provider_name":"A","pricing":{"prompt":"0","completion":"0"},"status":0,"context_length":1048576},
        {"provider_name":"B","pricing":{"prompt":"0","completion":"0"},"status":0,"context_length":163840},
        {"provider_name":"C","pricing":{"prompt":"0","completion":"0"},"status":-1,"context_length":8192},
        {"provider_name":"D","pricing":{"prompt":"0","completion":"0"},"status":0}
    ]}}"#;
    assert_eq!(
        openrouter::parse_endpoints(body).unwrap().context_length,
        Some(163_840)
    );
}
