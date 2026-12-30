//! Whole sign-ins against a provider in this process.

mod provider;

use contract_auth::{AuthError, CredentialRecord, HostId};
use provider::{Fields, Provider, field};
use serde_json::{Value, json};
use siwc::{Siwc, now};

async fn sign_in(
    provider: &Provider,
    siwc: &Siwc,
    fields: &[(&'static str, &'static str)],
) -> (Result<CredentialRecord, AuthError>, Fields) {
    let mut sent = Vec::new();
    let open = |url: &str| sent = provider.browser(url, fields);
    let result = siwc.sign_in(HostId("the-host".into()), open).await;
    (result, sent)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_id_is_used_again() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    let fields = [("code", "the-code"), ("client_id", "issued")];
    let (result, sent) = sign_in(&provider, &siwc, &fields).await;
    let record = result.unwrap();
    assert_eq!(record.client_id, "issued");
    assert_eq!(record.subject, "user");
    assert_eq!(record.host_id.0, "the-host");
    assert_eq!(record.tokens.refresh_at, Some(5));
    assert!(record.tokens.expires_at > now() + 3000);
    let get = |name| field(&sent, name);
    assert_eq!(get("client_id").unwrap(), "dynamic_agent_client");
    assert_eq!(get("agent_name_hint").unwrap(), "mh");
    assert_eq!(get("ext_agent_host_id").unwrap(), "the-host");
    assert_eq!(get("resource").unwrap(), "https://api.openai.com/v1");

    // The exchange of the code has the same address, and no host id.
    let (_, form) = provider.posts.lock().unwrap().remove(0);
    assert_eq!(field(&form, "redirect_uri"), get("redirect_uri"));
    assert_eq!(field(&form, "client_id").unwrap(), "issued");
    assert_eq!(field(&form, "ext_agent_host_id"), None);

    // The next sign-in names the client. The answer can leave it out.
    let again = provider.siwc(dir.path());
    let (result, sent) = sign_in(&provider, &again, &[("code", "c")]).await;
    assert_eq!(result.unwrap().client_id, "issued");
    assert_eq!(field(&sent, "client_id").unwrap(), "issued");
    assert_eq!(field(&sent, "agent_name_hint"), None);
    // But it cannot name another one.
    let other = [("code", "c"), ("client_id", "other")];
    let (result, _) = sign_in(&provider, &again, &other).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("another client id"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_ins_that_fail() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    for (fields, why) in [
        (vec![("error", "access_denied")], "cancelled"),
        (vec![("code", "c")], "no client id"),
        (
            vec![("code", "c"), ("client_id", "dynamic_agent_client")],
            "no client id",
        ),
        (vec![("client_id", "x")], "no code"),
        (
            vec![("code", "c"), ("client_id", "x"), ("iss", "https://evil")],
            "another issuer",
        ),
    ] {
        let error = sign_in(&provider, &siwc, &fields).await.0.unwrap_err();
        assert!(error.to_string().contains(why), "{why}: {error}");
    }
    assert!(provider.posts.lock().unwrap().is_empty());
    assert!(!dir.path().join("client-id").exists());

    // Without the plan the session is of no use, so it is revoked.
    *provider.scope.lock().unwrap() = "openid";
    let fields = [("code", "c"), ("client_id", "x")];
    let error = sign_in(&provider, &siwc, &fields).await.0.unwrap_err();
    assert!(error.to_string().contains("did not allow"), "{error}");
    let (path, form) = provider.posts.lock().unwrap().pop().unwrap();
    assert_eq!(path, "POST /revoke");
    assert_eq!(field(&form, "token").unwrap(), "the-refresh-token");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refresh() {
    let provider = Provider::start().await;
    let dir = tempfile::tempdir().unwrap();
    let siwc = provider.siwc(dir.path());
    let fields = [("code", "c"), ("client_id", "x")];
    let record = sign_in(&provider, &siwc, &fields).await.0.unwrap();
    provider.posts.lock().unwrap().clear();
    let says = |status, body| *provider.says.lock().unwrap() = Some((status, body));

    // What the answer leaves out stays.
    says(
        200,
        json!({"access_token": "a2", "refresh_token": "r2", "expires_in": 10}),
    );
    let tokens = siwc.refresh(&record).await.unwrap();
    assert_eq!(tokens.access.expose(), "a2");
    assert_eq!(tokens.refresh.expose(), "r2");
    assert_eq!(tokens.id, record.tokens.id);
    assert_eq!(tokens.scopes, record.tokens.scopes);
    assert_eq!(tokens.refresh_at, None);
    let (_, form) = provider.posts.lock().unwrap().remove(0);
    for (name, value) in [
        ("grant_type", "refresh_token"),
        ("refresh_token", "the-refresh-token"),
        ("client_id", "x"),
        ("resource", "https://api.openai.com/v1"),
    ] {
        assert_eq!(field(&form, name).as_deref(), Some(value));
    }

    says(400, json!({"error": "invalid_grant"}));
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::SignInAgain(_)), "{error}");
    says(401, json!({"error": {"code": "refresh_token_reused"}}));
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::SignInAgain(_)), "{error}");
    says(503, Value::Null);
    let error = siwc.refresh(&record).await.unwrap_err();
    assert!(matches!(error, AuthError::Temporary(_)), "{error}");
}
