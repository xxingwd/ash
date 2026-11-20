use derive_more::{Display, From, Into};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! id {
    ($name:ident) => {
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Serialize,
            Deserialize,
            From,
            Into,
            Display,
            schemars::JsonSchema,
        )]
        #[schemars(inline)]
        pub struct $name(#[schemars(with = "String")] Uuid);
        #[allow(clippy::new_without_default)] // `Default` would mint a random id, not a zero value.
        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }
        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(value).map(Self)
            }
        }
    };
}
id!(SessionId);
id!(BranchId);
id!(MessageId);
id!(PartId);
id!(TurnId);
id!(ItemId);
id!(ProjectId);
id!(TerminalId);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, From, Into, Display)]
pub struct ToolCallId(String);
impl ToolCallId {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }
    pub fn from_provider(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl Default for ToolCallId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum Content {
    Text(String),
    Image {
        media_type: String,
        data: std::sync::Arc<[u8]>,
    },
}

impl Content {
    /// Validate image formats and payloads shared by inputs and tool results.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported image media types or empty image payloads.
    pub fn validate(&self) -> Result<(), crate::AshError> {
        if let Self::Image { media_type, data } = self {
            if !matches!(
                media_type.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return Err(crate::AshError::Config(
                    format!("unsupported image media type: {media_type}").into(),
                ));
            }
            if data.is_empty() {
                return Err(crate::AshError::Config("image must not be empty".into()));
            }
        }
        Ok(())
    }

    /// Owned content bytes and structure overhead, without JSON expansion.
    pub fn byte_len(&self) -> usize {
        let payload = match self {
            Self::Text(text) => text.len(),
            Self::Image { media_type, data } => media_type.len().saturating_add(data.len()),
        };
        std::mem::size_of::<Self>().saturating_add(payload)
    }

    #[must_use]
    pub fn display_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Image { media_type, .. } => format!("[image: {media_type}]"),
        }
    }
}
