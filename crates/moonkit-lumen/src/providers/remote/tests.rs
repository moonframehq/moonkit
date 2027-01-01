use super::*;

#[test]
fn remote_requires_a_fresh_profile_bound_challenge_before_any_request() -> Result<()> {
    let nonce = Uuid::new_v4().to_string();
    let vars = |name: &str| match name {
        "SHEPRD_PROVIDER_REMOTE" => Some("1".into()),
        "SHEPRD_PROVIDER_REMOTE_PROFILE" => Some("simple".into()),
        "SHEPRD_PROVIDER_REMOTE_NONCE" => Some(OsString::from(&nonce)),
        _ => None,
    };
    let mut out = Vec::new();
    let remote = Session::handshake(vars, &mut out)?;
    let hello: serde_json::Value = serde_json::from_slice(&out)?;
    assert_eq!(
        hello,
        serde_json::json!({"version":VERSION,"capability":"manage-providers","profile":"simple","nonce":nonce})
    );
    assert!(out.ends_with(b"\n"));
    let import = Request::new("simple", Operation::Import {
        revision: 0,
        source: "codex-cli".into(),
        kind: "openai-codex".into(),
        audience: "unused".into(),
        alias: "test".into(),
        consent: true,
    });
    remote.authorize(&Request::new("simple", Operation::Snapshot))?;
    assert!(
        remote
            .authorize(&Request::new("sheprd", Operation::Snapshot))
            .is_err()
    );
    assert!(remote.authorize(&import).is_err());
    assert!(!remote.imports_allowed);
    out.clear();
    for bad in [None, Some("x".into()), Some(Uuid::nil().to_string().into())] {
        assert!(
            Session::handshake(
                |name| if name.ends_with("NONCE") {
                    bad.clone()
                } else {
                    vars(name)
                },
                &mut out
            )
            .is_err()
        );
    }
    let ssh = Session::handshake(
        |name| (name == "SSH_CONNECTION").then(|| "fixture".into()),
        &mut out,
    )?;
    assert!(ssh.authorize(&import).is_err());
    let local = Session::handshake(|_| None, &mut out)?;
    local.authorize(&import)?;
    assert!(out.is_empty());
    Ok(())
}
