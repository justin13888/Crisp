//! # crisp-smoke
//!
//! Drives a running private Crisp stack (`scripts/smoke.sh`) as the people
//! around it would: an outsider, a cook in the web app, and the cook's agent
//! through the real `crisp-mcp`. The first step that goes wrong ends it.
#![forbid(unsafe_code)]

mod agent;
mod browser;

use agent::Agent;
use browser::Browser;
use crisp_core::model::primitives::Timestamp;
use crisp_core::sign::IdentitySeed;
use crisp_core::verify::{Trust, verify};
use crisp_mcp::api::types;
use eyre::{Context as _, OptionExt as _, Result, ensure, eyre};
use serde_json::{Value, json};

/// The one user the mock provider lets in, and the username they register.
const COOK: &str = "cook";

/// A setting `scripts/smoke.sh` passes.
fn setting(name: &str) -> Result<String> {
    std::env::var(name).wrap_err_with(|| format!("{name} is not set: run `just smoke`"))
}

/// Announces a step that passed.
fn passed(step: &str) {
    println!("ok    {step}");
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let url = setting("CRISP_SMOKE_URL")?;
    let issuer = setting("CRISP_SMOKE_ISSUER")?;
    let seed = IdentitySeed::generate()?;
    let browser = Browser::new(&url, &issuer, seed.keyset())?;

    web_app_is_served(&browser).await?;
    passed("the web app and the API share one origin");
    outsiders_are_kept_out(&browser).await?;
    passed("an outsider can neither register nor read");

    browser.register(COOK).await?;
    let session = browser.sign_in(COOK).await?;
    ensure!(browser.is_signed_in(&session).await?, "no session");
    passed("a cook the provider knows registers and signs in");

    let agent = Agent::start(&setting("CRISP_SMOKE_MCP")?, &url, COOK, &seed).await?;
    let device = approve_the_device(&browser, &agent, &session).await?;
    passed("crisp-mcp waits for approval, and works once approved");

    a_recipe_is_published_and_revised(&browser, &agent, &session).await?;
    passed("the agent saves, publishes, searches, and revises a recipe");

    browser.end_provider_session(COOK).await?;
    ensure!(
        !browser.is_signed_in(&session).await?,
        "the web session outlived the back-channel logout"
    );
    passed("a back-channel logout ends the web session");

    search(&agent).await.wrap_err("before the removal")?;
    let session = browser.sign_in(COOK).await?;
    let app = browser.signed_in(&session)?;
    app.remove_device(device)
        .await
        .map_err(|e| eyre!("removing the device: {e}"))?;
    let refused = agent.refused("search_server", json!({})).await?;
    ensure!(refused.contains("waiting for approval"), "{refused}");
    passed("removing the device ends the agent's access at once");

    agent.stop().await
}

/// Checks both halves of the origin, and that the server says it is private.
async fn web_app_is_served(browser: &Browser) -> Result<()> {
    for path in ["/", "/settings"] {
        let page = browser.get(path).await?.error_for_status()?;
        let policy = page.headers().get("content-security-policy");
        ensure!(policy.is_some(), "{path} has no Content-Security-Policy");
        let page = page.text().await?;
        ensure!(page.contains("id=\"root\""), "{path} is not the web app");
    }
    let info = browser.anonymous().server_info().await;
    let info = info.map_err(|e| eyre!("server-info: {e}"))?.into_inner();
    let info = serde_json::to_value(info)?;
    ensure!(info["oidc_sign_in"] == json!(true), "{info}");
    ensure!(info["reads_need_account"] == json!(true), "{info}");
    Ok(())
}

/// Checks every way in without the provider's agreement.
async fn outsiders_are_kept_out(browser: &Browser) -> Result<()> {
    for path in ["recipes", "search?q=eggs"] {
        let status = browser.get(&format!("/api/v1/{path}")).await?.status();
        ensure!(status.as_u16() == 401, "{path} answered {status}");
    }
    let app = browser.anonymous();
    let profile = browser.profile(COOK)?;
    let key_alone = types::RegisterRequest {
        profile: profile.clone(),
    };
    let answer = app.register(&key_alone).await.err();
    let status = answer.and_then(|e| e.status()).map(|s| s.as_u16());
    ensure!(
        status == Some(403),
        "registered with a key alone: {status:?}"
    );
    let made_up = types::OidcRegisterRequest {
        profile,
        code: "00".repeat(32),
        verifier: "00".repeat(32),
    };
    let answer = app.oidc_register(&made_up).await.err();
    let status = answer.and_then(|e| e.status()).map(|s| s.as_u16());
    ensure!(
        status == Some(403),
        "registered with a made-up code: {status:?}"
    );
    let turned_away = browser.log_in("mallory").await?.outcome;
    ensure!(
        turned_away == Err("denied".to_owned()),
        "a stranger logged in: {turned_away:?}"
    );
    Ok(())
}

