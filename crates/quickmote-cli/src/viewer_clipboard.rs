//! Private, session-scoped clipboard pipe for the GTK viewer. Only created after
//! the host grants clipboard access. Keep clipboard traffic off the input pipe.
use std::process::Command;

pub(crate) struct ViewerClipboard {
    #[cfg(target_os = "linux")]
    socket: std::os::unix::net::UnixStream,
}

impl ViewerClipboard {
    pub(crate) fn attach(self, cmd: &mut Command) {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;

            cmd.env(
                "QUICKMOTE_CLIPBOARD_FD",
                self.socket.as_raw_fd().to_string(),
            );
            // SAFETY: the closure owns the socket until spawn. Only the forked
            // viewer clears its close-on-exec flag, using async-signal-safe fcntl.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(self.socket.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = cmd;
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn start(
        channel: quickmote_transport::ClipboardChannel,
        origin_id: u64,
    ) -> std::io::Result<(Self, tokio::task::JoinHandle<()>)> {
        use quickmote_protocol::{ClipboardMessage, MAX_CLIPBOARD_TEXT_BYTES};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (socket, local) = std::os::unix::net::UnixStream::pair()?;
        local.set_nonblocking(true)?;
        let local = tokio::net::UnixStream::from_std(local)?;
        let task = tokio::spawn(async move {
            let (mut reader, mut writer) = local.into_split();
            let (mut sender, mut receiver) = channel.into_split();
            // Keep each read alive across events in the opposite direction,
            // including partial length prefixes and large clipboard updates.
            let outbound = async {
                let mut seq = 0u64;
                while let Ok(size) = reader.read_u32().await {
                    if size == 0 || size as usize > MAX_CLIPBOARD_TEXT_BYTES {
                        break;
                    }
                    let mut bytes = vec![0; size as usize];
                    if reader.read_exact(&mut bytes).await.is_err() {
                        break;
                    }
                    let Ok(text) = String::from_utf8(bytes) else {
                        break;
                    };
                    if text.contains('\0') {
                        continue;
                    }
                    seq += 1;
                    if sender.send_text_update(seq, origin_id, text).await.is_err() {
                        break;
                    }
                }
            };
            let inbound = async {
                let mut last_seq = None;
                while let Ok(ClipboardMessage::TextUpdate {
                    origin_id: peer,
                    text,
                    seq,
                }) = receiver.recv_message().await
                {
                    if peer == origin_id || text.is_empty() || text.contains('\0') {
                        continue;
                    }
                    if last_seq.is_some_and(|last| seq <= last) {
                        continue;
                    }
                    last_seq = Some(seq);
                    if writer.write_u32(text.len() as u32).await.is_err()
                        || writer.write_all(text.as_bytes()).await.is_err()
                    {
                        break;
                    }
                }
            };
            tokio::select! {
                () = outbound => {}
                () = inbound => {}
            }
        });
        Ok((Self { socket }, task))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use quickmote_media::EncoderBackendKind;
    use quickmote_protocol::{ClipboardMessage, FeatureFlags, FrameReassemblerConfig};
    use quickmote_transport::{
        ClientConnectConfig, ClientVideoSession, HostStreamConfig, NetworkPolicy, QuicVideoServer,
        TrustPolicy, VideoStreamParams,
    };
    use std::time::Duration;

    #[tokio::test]
    async fn private_viewer_socket_round_trips_text_over_quic_and_exits_with_child() {
        let mut offer = crate::runner::negotiation_offer(true);
        offer.features = offer.features.union(FeatureFlags::CLIPBOARD_TEXT);
        let server = QuicVideoServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            HostStreamConfig {
                offer: offer.clone(),
                video: VideoStreamParams {
                    width: 64,
                    height: 64,
                    fps: 60,
                    encoder_backend: EncoderBackendKind::Fake,
                    hardware_accelerated: false,
                },
                network_policy: NetworkPolicy::TailscaleOrLoopback,
            },
        )
        .unwrap();
        let (host, client) = tokio::try_join!(
            server.accept_session(),
            ClientVideoSession::connect(
                server.local_addr().unwrap(),
                ClientConnectConfig {
                    offer,
                    preferred_width: 64,
                    preferred_height: 64,
                    preferred_fps: 60,
                    network_policy: NetworkPolicy::TailscaleOrLoopback,
                    trust_policy: TrustPolicy::PinnedFingerprint(server.fingerprint()),
                    reassembler: FrameReassemblerConfig::low_latency(),
                }
            ),
        )
        .unwrap();
        let (mut peer, channel) = tokio::try_join!(
            host.accept_clipboard_channel(),
            client.open_clipboard_channel()
        )
        .unwrap();
        let (bridge, task) = ViewerClipboard::start(channel, 1).unwrap();
        let mut cmd = Command::new("python3");
        bridge.attach(&mut cmd);
        // Keep a partial outbound length prefix pending while the peer writes.
        cmd.args([
            "-c",
            r#"
import os, socket
s = socket.socket(fileno=int(os.environ['QUICKMOTE_CLIPBOARD_FD']))
s.settimeout(3)
s.sendall(bytes(2))
with s.makefile('rb') as stream:
    length = int.from_bytes(stream.read(4), 'big')
    assert stream.read(length).decode() == 'Zażółć'
    length = int.from_bytes(stream.read(4), 'big')
    assert stream.read(length).decode() == 'Updated'
    data = 'Gęślą'.encode()
    s.sendall(len(data).to_bytes(2, 'big') + data)
"#,
        ]);
        let mut child = cmd.spawn().unwrap();
        drop(cmd);
        peer.send_text_update(1, 1, "echo").await.unwrap();
        peer.send_text_update(2, 2, "Zażółć").await.unwrap();
        peer.send_text_update(1, 2, "stale").await.unwrap();
        peer.send_text_update(2, 2, "duplicate").await.unwrap();
        peer.send_text_update(3, 2, "Updated").await.unwrap();
        let msg = tokio::time::timeout(Duration::from_secs(5), peer.recv_message())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            msg,
            ClipboardMessage::TextUpdate {
                seq: 1,
                origin_id: 1,
                text: "Gęślą".into(),
            }
        );
        assert!(child.wait().unwrap().success());
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }
}
