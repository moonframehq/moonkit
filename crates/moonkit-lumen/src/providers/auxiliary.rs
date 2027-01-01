//! An auxiliary task only follows the exact grant reviewed in its profile.
//! Do not infer another destination from the main model or its fallbacks.
use {
    crate::protocol::{Auxiliary, AuxiliaryRole as Role},
    serde::{Deserialize, Serialize},
    uuid::Uuid,
};

use super::{
    error::{Error, Result},
    settings::Settings,
};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Pin {
    role: Role,
    profile: String,
    choice: String,
    instance: String,
    kind: String,
    endpoint: String,
    model: String,
    slot: Option<Uuid>,
}

impl Pin {
    fn available(&self) -> bool {
        self.kind != super::local::KIND || super::local::AVAILABLE
    }
}

impl Settings {
    fn pin(&self, profile: &str, role: Role, choice: &str) -> Result<Pin> {
        let mut found = self.accounts.iter().flat_map(|account| {
            account
                .provider
                .models
                .iter()
                .filter(|model| model.choice == choice)
                .map(move |model| (account, model))
        });
        let (account, model) = found.next().ok_or(Error::Auxiliary)?;
        let provider = &account.provider;
        if found.next().is_some()
            || Uuid::parse_str(choice).is_err()
            || !provider.ready
            || !provider.enabled
            || !model.enabled
            || !model.status.routable()
        {
            return Err(Error::Auxiliary);
        }
        Ok(Pin {
            role,
            profile: profile.into(),
            choice: choice.into(),
            instance: provider.id.clone(),
            kind: provider.kind.clone(),
            endpoint: provider.endpoint.clone(),
            model: model.id.clone(),
            slot: account.slot,
        })
    }

    pub(super) fn set_auxiliary(
        &mut self,
        profile: &str,
        role: Role,
        choice: Option<String>,
        consent: bool,
    ) -> Result<()> {
        if choice.is_some() && !consent {
            return Err(Error::Auxiliary);
        }
        let pin = choice.map(|c| self.pin(profile, role, &c)).transpose()?;
        if pin.as_ref().is_some_and(|p| !p.available()) {
            return Err(Error::Auxiliary);
        }
        self.pins.retain(|old| old.role != role);
        self.pins.extend(pin);
        Ok(())
    }

    pub(super) fn clear_stale_auxiliary(&mut self, profile: &str) {
        let mut pins = std::mem::take(&mut self.pins);
        pins.retain(|old| {
            self.pin(profile, old.role, &old.choice)
                .is_ok_and(|current| current == *old)
        });
        self.pins = pins;
    }

    pub(super) fn auxiliary(&self, profile: &str) -> Auxiliary {
        let mut public = Auxiliary::default();
        for pin in &self.pins {
            if pin.profile != profile || !pin.available() {
                continue;
            }
            let slot = match pin.role {
                Role::Compaction => &mut public.compaction,
                Role::Titles => &mut public.titles,
                Role::Vision => &mut public.vision,
            };
            *slot = Some(pin.choice.clone());
        }
        public
    }
}
