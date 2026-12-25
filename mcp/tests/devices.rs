//! `crisp-mcp` on a server that signs in through an OpenID Connect provider,
//! or keeps its recipes to accounts, over the real router as in
//! `tests/server.rs`.

#[path = "../../server/tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::sync::Arc;

use common::{Fault, MockStorage, now, platform, signed_profile, test_config};
use crisp_core::model::primitives::Timestamp;
use crisp_core::sign::SecretKeySet;
use crisp_mcp::api::{self, types};
use crisp_mcp::clock::FixedClock;
use crisp_mcp::config::{DeviceConfig, ServerConfig};
use crisp_mcp::device::Device;
use crisp_mcp::gateway::{HttpGateway, PendingApproval, SearchQuery};
use crisp_mcp::library::MemoryLibrary;
use crisp_mcp::signer::Signer;
use crisp_mcp::tools::Authoring;
use crisp_server::config::{Config, ReadAccess};
use crisp_server::state::App;
use crisp_server::storage::{
    LinkedSubject, Moderation as _, NewSuspension, Storage, session_digest,
};
use kynos::server::Server;

const ISSUER: &str = "https://id.example";
/// The owner's web session.
const OWNER: &str = "owner-session";

/// Serves the real router of `config` over `storage`; returns its base URL.
async fn serve(config: Config, storage: &Arc<MockStorage>) -> String {
    let storage: Arc<dyn Storage> = Arc::clone(storage) as _;
    let service = crisp_server::router(&config.http)
        .build(App::new(storage, Arc::new(platform()), Arc::new(config)))
        .expect("router builds");
    let bound = Server::new(service).bind("127.0.0.1:0").prepare().await;
    let bound = bound.expect("an ephemeral port binds");
    let address = bound.local_addrs()[0];
    tokio::spawn(bound.serve());
    format!("http://{address}")
}

/// A configuration whose reads need an account.
fn private() -> Config {
    Config {
        read_access: ReadAccess::Accounts,
        ..test_config()
    }
}

/// [`private`], signing in through a provider.
fn with_provider() -> Config {
    let oidc = Config::from_lookup(|name| {
        let value = match name {
            "CRISP_DATABASE_URL" => "postgres://unused",
            "CRISP_PLATFORM_SEED" => &"07".repeat(32),
            "CRISP_OIDC_ISSUER" => ISSUER,
            "CRISP_OIDC_CLIENT_ID" => "crisp",
            "CRISP_OIDC_CLIENT_SECRET" => "secret",
            "CRISP_OIDC_REDIRECT_URL" => "https://crisp.example/api/v1/auth/oidc/callback",
            _ => return None,
        };
        Some(value.to_owned())
    });
    Config {
        oidc: oidc.expect("a configuration").oidc,
        ..private()
    }
}

fn cook() -> SecretKeySet {
    SecretKeySet::from_seed(&[21u8; 32])
}

/// Registers the cook, as the web app would.
async fn register(url: &str) {
    let profile = signed_profile(&cook(), "cook", "Cook");
    let client = api::Client::new(url).expect("client");
    let registered = client.register(&types::RegisterRequest { profile }).await;
    registered.expect("registers");
}

/// A server with a provider, where the cook has signed in on the web.
async fn provider_server() -> (Arc<MockStorage>, String) {
    let storage = Arc::new(MockStorage::default());
    // The account predates the provider.
    register(&serve(test_config(), &storage).await).await;
    let usr_id = cook().user_id().expect("uid").0;
    storage.put_session(OWNER, &usr_id, now() + 600);
    let subject = LinkedSubject {
        issuer: ISSUER.to_owned(),
        sub: "cook".to_owned(),
        sid: None,
    };
    {
        let oidc = &mut storage.inner.lock().expect("storage").oidc;
        oidc.identities.push((usr_id, subject.clone(), now()));
        oidc.sessions.push((session_digest(OWNER), subject));
    }
    let url = serve(with_provider(), &storage).await;
    (storage, url)
}

/// The tools of a machine whose device key is in `dir`.
fn tools(url: &str, dir: &Path) -> Authoring {
    let signer = Arc::new(Signer::from_secret(cook()));
    let server = ServerConfig {
        url: url.to_owned(),
        username: "cook".into(),
    };
    let device = Device::new(DeviceConfig {
        key_file: Some(dir.join("device.key")),
        name: "crisp-mcp on laptop".into(),
    });
    let gateway = HttpGateway::new(server, Arc::clone(&signer)).expect("gateway");
    Authoring::new(
        Arc::new(MemoryLibrary::default()),
        Arc::new(gateway.with_device(device)),
        signer,
        Some("Cook".into()),
        Arc::new(FixedClock(Timestamp(now().unsigned_abs()))),
    )
}

