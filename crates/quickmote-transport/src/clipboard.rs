//! Bidirectional reliable text clipboard synchronization over a dedicated QUIC stream.
//!
//! Clipboard frames use [`TrafficClass::Clipboard`] (Quinn stream priority `10`, strictly between
//! [`TrafficClass::SessionControl`] at `20` and [`TrafficClass::FileTransfer`] at `0`) so large
//! clipboard updates never starve control/input traffic while remaining more responsive than bulk
//! file transfers.

use std::fmt;

use quickmote_protocol::{
    decode_clipboard_payload, encode_clipboard_message, ClipboardMessage, ProtocolError,
    TrafficClass, MAX_CLIPBOARD_MESSAGE_BYTES,
};

use crate::error::TransportError;

/// 4-byte stream preamble sent by the stream initiator on opening the bidirectional clipboard
/// stream so Quinn immediately transmits a `STREAM` frame and unblocks `accept_bi()` on the peer
/// even if the accepting peer transmits the first clipboard update.
pub(crate) const CLIPBOARD_STREAM_PREAMBLE: [u8; 4] = *b"QMCP";

/// Encodes and writes a single length-prefixed [`ClipboardMessage`] onto a Quinn
/// [`quinn::SendStream`].
///
/// # Errors
///
/// Returns [`TransportError::Protocol`] if the message violates wire bounds (for example exceeding
/// `MAX_CLIPBOARD_TEXT_BYTES`), or [`TransportError::ClipboardStream`] if writing to the QUIC
/// stream fails.
pub async fn write_clipboard_message(
    send: &mut quinn::SendStream,
    msg: &ClipboardMessage,
) -> Result<(), TransportError> {
    let encoded = encode_clipboard_message(msg)?;
    send.write_all(&encoded).await.map_err(|err| {
        TransportError::ClipboardStream(format!("failed to write clipboard frame: {err}"))
    })
}

/// Outbound half of a reliable bidirectional QUIC clipboard stream.
pub struct ClipboardStreamSender {
    send: quinn::SendStream,
}

impl fmt::Debug for ClipboardStreamSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardStreamSender")
            .field("stream_id", &self.send.id())
            .finish()
    }
}

impl ClipboardStreamSender {
    /// Wraps a Quinn [`quinn::SendStream`] as a [`ClipboardStreamSender`].
    #[must_use]
    pub const fn new(send: quinn::SendStream) -> Self {
        Self { send }
    }

    /// Encodes and transmits a [`ClipboardMessage`] on the clipboard stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] if the message exceeds clipboard wire bounds, or
    /// [`TransportError::ClipboardStream`] on QUIC stream write failure.
    pub async fn send_message(&mut self, msg: &ClipboardMessage) -> Result<(), TransportError> {
        write_clipboard_message(&mut self.send, msg).await
    }

    /// Encodes and transmits a [`ClipboardMessage::TextUpdate`] on the clipboard stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] if `text` exceeds `MAX_CLIPBOARD_TEXT_BYTES`, or
    /// [`TransportError::ClipboardStream`] on QUIC stream write failure.
    pub async fn send_text_update(
        &mut self,
        seq: u64,
        origin_id: u64,
        text: impl Into<String>,
    ) -> Result<(), TransportError> {
        let msg = ClipboardMessage::TextUpdate {
            seq,
            origin_id,
            text: text.into(),
        };
        self.send_message(&msg).await
    }

    /// Finishes the outbound clipboard stream cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::ClipboardStream`] if the stream was already closed or reset.
    pub fn finish(&mut self) -> Result<(), TransportError> {
        self.send.finish().map_err(|err| {
            TransportError::ClipboardStream(format!("failed to finish clipboard stream: {err}"))
        })
    }
}

/// Cancel-safe inbound half of a reliable bidirectional QUIC clipboard stream.
pub struct ClipboardStreamReceiver {
    recv: quinn::RecvStream,
    buf: Vec<u8>,
}

impl fmt::Debug for ClipboardStreamReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardStreamReceiver")
            .field("stream_id", &self.recv.id())
            .field("buffered_bytes", &self.buf.len())
            .finish()
    }
}

impl ClipboardStreamReceiver {
    /// Wraps a Quinn [`quinn::RecvStream`] as a cancel-safe [`ClipboardStreamReceiver`].
    #[must_use]
    pub const fn new(recv: quinn::RecvStream) -> Self {
        Self {
            recv,
            buf: Vec::new(),
        }
    }

