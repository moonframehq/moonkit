use {super::*, crate::protocol::Draft};

fn copilot(origin: &str, client: Option<&str>) -> Result<OAuthTokens> {
    let defaults = OAuthClient::defaults("github-copilot")?;
    let secret = serde_json::json!({
        "provider":"github-copilot","token_url":defaults.token_url,"client_id":client.unwrap_or(&defaults.client_id),
        "access_token":"synthetic-access","refresh_token":"synthetic-refresh","api_base_url":origin,
    });
    Ok(OAuthTokens::decode_secret(&secret.to_string())?)
}

#[tokio::test]
async fn copilot_enterprise_origin_must_come_from_a_matching_registration() -> Result<()> {
    let enterprise = "https://api.enterprise.githubcopilot.com";
    let individual = "https://api.individual.githubcopilot.com";
    let draft = |origin: &str| Draft {
        alias: "Copilot".into(),
        kind: "github-copilot".into(),
        endpoint: origin.into(),
        ..Default::default()
    };
    assert!(Account::draft(draft(enterprise), None, true, false).is_err());
    assert!(copilot("https://api.githubcopilot.com.evil.invalid", None).is_err());
    let mut account = Account::draft(draft(individual), None, true, false)?;
    let wrong = copilot(enterprise, Some("wrong-registration"))?;
    assert!(account.bind_grant(&wrong).is_err());
    assert_eq!(account.provider.endpoint, individual);
    let grant = copilot(enterprise, None)?;
    let key = SecretString::from(grant.encode_secret()?);
    assert!(account.connect(Some(&key)).is_err());
    account.bind_grant(&grant)?;
    assert_eq!(account.provider.endpoint, enterprise);
    account.slot = Some(uuid::Uuid::new_v4());
    let kept = Account::draft(draft(enterprise), Some(&account), false, false)?;
    let _ = kept.connect(Some(&key))?;
    let changed = SecretString::from(copilot(individual, None)?.encode_secret()?);
    assert!(matches!(kept.connect(Some(&changed)), Err(Error::NeedsKey)));
    assert!(
        Account::draft(
            draft("https://other.githubcopilot.com"),
            Some(&account),
            true,
            false
        )
        .is_err()
    );
    Ok(())
}