/// Has the owner approve the agent's machine; the device's id.
async fn approve_the_device(browser: &Browser, agent: &Agent, session: &str) -> Result<String> {
    let status = agent.call("crisp_status", json!({})).await?;
    let pending = &status["pending_approval"];
    let field = |name: &str| {
        let value = pending[name].as_str().map(str::to_owned);
        value.ok_or_else(|| eyre!("no approval is pending: {status}"))
    };
    let (code, id) = (field("code")?, field("fingerprint")?);
    let refused = agent.refused("search_server", json!({})).await?;
    ensure!(refused.contains(&code), "{refused}");

    let app = browser.signed_in(session)?;
    let review = types::ReviewDeviceRequest { code: code.clone() };
    let shown = app.review_device(&review).await;
    let shown = shown.map_err(|e| eyre!("reviewing: {e}"))?.into_inner();
    ensure!(shown.id == id, "another device: {}", shown.id);
    app.approve_device(&types::ApproveDeviceRequest {
        code,
        id: id.clone(),
    })
    .await
    .map_err(|e| eyre!("approving: {e}"))?;

    let status = agent.call("crisp_status", json!({})).await?;
    ensure!(
        status["pending_approval"].is_null() && status["server_problem"].is_null(),
        "{status}"
    );
    Ok(id)
}

/// A recipe titled `title`.
fn draft(title: &str) -> Value {
    json!({
        "language": "en",
        "title": title,
        "yield": { "amount": "2", "unit_text": "eggs" },
        "ingredients": [{ "ref": 1, "name": "eggs", "quantity": "2" }],
        "steps": [{
            "text": "Lower the eggs into boiling water.",
            "ingredients": [{ "ref": 1 }],
            "timers": [{ "duration": "6 min 30 s", "label": "boil" }]
        }]
    })
}

/// The agent's search for the recipe: each hit's id and title.
async fn search(agent: &Agent) -> Result<Vec<(String, String)>> {
    let found = agent.call("search_server", json!({ "q": "eggs" })).await?;
    let hits = found["results"].as_array().ok_or_eyre("no results")?;
    let text = |hit: &Value, name: &str| hit[name].as_str().unwrap_or_default().to_owned();
    let hits = hits.iter();
    Ok(hits
        .map(|hit| (text(hit, "doc_id"), text(hit, "title")))
        .collect())
}

/// Publishes a recipe and a revision of it, reading each back as the agent
/// and as the web app.
async fn a_recipe_is_published_and_revised(
    browser: &Browser,
    agent: &Agent,
    session: &str,
) -> Result<()> {
    let app = browser.signed_in(session)?;
    let mut saved = json!({});
    for title in ["Soft-boiled eggs", "Jammy eggs"] {
        let mut input = json!({ "draft": draft(title) });
        if let Some(previous) = saved["doc_id"].as_str() {
            input["based_on"] = json!(previous);
            input["expected_revision"] = saved["revision"].clone();
        }
        let revised = agent.call("save_recipe", input).await?;
        let doc_id = revised["doc_id"].as_str().ok_or_eyre("no doc_id")?;
        ensure!(
            saved["doc_id"].is_null() || saved["doc_id"] == revised["doc_id"],
            "a revision became another recipe"
        );
        let doc = json!({ "doc_id": doc_id });
        let published = agent.call("publish_recipe", doc).await?;
        ensure!(published["revision"] == revised["revision"], "{published}");
        ensure!(published["stored_endorsed"] == json!(true), "{published}");

        let hits = search(agent).await?;
        let expected = (doc_id.to_owned(), title.to_owned());
        // Earlier revisions are listed too (#145), so this asks only for
        // the new one.
        ensure!(hits.contains(&expected), "{hits:?}");

        let bytes = app.get_latest(doc_id.to_owned()).await;
        let bytes = bytes.map_err(|e| eyre!("downloading: {e}"))?.into_inner();
        let report = verify(&bytes, &browser.platform_keys().await?, Timestamp(now()?));
        ensure!(report.trust == Trust::Endorsed, "{report:#?}");
        let path = format!("/api/v1/bundles/{doc_id}");
        let status = browser.get(&path).await?.status();
        ensure!(status.as_u16() == 401, "an outsider's download: {status}");
        saved = revised;
    }
    Ok(())
}

/// Seconds since the Unix epoch.
fn now() -> Result<u64> {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    Ok(elapsed.as_secs())
}
