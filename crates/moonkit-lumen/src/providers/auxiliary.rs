//! An auxiliary task only follows the exact grant reviewed in its profile.
//! Do not infer another destination from the main model or its fallbacks.
use {
    crate::protocol::Auxiliary,
    serde::{Deserialize, Serialize},
    uuid::Uuid,
};

use super::{
    error::{Error, Result},
    settings::Settings,
};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Compaction,
    Titles,
    Vision,
}

impl Role {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "compaction" => Ok(Self::Compaction),
            "titles" => Ok(Self::Titles),
            "vision" => Ok(Self::Vision),
            _ => Err(Error::Auxiliary),
        }
    }
}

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
            || !matches!(model.status.as_str(), "untested" | "supported")
            || (account.local.is_some() && !super::local::AVAILABLE)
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
        role: &str,
        choice: Option<String>,
        consent: bool,
    ) -> Result<()> {
        let role = Role::parse(role)?;
        if choice.is_some() && !consent {
            return Err(Error::Auxiliary);
        }
        let pin = choice.map(|c| self.pin(profile, role, &c)).transpose()?;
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
            if pin.profile != profile {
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
