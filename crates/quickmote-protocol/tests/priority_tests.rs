use quickmote_protocol::{TrafficClass, TransportKind};

#[test]
fn transport_kind_matches_quic_priority_table() {
    assert_eq!(
        TrafficClass::PointerPosition.transport_kind(),
        TransportKind::Datagram
    );
    assert_eq!(
        TrafficClass::VideoMedia.transport_kind(),
        TransportKind::Datagram
    );
    assert_eq!(
        TrafficClass::InputEvents.transport_kind(),
        TransportKind::ReliableStream
    );
    assert_eq!(
        TrafficClass::SessionControl.transport_kind(),
        TransportKind::ReliableStream
    );
    assert_eq!(
        TrafficClass::Clipboard.transport_kind(),
        TransportKind::ReliableStream
    );
    assert_eq!(
        TrafficClass::FileTransfer.transport_kind(),
        TransportKind::ReliableStream
    );
}

#[test]
fn priority_ranks_strictly_order_traffic_tiers() {
    let pointer = TrafficClass::PointerPosition.priority_rank();
    let input = TrafficClass::InputEvents.priority_rank();
    let video = TrafficClass::VideoMedia.priority_rank();
    let control = TrafficClass::SessionControl.priority_rank();
    let clipboard = TrafficClass::Clipboard.priority_rank();
    let file = TrafficClass::FileTransfer.priority_rank();

    assert_eq!(pointer, input);
    assert_eq!(video, control);
    assert!(pointer > video);
    assert!(input > control);
    assert!(video > clipboard);
    assert!(control > clipboard);
    assert!(clipboard > file);
}

#[test]
fn quic_stream_priority_is_some_for_streams_and_strictly_ordered() {
    assert_eq!(TrafficClass::PointerPosition.quic_stream_priority(), None);
    assert_eq!(TrafficClass::VideoMedia.quic_stream_priority(), None);

    let input = TrafficClass::InputEvents
        .quic_stream_priority()
        .expect("InputEvents uses a reliable stream");
    let control = TrafficClass::SessionControl
        .quic_stream_priority()
        .expect("SessionControl uses a reliable stream");
    let clipboard = TrafficClass::Clipboard
        .quic_stream_priority()
        .expect("Clipboard uses a reliable stream");
    let file = TrafficClass::FileTransfer
        .quic_stream_priority()
        .expect("FileTransfer uses a reliable stream");

    assert!(input > control);
    assert!(control > clipboard);
    assert!(clipboard > file);
}

#[test]
fn datagram_channel_ids_match_protocol_assignments() {
    assert_eq!(TrafficClass::PointerPosition.datagram_channel_id(), Some(1));
    assert_eq!(TrafficClass::VideoMedia.datagram_channel_id(), Some(2));
    assert_eq!(TrafficClass::InputEvents.datagram_channel_id(), None);
    assert_eq!(TrafficClass::SessionControl.datagram_channel_id(), None);
    assert_eq!(TrafficClass::Clipboard.datagram_channel_id(), None);
    assert_eq!(TrafficClass::FileTransfer.datagram_channel_id(), None);
}
