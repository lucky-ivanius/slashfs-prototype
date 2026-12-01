use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use slashfs_client::agents::AgentToken;
use slashfs_client::sign_in::{NeedsAccount, NoSecretStore, SignedIn};
use slashfs_client::testing::MemorySecrets;
use slashfs_client::{SecretKind, SecretStore};

fn agent_token(api_key: &str) -> AgentToken {
    let mut bytes = vec![7u8; 32];
    bytes.extend_from_slice(api_key.as_bytes());
    AgentToken::parse(&format!("sfagent1_{}", URL_SAFE_NO_PAD.encode(bytes))).unwrap()
}

fn signed_in_account() -> Arc<MemorySecrets> {
    let secrets = Arc::new(MemorySecrets::default());
    secrets
        .save(SecretKind::Session, "account", b"a session")
        .unwrap();
    secrets
}

#[test]
fn an_agent_token_wins_over_the_account_in_the_secret_store() {
    let token = agent_token("ak_sandbox");

    let signed_in = SignedIn::resolve(Some(token.clone()), Some(signed_in_account())).unwrap();

    let SignedIn::Agent(agent) = &signed_in else {
        panic!("signed in as {signed_in:?}");
    };
    assert_eq!(agent.api_key(), "ak_sandbox");
    assert_eq!(agent.public_key(), token.public_key());
    assert_eq!(format!("{:?}", signed_in.access()), "Agent");
}

#[test]
fn without_an_agent_token_the_account_in_the_secret_store_signs_in() {
    let signed_in = SignedIn::resolve(None, Some(signed_in_account())).unwrap();

    assert_eq!(format!("{:?}", signed_in.access()), "Write");
    let secrets = signed_in.into_account().unwrap();
    assert_eq!(
        secrets.load(SecretKind::Session, "account").unwrap(),
        Some(b"a session".to_vec())
    );
}

#[test]
fn what_needs_an_account_is_refused_while_an_agent_token_is_set() {
    let signed_in =
        SignedIn::resolve(Some(agent_token("ak_sandbox")), Some(signed_in_account())).unwrap();

    let Err(refused) = signed_in.into_account() else {
        panic!("an Agent got the account's secret store");
    };
    let err = anyhow::Error::from(refused);

    assert!(err.downcast_ref::<NeedsAccount>().is_some(), "{err:#}");
}

#[test]
fn an_agent_needs_no_secret_store() {
    let signed_in = SignedIn::resolve(Some(agent_token("ak_sandbox")), None).unwrap();

    assert!(matches!(signed_in, SignedIn::Agent(_)), "{signed_in:?}");
}

#[test]
fn with_no_agent_token_and_no_secret_store_nobody_signs_in() {
    let err = anyhow::Error::from(SignedIn::resolve(None, None).unwrap_err());

    assert!(err.downcast_ref::<NoSecretStore>().is_some(), "{err:#}");
}
