//! Versioned Quickmote wire protocol, QUIC traffic priority mapping, input framing,
//! video datagram fragmentation, and dependency-aware stale-frame reassembly.

pub mod apps_wire;
pub mod clipboard;
pub mod control;
pub mod error;
pub mod input;
pub mod priority;
pub mod reassembly;
pub mod version;
pub mod video_datagram;

pub use apps_wire::{
    decode_audio_datagram, decode_stream_preamble, decode_window_pointer_datagram,
    encode_audio_datagram, encode_stream_preamble, encode_window_pointer_datagram,
    fragment_window_packet, fragment_window_packet_with_fec, parse_window_video_datagram,
    AudioDatagram, MultiWindowReassembler, ReassembledWindowFrame, StreamPreamble, WindowFrameMeta,
    WindowNackRequest, WindowPointerDatagram, WindowPointerMode, WindowPointerOrderFilter,
    WindowReassemblyOutput, WindowVideoDatagramHeader, AUDIO_DATAGRAM_CHANNEL,
    AUDIO_DATAGRAM_HEADER_LEN, MAX_AUDIO_CHANNELS, MAX_AUDIO_PAYLOAD_BYTES, STREAM_PREAMBLE_LEN,
    WINDOW_POINTER_DATAGRAM_CHANNEL, WINDOW_POINTER_DATAGRAM_LEN, WINDOW_VIDEO_DATAGRAM_CHANNEL,
    WINDOW_VIDEO_DATAGRAM_HEADER_LEN,
};
pub use clipboard::{
    decode_clipboard_message, decode_clipboard_payload, encode_clipboard_message, ClipboardMessage,
    MAX_CLIPBOARD_MESSAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
};
pub use control::{
    decode_control_message, decode_control_message_for_version, decode_control_payload,
    decode_control_payload_for_version, encode_control_message, encode_control_message_for_version,
    filter_envelope_tlvs, ControlMessage, KeyframeRequestReason, TlvField, MAX_APPS_ENVELOPE_TLVS,
    MAX_CONTROL_MESSAGE_BYTES, MAX_NACK_FRAGMENTS, TLV_FLAG_CRITICAL,
};
pub use error::ProtocolError;
pub use input::{
    classify_datagram_channel, classify_datagram_channel_for_version, decode_input_event,
    decode_input_event_payload, decode_pointer_datagram, encode_input_event,
    encode_pointer_datagram, ButtonState, DatagramChannel, InputEvent, InputEventPayload, KeyState,
    ModifierFlags, MouseButton, PointerOrderFilter, PointerPositionDatagram, TouchpadContact,
    MAX_INPUT_EVENT_BYTES, MAX_TOUCHPAD_CONTACTS, MAX_UNICODE_TEXT_BYTES, POINTER_DATAGRAM_CHANNEL,
    POINTER_DATAGRAM_LEN,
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
