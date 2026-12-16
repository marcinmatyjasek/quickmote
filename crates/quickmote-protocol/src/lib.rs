//! Versioned Quickmote wire protocol, QUIC traffic priority mapping, video datagram
//! fragmentation, and dependency-aware stale-frame reassembly.

pub mod control;
pub mod error;
pub mod priority;
pub mod reassembly;
pub mod version;
pub mod video_datagram;

pub use control::{
    decode_control_message, decode_control_payload, encode_control_message, ControlMessage,
    KeyframeRequestReason, MAX_CONTROL_MESSAGE_BYTES,
};
pub use error::ProtocolError;
pub use priority::{TrafficClass, TransportKind};
pub use reassembly::{
    DropReason, FrameReassembler, FrameReassemblerConfig, ReassembledFrame, ReassemblyOutput,
};
pub use version::{
    negotiate_session, FeatureFlags, NegotiatedSession, NegotiationError, NegotiationOffer,
    ProtocolVersion,
};
pub use video_datagram::{
    fragment_encoded_packet, parse_video_datagram, VideoDatagramHeader, FLAG_HAS_PARAM_SETS,
    FLAG_KEYFRAME, VIDEO_DATAGRAM_CHANNEL, VIDEO_DATAGRAM_HEADER_LEN,
};
