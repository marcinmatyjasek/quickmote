//! Client-to-host remote input transport over QUIC.
//!
//! Remote input uses two dedicated QUIC traffic classes defined by [`TrafficClass`]:
//! - [`TrafficClass::PointerPosition`]: unreliable QUIC datagrams prefixed with channel `1`,
//!   filtered on the host with [`PointerOrderFilter`] so stale or duplicate samples never move the
//!   cursor backwards.
//! - [`TrafficClass::InputEvents`]: a reliable unidirectional QUIC stream (`client -> host`)
//!   scheduled at stream priority `30` (strictly higher than `SessionControl`'s `20`) carrying
//!   length-prefixed [`InputEvent`] frames.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use quickmote_protocol::{
    classify_datagram_channel, decode_input_event_payload, decode_pointer_datagram,
    encode_input_event, encode_pointer_datagram, DatagramChannel, InputEvent, PointerOrderFilter,
    PointerPositionDatagram, ProtocolError, TrafficClass, MAX_INPUT_EVENT_BYTES,
};

use crate::error::TransportError;

/// Remote input event delivered to the host by [`HostInputReceiver::recv_input`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostInputEvent {
    /// Accepted, strictly newer pointer position sample received on datagram channel `1`.
    Pointer(PointerPositionDatagram),
    /// Discrete mouse button, scroll, keyboard, Unicode text, or release-all event received over
    /// the reliable `InputEvents` unidirectional QUIC stream.
    Event(InputEvent),
    /// The input stream or underlying QUIC connection closed cleanly.
    Closed {
        /// Human-readable reason describing why input reception ended.
        reason: String,
    },
}

/// Encodes and writes a single length-prefixed [`InputEvent`] onto a Quinn [`quinn::SendStream`].
///
/// # Errors
///
/// Returns [`TransportError::Protocol`] if the event fails wire validation or encoding, or
/// [`TransportError::InputStream`] if writing to the QUIC stream fails.
pub async fn write_input_event(
    send: &mut quinn::SendStream,
    event: &InputEvent,
) -> Result<(), TransportError> {
    let encoded = encode_input_event(event)?;
    send.write_all(&encoded)
        .await
        .map_err(|err| TransportError::InputStream(format!("failed to write input frame: {err}")))
}

/// Cancel-safe buffered reader for length-prefixed [`InputEvent`] frames over a QUIC
/// [`quinn::RecvStream`], safe to poll inside `tokio::select!`.
pub struct InputStreamReader {
    recv: quinn::RecvStream,
    buf: Vec<u8>,
}

impl fmt::Debug for InputStreamReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputStreamReader")
            .field("buffered_bytes", &self.buf.len())
            .finish_non_exhaustive()
    }
}

impl InputStreamReader {
    /// Creates a new buffered [`InputStreamReader`] wrapping `recv`.
    #[must_use]
    pub const fn new(recv: quinn::RecvStream) -> Self {
        Self {
            recv,
            buf: Vec::new(),
        }
    }

    /// Reads and decodes the next length-prefixed [`InputEvent`] from the stream.
    ///
    /// Validates the 4-byte big-endian payload length against [`MAX_INPUT_EVENT_BYTES`] before
    /// reading the full payload, and preserves partial bytes across `tokio::select!` cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] when the peer cleanly closes the stream at a frame
    /// boundary or closes the connection cleanly, [`TransportError::Protocol`] when the length
    /// prefix or payload violates wire bounds, or [`TransportError::InputStream`] on stream reset
    /// or mid-frame truncation.
    pub async fn read_message(&mut self) -> Result<InputEvent, TransportError> {
        loop {
            if self.buf.len() >= 4 {
                let payload_len =
                    u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                        as usize;
                validate_input_payload_len(payload_len)?;

                let frame_len = 4 + payload_len;
                if self.buf.len() >= frame_len {
                    let event = decode_input_event_payload(&self.buf[4..frame_len])?;
                    self.buf.drain(..frame_len);
                    return Ok(event);
                }
            }

            let mut chunk = [0u8; 4096];
            match self.recv.read(&mut chunk).await {
                Ok(Some(0)) => {}
                Ok(Some(n)) => self.buf.extend_from_slice(&chunk[..n]),
                Ok(None) => {
                    if self.buf.is_empty() {
                        return Err(TransportError::SessionEnded(
                            "input stream closed by peer".to_string(),
                        ));
                    }
                    return Err(TransportError::InputStream(format!(
                        "input stream closed mid-frame with {} trailing byte(s)",
                        self.buf.len()
                    )));
                }
                Err(err) => return Err(map_input_read_error(err)),
            }
        }
    }
}

