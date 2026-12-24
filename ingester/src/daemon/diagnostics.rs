//! Only fixed categories and numeric status codes cross the monitoring boundary.
use crate::{acquire, fetch};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "code")]
pub(super) enum Failure {
    Http { status: u16 },
    Transport,
    Timeout,
    UnexpectedNotModified,
    InvalidUrl,
    InvalidClock,
    BodyTooLarge,
    MissingEnvironment,
    InvalidSource,
    SharedTransfer,
    Storage,
    InputRejected,
    UnexpectedHtml,
    ProviderUnavailable,
    ProviderRejected,
    ClockDeferred { previous_stamp: u32 },
}

impl From<&acquire::Error> for Failure {
    fn from(error: &acquire::Error) -> Self {
        use acquire::Error as A;
        use fetch::Error as F;
        match error {
            A::Fetch(F::Http(status)) => Self::Http { status: *status },
            A::Fetch(F::Timeout) => Self::Timeout,
            A::Fetch(F::InvalidUrl) => Self::InvalidUrl,
            A::Fetch(F::InvalidClock) => Self::InvalidClock,
            A::Fetch(F::UnexpectedNotModified) => Self::UnexpectedNotModified,
            A::Fetch(F::TooLarge) | A::BodyTooLarge => Self::BodyTooLarge,
            A::Fetch(F::Transport) => Self::Transport,
            A::MissingEnvironment => Self::MissingEnvironment,
            A::UnsupportedInput | A::ProviderOutsideScope => Self::InvalidSource,
            A::ArtifactUnavailable(_) => Self::SharedTransfer,
            // Storage failures abort the attempt before a row is settled.
            A::Artifact(_) | A::Fetch(_) => Self::Storage,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Timings {
    #[serde(skip)]
    pub start: Option<Instant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquisition_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processing_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_publish_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_us: Option<u64>,
}

pub(super) fn micros(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}
