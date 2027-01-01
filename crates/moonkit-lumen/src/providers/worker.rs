//! Read-only policy checks. A hit saves decoding and routing validation,
//! never the open, permission check or bounded read. A timestamp or revision
//! alone cannot detect an external edit to the same file.

use {
    crate::protocol::ModelStatus,
    moonkit_provider_setup::OAuthClient,
    moonkit_providers::Transport,
    std::{
        cell::RefCell,
        path::PathBuf,
        sync::{Arc, Mutex},
    },
    uuid::Uuid,
};

use super::{
    error::Result,
    settings::{Account, Settings},
    store::Host,
};

struct Parsed {
    dir: PathBuf,
    profile: String,
    bytes: Vec<u8>,
    settings: Arc<Settings>,
}

impl Host {
    pub(super) fn current(&self) -> Result<Arc<Settings>> {
        // One bounded settings document shared by blocking threads. This is
        // the non-secret policy file. Credentials live in separate slots.
        static LAST: Mutex<Option<Parsed>> = Mutex::new(None);
        let Some(bytes) = self.read_settings()? else {
            return Ok(Arc::default());
        };
        if let Some(parsed) = LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && parsed.bytes == bytes
            && parsed.profile == self.profile
            && parsed.dir == self.dir
        {
            return Ok(Arc::clone(&parsed.settings));
        }
        let mut state = self.decode(&bytes)?;
        // A limited model can expire or depend on a legacy backoff file,
        // even when settings.json is byte-for-byte unchanged.
        if state.accounts.iter().any(|a| {
            a.provider
                .models
                .iter()
                .any(|m| m.status == ModelStatus::Limited)
        }) {
            state.restore_legacy_limits(self);
            state.expire_limits(super::limits::now_ms());
            return Ok(Arc::new(state));
        }
        let settings = Arc::new(state);
        *LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Parsed {
            dir: self.dir.clone(),
            profile: self.profile.clone(),
            bytes,
            settings: Arc::clone(&settings),
        });
        Ok(settings)
    }
}

// The pool can retain private tool definitions. Its lifetime is exactly
// one serve future. Management requests and unrelated workers start empty.
tokio::task_local! {
    static CONNECTION: RefCell<Option<Arc<Connection>>>;
}

pub(super) struct Connection {
    dir: PathBuf,
    profile: String,
    revision: u64,
    instance: String,
    slot: Option<Uuid>,
    pub client: Option<OAuthClient>,
    kind: String,
    endpoint: String,
    pub transport: Transport,
}

pub(crate) async fn with_session<T>(work: impl Future<Output = T>) -> T {
    CONNECTION.scope(RefCell::default(), work).await
}

pub(super) fn invalidate(host: &Host, revision: u64) {
    let _ = CONNECTION.try_with(|cell| {
        let mut last = cell.borrow_mut();
        if last.as_ref().is_some_and(|pool| {
            pool.dir != host.dir || pool.profile != host.profile || pool.revision != revision
        }) {
            *last = None;
        }
    });
}

pub(super) fn connection(host: &Host, account: &Account, revision: u64) -> Result<Arc<Connection>> {
    invalidate(host, revision);
    let p = &account.provider;
    if let Ok(Some(pool)) = CONNECTION.try_with(|cell| cell.borrow().clone())
        && pool.instance == p.id
        && pool.slot == account.slot
        && pool.client.is_some() == account.oauth
        && pool.kind == p.kind
        && pool.endpoint == p.endpoint
    {
        return Ok(pool);
    }
    // The OAuth client contains the public registration and issuer HTTP
    // client only. Tokens must still be read and validated for every use.
    let pool = Arc::new(Connection {
        dir: host.dir.clone(),
        profile: host.profile.clone(),
        revision,
        instance: p.id.clone(),
        slot: account.slot,
        client: account.oauth.then(|| account.client()).transpose()?,
        kind: p.kind.clone(),
        endpoint: p.endpoint.clone(),
        transport: Transport::default(),
    });
    let _ = CONNECTION.try_with(|cell| cell.replace(Some(Arc::clone(&pool))));
    Ok(pool)
}