/// Lock-free, cloneable client-side sender for unreliable pointer position datagrams.
///
/// Obtained from [`ClientInputSender::pointer_sender`], this handle is `Send + Sync` and calls
/// [`quinn::Connection::send_datagram`] directly from any OS thread (such as a UI main thread)
/// without acquiring a mutex or hopping through an async runtime. Sequence numbers are assigned
/// from a shared atomic counter so they remain strictly monotonic across [`ClientInputSender`] and
/// all cloned [`ClientPointerSender`] handles.
#[derive(Clone)]
pub struct ClientPointerSender {
    connection: quinn::Connection,
    enabled: bool,
    next_sequence: Arc<AtomicU64>,
}

impl fmt::Debug for ClientPointerSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientPointerSender")
            .field("remote_addr", &self.connection.remote_address())
            .field("enabled", &self.enabled)
            .field("next_sequence", &self.next_sequence.load(Ordering::Relaxed))
            .finish()
    }
}

impl ClientPointerSender {
    /// Returns `true` when remote input control is enabled on this pointer sender.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Assigns the next strictly monotonic sequence number, encodes a [`PointerPositionDatagram`]
    /// onto datagram channel `1` ([`TrafficClass::PointerPosition`]), and sends it directly as an
    /// unreliable QUIC datagram without locking or async runtime hops.
    ///
    /// Returns the assigned pointer sequence number on success.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if input control is disabled, or
    /// [`TransportError::Datagram`] if sending the QUIC datagram fails.
    pub fn send_pointer_position(
        &self,
        x_norm: u16,
        y_norm: u16,
        client_ts_us: u64,
    ) -> Result<u64, TransportError> {
        if !self.enabled {
            return Err(TransportError::InputDisabled);
        }

        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed);
        let pos = PointerPositionDatagram {
            sequence,
            x_norm,
            y_norm,
            client_ts_us,
        };
        let encoded = encode_pointer_datagram(&pos);
        self.connection
            .send_datagram(encoded.to_vec().into())
            .map_err(|err| TransportError::Datagram(err.to_string()))?;
        Ok(sequence)
    }
}

/// Client-side sender for remote pointer datagrams and reliable discrete input events.
///
/// Obtained from [`crate::ClientVideoSession::take_input_sender`] when
/// `FeatureFlags::INPUT_CONTROL` is negotiated during the session handshake.
pub struct ClientInputSender {
    connection: quinn::Connection,
    input_send: Option<quinn::SendStream>,
    enabled: bool,
    finished: bool,
    next_sequence: Arc<AtomicU64>,
}