/// The web app, signed in as the owner.
fn web_app(url: &str) -> api::Client {
    let credential = api::Credential::Bearer(secrecy::SecretString::from(OWNER.to_owned()));
    let client = api::Client::new(url).expect("client");
    client.with_credential("sessionToken", credential)
}

/// Approves what `pending` shows, as its owner does.
async fn approve(url: &str, pending: &PendingApproval) {
    let app = web_app(url);
    let code = pending.code.clone();
    let review = types::ReviewDeviceRequest { code: code.clone() };
    let shown = app.review_device(&review).await;
    let shown = shown.expect("a waiting device").into_inner();
    assert_eq!(shown.name, pending.device_name);
    assert_eq!(shown.id, pending.fingerprint);
    let request = types::ApproveDeviceRequest { code, id: shown.id };
    app.approve_device(&request).await.expect("approves");
}

async fn search(tools: &Authoring) -> Result<usize, String> {
    let found = tools.gateway.search(SearchQuery::default()).await;
    found.map(|hits| hits.len()).map_err(|e| e.0)
}

/// How many sessions the server holds.
fn sessions(storage: &MockStorage) -> usize {
    storage.inner.lock().expect("storage").sessions.len()
}

#[tokio::test]
async fn a_device_reports_its_code_and_works_once_approved() {
    let (storage, url) = provider_server().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = tools(&url, dir.path());

    let status = tools.status().await;
    assert_eq!(status.server_problem, None);
    let pending = status.pending_approval.expect("a pending approval");
    assert_eq!(pending.device_name, "crisp-mcp on laptop");
    assert!(pending.expires_at > now());
    // Every use of the server explains the same.
    let refused = search(&tools).await.expect_err("not approved");
    for part in [&pending.code, &pending.fingerprint, "Settings"] {
        assert!(refused.contains(part), "{refused}");
    }
    let refused = tools.gateway.publish(vec![1]).await.expect_err("nor this");
    assert!(refused.0.contains(&pending.code), "{refused}");
    assert_eq!(sessions(&storage), 1, "only the owner's");

    approve(&url, &pending).await;
    let status = tools.status().await;
    assert_eq!(
        (status.pending_approval, status.server_problem),
        (None, None)
    );
    assert_eq!(search(&tools).await, Ok(0));
    let draft = serde_json::from_value(serde_json::json!({
        "language": "en", "title": "Toast",
        "yield": { "amount": "1", "unit_text": "slice" },
        "ingredients": [{ "ref": 1, "name": "bread", "quantity": "1 slice" }],
        "steps": [{ "text": "Toast the bread." }],
    }));
    let saved = tools.save(&draft.expect("draft"), None, None).await;
    let doc_id = saved.expect("saves").doc_id;
    tools.publish(&doc_id).await.expect("publishes");
    let downloaded = tools.gateway.download(&doc_id).await;
    assert!(downloaded.expect("downloads").is_some());
    assert_eq!(search(&tools).await, Ok(1));
    assert_eq!(sessions(&storage), 2, "one sign-in served them all");
}

#[tokio::test]
async fn an_ended_session_renews_by_itself_until_the_device_is_removed() {
    let (storage, url) = provider_server().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = tools(&url, dir.path());
    let pending = tools.status().await.pending_approval.expect("pending");
    approve(&url, &pending).await;
    assert_eq!(search(&tools).await, Ok(0));

    let owner = session_digest(OWNER);
    let expire = |session: &mut crisp_server::db::session::Model| {
        if session.token != owner {
            session.expires_at = now() - 1;
        }
    };
    (storage.inner.lock().expect("storage").sessions)
        .iter_mut()
        .for_each(expire);
    assert_eq!(search(&tools).await, Ok(0));
    assert_eq!(sessions(&storage), 3, "one fresh sign-in");

    let app = web_app(&url);
    let removed = app.remove_device(pending.fingerprint.clone()).await;
    removed.expect("removes");
    let refused = search(&tools).await.expect_err("a stranger again");
    assert!(refused.contains("waiting for approval"), "{refused}");
    assert!(!refused.contains(&pending.code), "{refused}");
}

