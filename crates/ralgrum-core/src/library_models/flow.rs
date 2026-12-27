use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FlowMode {
    #[default]
    Default,
    Discovery,
}

impl FlowMode {
    pub const fn api_value(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Discovery => "discovery",
        }
    }
}

/// An opaque tuner value returned by Deezer and supplied to the next Flow call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlowTuner(String);

impl FlowTuner {
    pub fn initial(mode: FlowMode) -> Self {
        Self(mode.api_value().into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_response(value: Option<&Value>, fallback: Self) -> Self {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| Self(value.to_owned()))
            .unwrap_or(fallback)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DeezerFeedbackKind {
    Song,
    Artist,
}

impl DeezerFeedbackKind {
    pub const fn api_value(self) -> &'static str {
        match self {
            Self::Song => "song",
            Self::Artist => "artist",
        }
    }
}
