use crate::oauth::device::*;

#[test]
fn built_in_device_pages_match_local_and_remote_settings_clients() -> Result<()> {
    let github = OAuthClient::new("github-copilot", None)?;
    let kimi = OAuthClient::new("kimi-code", Some("fixture"))?;
    let mut code = DeviceCode {
        device_code: Secret::new("private-grant".into()),
        user_code: "TEST-1234".into(),
        verification_uri: "https://github.com/login/device".into(),
        verification_uri_complete: None,
        interval: None,
        expires_in: None,
    };
    assert_eq!(verification_url(&github, &code)?, code.verification_uri);
    assert!(verification_url(&kimi, &code).is_err());
    for bad in [
        "https://github.com/login/device?user_code=private%2Dgrant",
        "https://github.com/login/device#private-grant",
        "https://github.com/logout",
        "https://github.com:9443/login/device",
        "https://github.com.untrusted.invalid/login/device",
        "https://user@github.com/login/device",
    ] {
        code.verification_uri = bad.into();
        assert!(verification_url(&github, &code).is_err());
    }
    for host in ["kimi.com", "www.kimi.com", "auth.kimi.com"] {
        code.verification_uri = format!("https://{host}/device");
        assert_eq!(
            verification_url(&kimi, &code)?,
            format!("https://{host}/device?user_code=TEST-1234")
        );
    }
    code.verification_uri_complete = Some("https://untrusted.invalid/start".into());
    assert!(verification_url(&kimi, &code).is_err());
    code.verification_uri_complete = None;
    for bad in ["private-grant", "code\nnext"] {
        code.user_code = bad.into();
        assert!(verification_url(&kimi, &code).is_err());
    }
    Ok(())
}
