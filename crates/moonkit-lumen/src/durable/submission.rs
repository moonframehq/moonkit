//! What a person or a program asked for, frozen before it is first sent.

use {
    super::{
        Content, ConversationId, InvalidDigest, Payload, ResetGeneration, SubmissionId,
        content::Sha,
    },
    serde::{Deserialize, Serialize},
    sha2::{Digest, Sha256},
    std::{fmt, str::FromStr},
};

/// Where a request goes: provider, endpoint and account, as the host names
/// them. Never credentials.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Destination(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SubmissionKind {
    /// Started by a schedule or another program.
    Automation,
    /// A command such as compaction.
    Command,
    Prompt,
}

impl SubmissionKind {
    /// Part of every saved fingerprint: never change one.
    fn tag(self) -> &'static [u8] {
        match self {
            Self::Automation => b"automation",
            Self::Command => b"command",
            Self::Prompt => b"prompt",
        }
    }
}

/// An attachment of a submission. Its bytes live in an immutable snapshot
/// found by `content`, never at a path that could change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    pub content: Content,
}

/// Identifies what was submitted, to tell a retry from a changed payload
/// under a reused id.
///
/// The version says how it was computed. A new way needs a new variant, and
/// the old one stays so saved receipts can still be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
#[non_exhaustive]
pub enum Fingerprint {
    V1([u8; 32]),
}

/// Every field goes in after its length, so moving bytes from one to the
/// next changes the digest.
struct Fields(Sha256);

impl Fields {
    fn add(&mut self, field: &[u8]) {
        self.number(field.len() as u64);
        self.0.update(field);
    }

    fn number(&mut self, number: u64) {
        self.0.update(number.to_le_bytes());
    }
}

impl Fingerprint {
    fn v1(body: &Body) -> Self {
        let mut fields = Fields(Sha256::new());
        fields.add(b"moonkit-lumen submission v1");
        fields.add(body.kind.tag());
        fields.add(body.destination.0.as_bytes());
        fields.number(u64::from(body.input.version));
        fields.add(&body.input.bytes);
        fields.number(body.attachments.len() as u64);
        for attachment in &body.attachments {
            fields.add(attachment.name.as_bytes());
            fields.add(attachment.media_type.as_bytes());
            fields.number(attachment.content.len());
            fields.add(&attachment.content.sha256());
        }
        Self::V1(fields.0.finalize().into())
    }

    /// Whether `body` has this fingerprint, computed the way it was.
    fn matches(self, body: &Body) -> bool {
        match self {
            Self::V1(_) => self == Self::v1(body),
        }
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V1(digest) => write!(f, "v1:{}", Sha(*digest)),
        }
    }
}

impl FromStr for Fingerprint {
    type Err = InvalidDigest;

    fn from_str(text: &str) -> Result<Self, InvalidDigest> {
        let digest = text.strip_prefix("v1:").ok_or(InvalidDigest::Version)?;
        Ok(Self::V1(digest.parse::<Sha>()?.0))
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = InvalidDigest;

    fn try_from(text: String) -> Result<Self, InvalidDigest> {
        text.parse()
    }
}

impl From<Fingerprint> for String {
    fn from(fingerprint: Fingerprint) -> Self {
        fingerprint.to_string()
    }
}

/// What a submission asks for, apart from its identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    pub kind: SubmissionKind,
    pub destination: Destination,
    /// The input in its canonical encoding: the same input must always give
    /// the same bytes.
    pub input: Payload,
    pub attachments: Vec<Attachment>,
}

/// A frozen submission. It cannot be changed, and one whose body does not
/// match its fingerprint cannot be built or read back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Frozen", try_from = "Frozen")]
pub struct Submission(Frozen);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frozen {
    id: SubmissionId,
    conversation: ConversationId,
    reset: ResetGeneration,
    fingerprint: Fingerprint,
    body: Body,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Submission {0} does not match its fingerprint")]
pub struct Altered(pub SubmissionId);

impl Submission {
    /// Freezes `body` under `id`. `reset` is the session's reset generation
    /// at this moment; a retry sends the saved submission, not a new one.
    #[must_use]
    pub fn freeze(
        id: SubmissionId,
        conversation: ConversationId,
        reset: ResetGeneration,
        body: Body,
    ) -> Self {
        Self(Frozen {
            id,
            conversation,
            reset,
            fingerprint: Fingerprint::v1(&body),
            body,
        })
    }

    #[must_use]
    pub fn id(&self) -> &SubmissionId {
        &self.0.id
    }

    #[must_use]
    pub fn conversation(&self) -> &ConversationId {
        &self.0.conversation
    }

    #[must_use]
    pub fn reset(&self) -> ResetGeneration {
        self.0.reset
    }

    #[must_use]
    pub fn fingerprint(&self) -> Fingerprint {
        self.0.fingerprint
    }

    /// The attachment bytes it needs stored.
    pub fn contents(&self) -> impl Iterator<Item = Content> {
        self.0.body.attachments.iter().map(|a| a.content)
    }

    #[must_use]
    pub fn body(&self) -> &Body {
        &self.0.body
    }
}

impl TryFrom<Frozen> for Submission {
    type Error = Altered;

    fn try_from(frozen: Frozen) -> Result<Self, Altered> {
        if !frozen.fingerprint.matches(&frozen.body) {
            return Err(Altered(frozen.id));
        }
        Ok(Self(frozen))
    }
}

impl From<Submission> for Frozen {
    fn from(submission: Submission) -> Self {
        submission.0
    }
}