impl fmt::Debug for ClientInputSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientInputSender")
            .field("remote_addr", &self.connection.remote_address())
            .field("enabled", &self.enabled)
            .field("stream_open", &self.input_send.is_some())
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl ClientInputSender {
    pub(crate) fn new(connection: quinn::Connection, enabled: bool) -> Self {
        Self {
            connection,
            input_send: None,
            enabled,
            finished: false,
            next_sequence: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Returns a cloneable, lock-free [`ClientPointerSender`] sharing this sender's underlying
    /// QUIC connection and atomic pointer sequence counter.
    #[must_use]
    pub fn pointer_sender(&self) -> ClientPointerSender {
        ClientPointerSender {
            connection: self.connection.clone(),
            enabled: self.enabled,
            next_sequence: Arc::clone(&self.next_sequence),
        }
    }

    /// Returns `true` when remote input control is enabled on this sender.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns the active QUIC stream priority of the reliable `InputEvents` unidirectional stream,
    /// or `None` if the stream has not been opened yet or has already been finished.
    #[must_use]
    pub fn stream_priority(&self) -> Option<i32> {
        self.input_send
            .as_ref()
            .and_then(|stream| stream.priority().ok())
    }

    /// Encodes `pos` onto datagram channel `1` ([`TrafficClass::PointerPosition`]) and sends it as
    /// an unreliable QUIC datagram.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if input control is disabled, or
    /// [`TransportError::Datagram`] if sending the QUIC datagram fails.
    pub fn send_pointer_position(
        &self,
        pos: PointerPositionDatagram,
    ) -> Result<(), TransportError> {
        if !self.enabled {
            return Err(TransportError::InputDisabled);
        }

        self.next_sequence
            .fetch_max(pos.sequence.saturating_add(1), Ordering::Relaxed);
        let encoded = encode_pointer_datagram(&pos);
        self.connection
            .send_datagram(encoded.to_vec().into())
            .map_err(|err| TransportError::Datagram(err.to_string()))
    }

    /// Sends a discrete [`InputEvent`] over the reliable `InputEvents` unidirectional QUIC stream.
    ///
    /// Lazily opens the unidirectional stream on the first event and configures its QUIC priority
    /// to [`TrafficClass::InputEvents`]'s stream priority (`30`, strictly higher than
    /// `SessionControl`'s `20`).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if input control is disabled,
    /// [`TransportError::SessionEnded`] if [`Self::finish`] was already called,
    /// [`TransportError::Protocol`] if encoding `event` fails, or [`TransportError::InputStream`]
    /// if opening or writing to the stream fails.
    pub async fn send_input_event(&mut self, event: &InputEvent) -> Result<(), TransportError> {
        if !self.enabled {
            return Err(TransportError::InputDisabled);
        }
        if self.finished {
            return Err(TransportError::SessionEnded(
                "input stream already finished".to_string(),
            ));
        }

        // Validate and encode before opening a stream so malformed events do not allocate a stream.
        let encoded = encode_input_event(event)?;

        if self.input_send.is_none() {
            let send = self.connection.open_uni().await.map_err(|err| {
                TransportError::InputStream(format!("failed to open input stream: {err}"))
            })?;
            apply_input_stream_priority(&send)?;
            self.input_send = Some(send);
        }

        if let Some(send) = self.input_send.as_mut() {
            send.write_all(&encoded).await.map_err(|err| {
                TransportError::InputStream(format!("failed to write input frame: {err}"))
            })?;
        }
        Ok(())
    }

    /// Cleanly finishes the reliable `InputEvents` unidirectional QUIC stream if it was opened.
    pub fn finish(&mut self) {
        self.finished = true;
        if let Some(mut send) = self.input_send.take() {
            let _ = send.finish();
        }
    }
}

/// Host-side receiver multiplexing unreliable pointer datagrams and reliable `InputEvents` frames.
///
/// Obtained from [`crate::HostVideoSession::take_input_receiver`] when
/// `FeatureFlags::INPUT_CONTROL` is negotiated during the session handshake.
pub struct HostInputReceiver {
    connection: quinn::Connection,
    input_reader: Option<InputStreamReader>,
    pointer_filter: PointerOrderFilter,
    enabled: bool,
    stream_closed: bool,
}

impl fmt::Debug for HostInputReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostInputReceiver")
            .field("remote_addr", &self.connection.remote_address())
            .field("enabled", &self.enabled)
            .field("stream_accepted", &self.input_reader.is_some())
            .field("stream_closed", &self.stream_closed)
            .field(
                "dropped_out_of_order_pointers",
                &self.pointer_filter.dropped_out_of_order(),
            )
            .finish_non_exhaustive()
    }
}

impl HostInputReceiver {
    pub(crate) const fn new(connection: quinn::Connection, enabled: bool) -> Self {
        Self {
            connection,
            input_reader: None,
            pointer_filter: PointerOrderFilter::new(),
            enabled,
            stream_closed: false,
        }
    }

    /// Returns `true` when remote input control is enabled on this receiver.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns the total count of duplicate or out-of-order pointer position datagrams dropped by
    /// this receiver's [`PointerOrderFilter`].
    #[must_use]
    pub const fn dropped_out_of_order_pointers(&self) -> u64 {
        self.pointer_filter.dropped_out_of_order()
    }