#[tokio::test]
async fn a_lapsed_approval_asks_its_owner_to_sign_in() {
    let (storage, url) = provider_server().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = tools(&url, dir.path());
    approve(
        &url,
        &tools.status().await.pending_approval.expect("pending"),
    )
    .await;
    storage.inner.lock().expect("storage").oidc.identities[0].2 = 0;
    let refused = search(&tools).await.expect_err("lapsed");
    assert!(refused.contains("renews the approval"), "{refused}");
    let status = tools.status().await;
    assert_eq!(status.pending_approval, None);
    assert_eq!(status.server_problem, Some(refused));
}

#[tokio::test]
async fn the_status_notices_a_session_the_server_ended() {
    let (storage, url) = provider_server().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = tools(&url, dir.path());
    let first = tools.status().await.pending_approval.expect("pending");
    approve(&url, &first).await;
    let good = tools.status().await;
    assert_eq!((good.pending_approval, good.server_problem), (None, None));
    assert_eq!(sessions(&storage), 2, "signed in");
    tools.status().await;
    assert_eq!(sessions(&storage), 2, "a session that works is kept");

    // Only a refusal ends the session at hand.
    storage.inject("sessions_for", Fault::Db);
    let problem = tools.status().await.server_problem.expect("a failure");
    assert!(problem.starts_with("checking the session: "), "{problem}");
    storage.heal();
    assert_eq!(tools.status().await.server_problem, None);
    assert_eq!(sessions(&storage), 2);

    // The approval lapses, then counts again.
    let signed_in = |at| storage.inner.lock().expect("storage").oidc.identities[0].2 = at;
    signed_in(0);
    let problem = tools.status().await.server_problem.expect("lapsed");
    assert!(problem.contains("renews the approval"), "{problem}");
    signed_in(now());
    assert_eq!(tools.status().await.server_problem, None);

    // The device is removed: the status has the new code at once.
    let removed = web_app(&url).remove_device(first.fingerprint).await;
    removed.expect("removes");
    let status = tools.status().await;
    assert_eq!(status.server_problem, None);
    let second = status.pending_approval.expect("a stranger again");
    assert_ne!(second.code, first.code);
    approve(&url, &second).await;
    assert_eq!(tools.status().await.pending_approval, None);

    // The account is suspended.
    let suspension = NewSuspension {
        usr_id: cook().user_id().expect("uid").0,
        reason: "spam".into(),
        actor: "usr1admin".into(),
        at: now(),
        take_down_all: false,
    };
    storage.suspend(suspension).await.expect("suspends");
    let problem = tools.status().await.server_problem.expect("suspended");
    assert!(problem.contains("suspended"), "{problem}");
}

#[tokio::test]
async fn a_private_server_without_a_provider_takes_the_key_alone() {
    let storage = Arc::new(MockStorage::default());
    let url = serve(private(), &storage).await;
    register(&url).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let tools = tools(&url, dir.path());
    let status = tools.status().await;
    assert_eq!(
        (status.pending_approval, status.server_problem),
        (None, None)
    );
    assert_eq!(sessions(&storage), 0, "the status only asks how to sign in");
    assert_eq!(search(&tools).await, Ok(0));
    let absent = format!("rcp1{}", "q".repeat(59));
    let missing = tools.gateway.download(&absent).await;
    assert_eq!(missing.expect("signed in"), None);
    assert_eq!(sessions(&storage), 1);
    assert!(!dir.path().join("device.key").exists(), "no device needed");
}

#[tokio::test]
async fn a_public_server_is_read_without_signing_in() {
    let storage = Arc::new(MockStorage::default());
    let url = serve(test_config(), &storage).await;
    let dir = tempfile::tempdir().expect("tempdir");
    // Not even registered.
    assert_eq!(search(&tools(&url, dir.path())).await, Ok(0));
    assert_eq!(sessions(&storage), 0);
}

#[tokio::test]
async fn the_status_reports_a_server_that_cannot_be_used() {
    let dir = tempfile::tempdir().expect("tempdir");
    let free = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let url = format!("http://{}", free.local_addr().expect("address"));
    drop(free);
    let status = tools(&url, dir.path()).status().await;
    let problem = status.server_problem.expect("unreachable");
    assert!(problem.starts_with("reading how to sign in: "), "{problem}");

    // A device key others can read is refused, naming the file.
    let (_, url) = provider_server().await;
    std::fs::write(dir.path().join("device.key"), "not a key").expect("write");
    let status = tools(&url, dir.path()).status().await;
    let problem = status.server_problem.expect("no usable key");
    assert!(problem.contains("CRISP_DEVICE_KEY_FILE"), "{problem}");
}
