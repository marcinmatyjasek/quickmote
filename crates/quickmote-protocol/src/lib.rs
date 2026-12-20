//! Versioned Quickmote wire protocol, QUIC traffic priority mapping, input framing,
//! video datagram fragmentation, and dependency-aware stale-frame reassembly.

pub mod clipboard;
pub mod control;
pub mod error;
pub mod input;
pub mod priority;
pub mod reassembly;
pub mod version;
pub mod video_datagram;

pub use clipboard::{
    decode_clipboard_message, decode_clipboard_payload, encode_clipboard_message, ClipboardMessage,
    MAX_CLIPBOARD_MESSAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
};
pub use control::{
    decode_control_message, decode_control_payload, encode_control_message, ControlMessage,
    KeyframeRequestReason, MAX_CONTROL_MESSAGE_BYTES, MAX_NACK_FRAGMENTS,
};
pub use error::ProtocolError;
pub use input::{
    classify_datagram_channel, decode_input_event, decode_input_event_payload,
    decode_pointer_datagram, encode_input_event, encode_pointer_datagram, ButtonState,
    DatagramChannel, InputEvent, InputEventPayload, KeyState, ModifierFlags, MouseButton,
    PointerOrderFilter, PointerPositionDatagram, TouchpadContact, MAX_INPUT_EVENT_BYTES,
    MAX_TOUCHPAD_CONTACTS, MAX_UNICODE_TEXT_BYTES, POINTER_DATAGRAM_CHANNEL, POINTER_DATAGRAM_LEN,
};
pub use priority::{TrafficClass, TransportKind};
pub use reassembly::{
    DropReason, FrameReassembler, FrameReassemblerConfig, NackRequest, ReassembledFrame,
    ReassemblyOutput,
};
pub use version::{
    negotiate_session, FeatureFlags, NegotiatedSession, NegotiationError, NegotiationOffer,
    ProtocolVersion,
};
pub use video_datagram::{
    fec_parity_count, fec_parity_group, fec_parity_index_for_data, fragment_encoded_packet,
    fragment_encoded_packet_with_fec, parse_video_datagram, FecParityGroup, VideoDatagramHeader,
    FEC_BLOCK_DATA_FRAGMENTS, FLAG_FEC_PARITY, FLAG_HAS_PARAM_SETS, FLAG_KEYFRAME,
    VIDEO_DATAGRAM_CHANNEL, VIDEO_DATAGRAM_HEADER_LEN,
};