    /// Receives the next remote input event from the connected client.
    ///
    /// Concurrently multiplexes unreliable pointer position datagrams (filtering stale/duplicate
    /// packets via [`PointerOrderFilter`]) and the reliable `InputEvents` unidirectional stream
    /// (accepting it lazily on first arrival so neither pointer-first nor click-first flows can
    /// deadlock).
    ///
    /// Clean stream EOF and clean connection shutdown (`ApplicationClosed`, `LocallyClosed`, or
    /// `TimedOut`) yield `Ok(HostInputEvent::Closed { reason })`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::InputDisabled`] if input control is disabled,
    /// [`TransportError::Protocol`] if a malformed pointer datagram or invalid input stream frame
    /// arrives, [`TransportError::InputStream`] on unexpected stream reset/truncation, or
    /// [`TransportError::Datagram`] on unexpected connection error while reading datagrams.
    pub async fn recv_input(&mut self) -> Result<HostInputEvent, TransportError> {
        if !self.enabled {
            return Err(TransportError::InputDisabled);
        }

        loop {
            if let Some(reader) = self.input_reader.as_mut() {
                let stream_ended = tokio::select! {
                    datagram_res = self.connection.read_datagram() => {
                        if let Some(event) = handle_datagram_result(&mut self.pointer_filter, datagram_res)? {
                            return Ok(event);
                        }
                        None
                    }
                    event_res = reader.read_message() => {
                        match event_res {
                            Ok(event) => return Ok(HostInputEvent::Event(event)),
                            Err(TransportError::SessionEnded(reason)) => Some(reason),
                            Err(err) => return Err(err),
                        }
                    }
                };

                if let Some(reason) = stream_ended {
                    self.input_reader = None;
                    self.stream_closed = true;
                    return Ok(HostInputEvent::Closed { reason });
                }
            } else if !self.stream_closed {
                tokio::select! {
                    datagram_res = self.connection.read_datagram() => {
                        if let Some(event) = handle_datagram_result(&mut self.pointer_filter, datagram_res)? {
                            return Ok(event);
                        }
                    }
                    uni_res = self.connection.accept_uni() => {
                        match uni_res {
                            Ok(recv) => {
                                self.input_reader = Some(InputStreamReader::new(recv));
                            }
                            Err(err) => {
                                self.stream_closed = true;
                                if let Some(reason) = connection_closed_reason(&err) {
                                    return Ok(HostInputEvent::Closed { reason });
                                }
                                return Err(TransportError::InputStream(format!(
                                    "failed to accept input stream: {err}"
                                )));
                            }
                        }
                    }
                }
            } else {
                let datagram_res = self.connection.read_datagram().await;
                if let Some(event) = handle_datagram_result(&mut self.pointer_filter, datagram_res)?
                {
                    return Ok(event);
                }
            }
        }
    }
}

fn handle_datagram_result<B: AsRef<[u8]>>(
    pointer_filter: &mut PointerOrderFilter,
    datagram_res: Result<B, quinn::ConnectionError>,
) -> Result<Option<HostInputEvent>, TransportError> {
    match datagram_res {
        Ok(bytes) => {
            let slice = bytes.as_ref();
            match classify_datagram_channel(slice) {
                Ok(DatagramChannel::PointerPosition) => {
                    let pos = decode_pointer_datagram(slice)?;
                    if pointer_filter.accept(&pos) {
                        Ok(Some(HostInputEvent::Pointer(pos)))
                    } else {
                        Ok(None)
                    }
                }
                Ok(
                    DatagramChannel::VideoMedia
                    | DatagramChannel::WindowVideo
                    | DatagramChannel::WindowPointer
                    | DatagramChannel::Audio,
                )
                | Err(ProtocolError::InvalidTag {
                    kind: "datagram_channel",
                    ..
                }) => Ok(None),
                Err(err) => Err(TransportError::Protocol(err)),
            }
        }
        Err(err) => {
            if let Some(reason) = connection_closed_reason(&err) {
                Ok(Some(HostInputEvent::Closed { reason }))
            } else {
                Err(TransportError::Datagram(err.to_string()))
            }
        }
    }
}

fn apply_input_stream_priority(send: &quinn::SendStream) -> Result<(), TransportError> {
    if let Some(priority) = TrafficClass::InputEvents.quic_stream_priority() {
        send.set_priority(priority).map_err(|err| {
            TransportError::InputStream(format!("failed to set InputEvents priority: {err}"))
        })?;
    }
    Ok(())
}

const fn validate_input_payload_len(payload_len: usize) -> Result<(), TransportError> {
    if payload_len == 0 {
        return Err(TransportError::Protocol(ProtocolError::EmptyPayload));
    }
    if payload_len > MAX_INPUT_EVENT_BYTES {
        return Err(TransportError::Protocol(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_INPUT_EVENT_BYTES,
        }));
    }
    Ok(())
}

fn connection_closed_reason(err: &quinn::ConnectionError) -> Option<String> {
    match err {
        quinn::ConnectionError::ApplicationClosed(close) => {
            let reason = String::from_utf8_lossy(&close.reason);
            if reason.is_empty() {
                Some("connection closed by peer".to_string())
            } else {
                Some(reason.into_owned())
            }
        }
        quinn::ConnectionError::LocallyClosed => Some("connection closed locally".to_string()),
        quinn::ConnectionError::TimedOut => Some("connection timed out".to_string()),
        _ => None,
    }
}