    /// Reads and decodes the next length-prefixed [`ClipboardMessage`] from the stream.
    ///
    /// Validates the 4-byte big-endian payload length against [`MAX_CLIPBOARD_MESSAGE_BYTES`]
    /// before reading the full payload, and preserves partial bytes across `tokio::select!`
    /// cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] when the peer cleanly closes the stream at a frame
    /// boundary or closes the connection cleanly, [`TransportError::Protocol`] when the length
    /// prefix or payload violates wire bounds, or [`TransportError::ClipboardStream`] on stream
    /// reset or mid-frame truncation.
    pub async fn recv_message(&mut self) -> Result<ClipboardMessage, TransportError> {
        loop {
            if self.buf.len() >= 4 {
                let payload_len =
                    u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                        as usize;
                validate_clipboard_payload_len(payload_len)?;

                let frame_len = 4 + payload_len;
                if self.buf.len() >= frame_len {
                    let msg = decode_clipboard_payload(&self.buf[4..frame_len])?;
                    self.buf.drain(..frame_len);
                    return Ok(msg);
                }
            }

            let mut chunk = [0u8; 8192];
            match self.recv.read(&mut chunk).await {
                Ok(Some(0)) => {}
                Ok(Some(n)) => self.buf.extend_from_slice(&chunk[..n]),
                Ok(None) => {
                    if self.buf.is_empty() {
                        return Err(TransportError::SessionEnded(
                            "clipboard stream closed by peer".to_string(),
                        ));
                    }
                    return Err(TransportError::ClipboardStream(format!(
                        "clipboard stream closed mid-frame with {} trailing byte(s)",
                        self.buf.len()
                    )));
                }
                Err(err) => return Err(map_clipboard_read_error(err)),
            }
        }
    }
}

/// Bidirectional reliable QUIC clipboard synchronization channel running at
/// [`TrafficClass::Clipboard`] stream priority (`10`).
#[derive(Debug)]
pub struct ClipboardChannel {
    sender: ClipboardStreamSender,
    receiver: ClipboardStreamReceiver,
}

impl ClipboardChannel {
    /// Creates a [`ClipboardChannel`] from a bidirectional QUIC stream pair.
    #[must_use]
    pub const fn new(send: quinn::SendStream, recv: quinn::RecvStream) -> Self {
        Self {
            sender: ClipboardStreamSender::new(send),
            receiver: ClipboardStreamReceiver::new(recv),
        }
    }

    /// Consumes this channel and splits it into independent send and receive halves for
    /// concurrent bidirectional clipboard synchronization tasks.
    #[must_use]
    pub fn into_split(self) -> (ClipboardStreamSender, ClipboardStreamReceiver) {
        (self.sender, self.receiver)
    }

    /// Borrows the send and receive halves mutably at the same time.
    #[must_use]
    pub fn split(&mut self) -> (&mut ClipboardStreamSender, &mut ClipboardStreamReceiver) {
        (&mut self.sender, &mut self.receiver)
    }

    /// Encodes and transmits a [`ClipboardMessage`] to the peer.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] or [`TransportError::ClipboardStream`] on failure.
    pub async fn send_message(&mut self, msg: &ClipboardMessage) -> Result<(), TransportError> {
        self.sender.send_message(msg).await
    }

    /// Encodes and transmits a [`ClipboardMessage::TextUpdate`] to the peer.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Protocol`] if `text` exceeds `MAX_CLIPBOARD_TEXT_BYTES`, or
    /// [`TransportError::ClipboardStream`] on QUIC stream write failure.
    pub async fn send_text_update(
        &mut self,
        seq: u64,
        origin_id: u64,
        text: impl Into<String>,
    ) -> Result<(), TransportError> {
        self.sender.send_text_update(seq, origin_id, text).await
    }

    /// Receives and decodes the next [`ClipboardMessage`] from the peer.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`], [`TransportError::Protocol`], or
    /// [`TransportError::ClipboardStream`] on failure.
    pub async fn recv_message(&mut self) -> Result<ClipboardMessage, TransportError> {
        self.receiver.recv_message().await
    }

    /// Finishes the outbound half of this clipboard stream cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::ClipboardStream`] if finishing fails.
    pub fn finish(&mut self) -> Result<(), TransportError> {
        self.sender.finish()
    }
}

