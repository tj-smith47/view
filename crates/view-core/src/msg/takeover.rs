//! The batchable subset of [`RpcCall`] a takeover sends as one message.

use super::{OptionValue, RpcCall};
use crate::native::mappings::MappingSpec;

/// The calls a takeover can batch into one `nvim_exec_lua`
/// ([`RpcCall::Takeover`]).
///
/// A second, narrower vocabulary rather than a `Vec<RpcCall>`, and
/// deliberately not `#[non_exhaustive]`: what makes a call batchable is
/// that `view-engine` has a lua chunk for it, and a variant added here
/// without one must fail to compile in the mapper rather than travel as a
/// step nobody runs. [`Self::from_call`] is the one way in, so a caller
/// assembling `RpcCall`s keeps assembling them and the batch takes what it
/// can carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeoverStep {
    /// [`RpcCall::HoldOption`].
    HoldOption { name: String, value: OptionValue },
    /// [`RpcCall::HoldWindowOption`].
    HoldWindowOption { name: String, value: OptionValue },
    /// [`RpcCall::HoldNotify`].
    HoldNotify,
    /// [`RpcCall::RegisterClipboard`].
    RegisterClipboard { channel_id: u64 },
    /// [`RpcCall::RegisterMappings`], the one step whose answer the reply
    /// carries.
    RegisterMappings {
        specs: Vec<MappingSpec>,
        channel_id: u64,
    },
}

impl TakeoverStep {
    /// `call` as a batchable step, or `None` for a call that has to travel
    /// as its own message.
    ///
    /// The `None` answer is not a failure and is not silent: the caller
    /// that batches flushes what it has and emits the call on its own, so
    /// order across the whole takeover is what it was.
    #[must_use]
    pub fn from_call(call: &RpcCall) -> Option<Self> {
        match call {
            RpcCall::HoldOption { name, value } => Some(Self::HoldOption {
                name: name.clone(),
                value: value.clone(),
            }),
            RpcCall::HoldWindowOption { name, value } => Some(Self::HoldWindowOption {
                name: name.clone(),
                value: value.clone(),
            }),
            RpcCall::HoldNotify => Some(Self::HoldNotify),
            RpcCall::RegisterClipboard { channel_id } => Some(Self::RegisterClipboard {
                channel_id: *channel_id,
            }),
            RpcCall::RegisterMappings { specs, channel_id } => Some(Self::RegisterMappings {
                specs: specs.clone(),
                channel_id: *channel_id,
            }),
            _ => None,
        }
    }

    /// The call this step stands for.
    ///
    /// The inverse of [`Self::from_call`], so a batch is a transport
    /// decision and never a change of what the takeover performs: a test or
    /// a recorder can read a batched takeover as the call sequence it was
    /// assembled from.
    #[must_use]
    pub fn into_call(self) -> RpcCall {
        match self {
            Self::HoldOption { name, value } => RpcCall::HoldOption { name, value },
            Self::HoldWindowOption { name, value } => RpcCall::HoldWindowOption { name, value },
            Self::HoldNotify => RpcCall::HoldNotify,
            Self::RegisterClipboard { channel_id } => RpcCall::RegisterClipboard { channel_id },
            Self::RegisterMappings { specs, channel_id } => {
                RpcCall::RegisterMappings { specs, channel_id }
            }
        }
    }
}