fn map_input_read_error(err: quinn::ReadError) -> TransportError {
    match err {
        quinn::ReadError::ConnectionLost(ref conn_err) => {
            if let Some(reason) = connection_closed_reason(conn_err) {
                TransportError::SessionEnded(reason)
            } else {
                TransportError::InputStream(format!("failed to read input stream: {err}"))
            }
        }
        other => TransportError::InputStream(format!("failed to read input stream: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use quickmote_protocol::{
        encode_pointer_datagram, PointerOrderFilter, PointerPositionDatagram, ProtocolError,
        AUDIO_DATAGRAM_CHANNEL, POINTER_DATAGRAM_CHANNEL, VIDEO_DATAGRAM_CHANNEL,
        WINDOW_POINTER_DATAGRAM_CHANNEL, WINDOW_VIDEO_DATAGRAM_CHANNEL,
    };

    use super::{handle_datagram_result, validate_input_payload_len, HostInputEvent};
    use crate::error::TransportError;

    #[test]
    fn handle_datagram_result_filters_pointer_video_unknown_and_malformed_packets() {
        let mut filter = PointerOrderFilter::new();

        // Unknown channel datagram is ignored cleanly.
        assert_eq!(
            handle_datagram_result(&mut filter, Ok([0x99u8, 1, 2, 3])).unwrap(),
            None
        );
        // Video datagram is ignored cleanly by the host input receiver.
        assert_eq!(
            handle_datagram_result(&mut filter, Ok([VIDEO_DATAGRAM_CHANNEL, 0, 1, 2])).unwrap(),
            None
        );
        // Negotiated v1.1 channels are ignored cleanly by the v1.0 host pointer receiver.
        assert_eq!(
            handle_datagram_result(&mut filter, Ok([WINDOW_VIDEO_DATAGRAM_CHANNEL, 0, 1, 2]))
                .unwrap(),
            None
        );
        assert_eq!(
            handle_datagram_result(&mut filter, Ok([WINDOW_POINTER_DATAGRAM_CHANNEL, 0, 1, 2]))
                .unwrap(),
            None
        );
        assert_eq!(
            handle_datagram_result(&mut filter, Ok([AUDIO_DATAGRAM_CHANNEL, 0, 1, 2])).unwrap(),
            None
        );

        // Valid pointer datagram is accepted.
        let pos1 = PointerPositionDatagram {
            sequence: 10,
            x_norm: 1234,
            y_norm: 5678,
            client_ts_us: 99_000,
        };
        assert_eq!(
            handle_datagram_result(&mut filter, Ok(encode_pointer_datagram(&pos1))).unwrap(),
            Some(HostInputEvent::Pointer(pos1))
        );

        // Stale pointer datagram is dropped without error.
        let stale = PointerPositionDatagram {
            sequence: 9,
            x_norm: 0,
            y_norm: 0,
            client_ts_us: 98_000,
        };
        assert_eq!(
            handle_datagram_result(&mut filter, Ok(encode_pointer_datagram(&stale))).unwrap(),
            None
        );
        assert_eq!(filter.dropped_out_of_order(), 1);

        // Truncated pointer datagram returns a ProtocolError.
        let err = handle_datagram_result(&mut filter, Ok([POINTER_DATAGRAM_CHANNEL, 0, 1]))
            .expect_err("truncated pointer datagram must error");
        assert!(matches!(
            err,
            TransportError::Protocol(ProtocolError::TruncatedFrame { .. })
        ));

        // Empty datagram returns EmptyPayload.
        let empty_err = handle_datagram_result(&mut filter, Ok([] as [u8; 0]))
            .expect_err("empty datagram must error");
        assert!(matches!(
            empty_err,
            TransportError::Protocol(ProtocolError::EmptyPayload)
        ));

        // Clean connection close yields HostInputEvent::Closed.
        let closed = handle_datagram_result::<&[u8]>(
            &mut filter,
            Err(quinn::ConnectionError::LocallyClosed),
        )
        .unwrap();
        assert_eq!(
            closed,
            Some(HostInputEvent::Closed {
                reason: "connection closed locally".to_string(),
            })
        );
        let timed_out =
            handle_datagram_result::<&[u8]>(&mut filter, Err(quinn::ConnectionError::TimedOut))
                .unwrap();
        assert_eq!(
            timed_out,
            Some(HostInputEvent::Closed {
                reason: "connection timed out".to_string(),
            })
        );
    }

    #[test]
    fn validate_input_payload_len_enforces_bounds() {
        assert!(matches!(
            validate_input_payload_len(0),
            Err(TransportError::Protocol(ProtocolError::EmptyPayload))
        ));
        assert!(validate_input_payload_len(1).is_ok());
        assert!(validate_input_payload_len(quickmote_protocol::MAX_INPUT_EVENT_BYTES).is_ok());
        assert!(matches!(
            validate_input_payload_len(quickmote_protocol::MAX_INPUT_EVENT_BYTES + 1),
            Err(TransportError::Protocol(
                ProtocolError::FrameTooLarge { .. }
            ))
        ));
    }
}
