use {super::*, crate::protocol::Draft, uuid::Uuid};

#[tokio::test]
async fn only_a_synced_replacement_can_retire_the_old_credential() -> anyhow::Result<()> {
    for fail_sync in [true, false] {
        let root = tempfile::tempdir()?;
        let host = Host {
            profile: "sheprd".into(),
            dir: root.path().join("sheprd"),
            store: Store::File,
        };
        let cancel = CancellationToken::new();
        let mut account = Account::draft(
            Draft {
                alias: "Fixture".into(),
                endpoint: "https://example.invalid/v1".into(),
                kind: "custom".into(),
                ..Draft::default()
            },
            None,
            false,
            true,
        )?;
        let id = account.provider.id.clone();
        account.slot = Some(Uuid::new_v4());
        let mut initial = Settings::default();
        initial.accounts.push(account.clone());
        let mut next = host
            .commit(initial, Some((id.clone(), "old".into())), &cancel)
            .await?;
        let slot = Some(Uuid::new_v4());
        next.account_mut(&id)?.slot = slot;
        let result = host.publish(
            &mut next,
            Some((id.clone(), "new".into())),
            &cancel,
            |dir, published| {
                assert_eq!(dir, host.dir);
                assert!(host.load().is_ok_and(|s| s.accounts[0].slot == slot));
                assert!(host.read_secret(&account).is_ok());
                if fail_sync {
                    return Err(io::Error::other("simulated directory sync failure"));
                }
                sync_settings(dir, published)
            },
        );
        let current = host.load()?;
        assert_eq!(current.account(&id)?.slot, slot);
        assert_eq!(
            host.read_secret(current.account(&id)?)?.expose_secret(),
            "new"
        );
        if fail_sync {
            assert!(matches!(result, Err(Error::Sync(_))));
            assert_eq!(host.read_secret(&account)?.expose_secret(), "old");
        } else {
            result?;
            assert!(matches!(host.read_secret(&account), Err(Error::NeedsKey)));
        }
    }
    Ok(())
}