pub(crate) fn apply_clipboard_stream_priority(
    send: &quinn::SendStream,
) -> Result<(), TransportError> {
    if let Some(priority) = TrafficClass::Clipboard.quic_stream_priority() {
        send.set_priority(priority).map_err(|err| {
            TransportError::ClipboardStream(format!("failed to set Clipboard priority: {err}"))
        })?;
    }
    Ok(())
}

/// Owned handle for accepting a client-initiated bidirectional QUIC clipboard stream
/// concurrently with host video streaming.
#[derive(Clone)]
pub struct ClipboardChannelAcceptor {
    connection: quinn::Connection,
}

impl fmt::Debug for ClipboardChannelAcceptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardChannelAcceptor")
            .field("remote_addr", &self.connection.remote_address())
            .finish()
    }
}

impl ClipboardChannelAcceptor {
    pub(crate) const fn new(connection: quinn::Connection) -> Self {
        Self { connection }
    }

    /// Waits for the client to open the dedicated bidirectional QUIC clipboard stream.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::SessionEnded`] if the peer closes the connection cleanly, or
    /// [`TransportError::ClipboardStream`] if stream setup or preamble validation fails.
    pub async fn accept(self) -> Result<ClipboardChannel, TransportError> {
        accept_clipboard_stream(&self.connection).await
    }
}

pub(crate) async fn open_clipboard_stream(
    connection: &quinn::Connection,
) -> Result<ClipboardChannel, TransportError> {
    let (mut send, recv) = connection
        .open_bi()
        .await
        .map_err(|err| TransportError::ClipboardStream(err.to_string()))?;
    apply_clipboard_stream_priority(&send)?;
    send.write_all(&CLIPBOARD_STREAM_PREAMBLE)
        .await
        .map_err(|err| {
            TransportError::ClipboardStream(format!(
                "failed to write clipboard stream preamble: {err}"
            ))
        })?;
    Ok(ClipboardChannel::new(send, recv))
}

pub(crate) async fn accept_clipboard_stream(
    connection: &quinn::Connection,
) -> Result<ClipboardChannel, TransportError> {
    let (send, mut recv) = connection
        .accept_bi()
        .await
        .map_err(map_clipboard_connection_error)?;
    apply_clipboard_stream_priority(&send)?;
    let mut preamble = [0u8; 4];
    recv.read_exact(&mut preamble)
        .await
        .map_err(|err| match err {
            quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(conn_err)) => {
                map_clipboard_connection_error(conn_err)
            }
            quinn::ReadExactError::FinishedEarly(_) => TransportError::SessionEnded(
                "clipboard stream closed before preamble completed".to_string(),
            ),
            quinn::ReadExactError::ReadError(other) => TransportError::ClipboardStream(format!(
                "failed to read clipboard stream preamble: {other}"
            )),
        })?;
    if preamble != CLIPBOARD_STREAM_PREAMBLE {
        return Err(TransportError::ClipboardStream(
            "unexpected clipboard stream preamble bytes".to_string(),
        ));
    }
    Ok(ClipboardChannel::new(send, recv))
}

const fn validate_clipboard_payload_len(payload_len: usize) -> Result<(), TransportError> {
    if payload_len == 0 {
        return Err(TransportError::Protocol(ProtocolError::EmptyPayload));
    }
    if payload_len > MAX_CLIPBOARD_MESSAGE_BYTES {
        return Err(TransportError::Protocol(ProtocolError::FrameTooLarge {
            len: payload_len,
            max_len: MAX_CLIPBOARD_MESSAGE_BYTES,
        }));
    }
    Ok(())
}

fn map_clipboard_connection_error(err: quinn::ConnectionError) -> TransportError {
    match err {
        quinn::ConnectionError::ApplicationClosed(close) => {
            let reason = String::from_utf8_lossy(&close.reason);
            if reason.is_empty() {
                TransportError::SessionEnded("connection closed by peer".to_string())
            } else {
                TransportError::SessionEnded(reason.into_owned())
            }
        }
        quinn::ConnectionError::LocallyClosed => {
            TransportError::SessionEnded("connection closed locally".to_string())
        }
        other => TransportError::ClipboardStream(other.to_string()),
    }
}

fn map_clipboard_read_error(err: quinn::ReadError) -> TransportError {
    match err {
        quinn::ReadError::ConnectionLost(conn_err) => map_clipboard_connection_error(conn_err),
        other => {
            TransportError::ClipboardStream(format!("failed to read clipboard stream: {other}"))
        }
    }
}
