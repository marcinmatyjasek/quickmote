//! Loopback transport experiment with synthetic encoded frame sizes and a bounded link queue.
//!
//! `cargo run --release -p quickmote-transport --example motion_link -- 40 16 240`
//! sets the forward rate (Mbps), queue depth (full packets), and frame count.
//! Optional fourth and fifth arguments set the base RTT in milliseconds (default 25)
//! and enable deterministic loss (1 drops fragments 0 and 2 on frames 5, 15, 25, …,
//! 0 disables injection). The affected frames use the impairment sender.
//! The default 25 ms base RTT, 60 Hz source, 22 KB deltas and 60 KB scene changes
//! exercise the production QUIC sender, FEC, NACK and reassembler. Payloads
//! are synthetic. This measures transport only, without ABR, codecs or display.
//! Use repeated runs for comparison. Wall-clock results depend on scheduling.

use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
use quickmote_protocol::{
    DropReason, FeatureFlags, FrameReassemblerConfig, NegotiationOffer, ProtocolVersion,
};
use quickmote_transport::{
    ClientConnectConfig, ClientRecvEvent, ClientVideoSession, HostControlEvent, HostStreamConfig,
    ImpairedDatagramShaper, NetworkImpairmentConfig, NetworkPolicy, QuicVideoServer, TrustPolicy,
    VideoStreamParams,
};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const LOCAL: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));

fn inject_loss(seq: u64, enabled: bool) -> bool {
    enabled && seq % 10 == 5
}

fn relay(
    sock: UdpSocket,
    server: SocketAddr,
    rate: u64,
    capacity: u64,
    delay: Duration,
    stop: Arc<AtomicBool>,
) -> usize {
    sock.set_nonblocking(true).unwrap();
    // Queue service time models the bottleneck. Propagation delay is
    // separate and return traffic experiences only the propagation delay.
    let queue_limit = Duration::from_nanos(capacity * 1_200 * 8_000 / rate);
    let mut client = None;
    let mut queue = VecDeque::<(Instant, Vec<u8>)>::new();
    let mut feedback = VecDeque::<(Instant, Vec<u8>)>::new();
    let mut free = Instant::now();
    let mut losses = 0;
    let mut buf = [0; 1600];
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        for (q, dst) in [(&mut queue, client), (&mut feedback, Some(server))] {
            while q.front().is_some_and(|(due, _)| *due <= now) {
                let (_, bytes) = q.pop_front().unwrap();
                sock.send_to(&bytes, dst.unwrap()).unwrap();
            }
        }
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) if addr == server => {
                let end = free.max(now) + Duration::from_nanos(n as u64 * 8_000 / rate);
                if end - now > queue_limit {
                    losses += 1;
                } else {
                    free = end;
                    queue.push_back((end + delay, buf[..n].to_vec()));
                }
            }
            Ok((n, addr)) => {
                client = Some(addr);
                feedback.push_back((now + delay, buf[..n].to_vec()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_micros(75))
            }
            Err(e) => panic!("{e}"),
        }
    }
    losses
}

#[tokio::main(worker_threads = 4)]
async fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|arg| arg.parse::<u64>().unwrap());
    let rate = args.next().unwrap_or(40);
    let capacity = args.next().unwrap_or(16);
    let count = args.next().unwrap_or(240);
    let rtt_ms = args.next().unwrap_or(25);
    let loss = args.next().unwrap_or(0);
    assert!(rtt_ms <= 500 && loss <= 1);
    let loss_enabled = loss == 1;
    let delay = Duration::from_micros(rtt_ms * 500);
    assert!((1..=10_000).contains(&rate) && (1..=10_000).contains(&capacity));
    assert!((2..=360_000).contains(&count) && args.next().is_none());
    let offer = NegotiationOffer {
        min_version: ProtocolVersion::CURRENT,
        max_version: ProtocolVersion::CURRENT,
        features: FeatureFlags::VIDEO_HEVC
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::VIDEO_FEC),
        codecs: vec![Codec::Hevc],
        app_version: "0.1.0".into(),
    };
    let network_policy = NetworkPolicy::TailscaleOrLoopback;
    let server = QuicVideoServer::bind(
        LOCAL,
        HostStreamConfig {
            offer: offer.clone(),
            network_policy,
            video: VideoStreamParams {
                width: 1920,
                height: 1200,
                fps: 60,
                encoder_backend: EncoderBackendKind::Fake,
                hardware_accelerated: false,
            },
        },
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    let sock = UdpSocket::bind(LOCAL).unwrap();
    let proxy = sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let quit = stop.clone();
    let thread = std::thread::spawn(move || relay(sock, addr, rate, capacity, delay, quit));
    let connect = async {
        tokio::try_join!(
            server.accept_session(),
            ClientVideoSession::connect(
                proxy,
                ClientConnectConfig {
                    offer,
                    preferred_width: 1920,
                    preferred_height: 1200,
                    preferred_fps: 60,
                    network_policy,
                    trust_policy: TrustPolicy::PinnedFingerprint(server.fingerprint()),
                    reassembler: FrameReassemblerConfig::low_latency(),
                }
            )
        )
    };
    let (mut host, mut client) = tokio::time::timeout(Duration::from_secs(5), connect)
        .await
        .expect("loopback handshake timed out")
        .unwrap();
    let mut ctrl = host.take_control_session().unwrap();
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    let force = Arc::clone(&keyframe_requested);
    let controller = tokio::spawn(async move {
        while let Ok(event) = ctrl.handle_control_once().await {
            if matches!(event, HostControlEvent::KeyframeRequested { .. }) {
                force.store(true, Ordering::Relaxed);
            }
        }
    });
    let started = Instant::now();
    let duration = Duration::from_micros(count * 1_000_000 / 60);
    let sender = async {
        let mut keys = 0;
        let mut shaper =
            ImpairedDatagramShaper::new(NetworkImpairmentConfig::partial_frame_loss(vec![0, 2]))
                .unwrap();
        for seq in 0..count {
            let at = seq * 1_000_000 / 60;
            tokio::time::sleep_until((started + Duration::from_micros(at)).into()).await;
            let is_keyframe = keyframe_requested.swap(false, Ordering::Relaxed) || seq % 120 == 0;
            keys += usize::from(is_keyframe);
            let size = if is_keyframe || seq % 30 == 15 {
                60_000
            } else {
                22_000
            };
            let packet = EncodedPacket {
                sequence: seq,
                codec: Codec::Hevc,
                backend: EncoderBackendKind::Fake,
                is_keyframe,
                capture_start_us: at,
                capture_done_us: at,
                encode_start_us: at,
                encode_done_us: at + 6790,
                payload: vec![seq as u8; size],
            };
            if inject_loss(seq, loss_enabled) {
                host.send_video_packet_impaired(&packet, &mut shaper)
                    .await
                    .unwrap();
            } else {
                host.send_video_packet_paced(&packet).await.unwrap();
            }
        }
        keys
    };
    let receiver = async {
        let mut last = None;
        let mut first_ms = None;
        let mut gaps = vec![];
        let mut repair_age_ms = Vec::new();
        let mut ages = Vec::new();
        let mut net = 0;
        let mut dep = 0;
        let mut prev = None;
        let deadline = started + duration + Duration::from_millis(450);
        while let Ok(event) =
            tokio::time::timeout_at(deadline.into(), client.recv_next_frame()).await
        {
            let ClientRecvEvent::Frame { frame, dropped, .. } = event.unwrap() else {
                panic!("unexpected session end");
            };
            let now = Instant::now();
            assert!(frame.is_keyframe || prev == Some(frame.sequence));
            prev = Some(frame.sequence + 1);
            // Capture and receipt share this benchmark's monotonic clock.
            let age = now
                .duration_since(started + Duration::from_micros(frame.capture_start_us))
                .as_secs_f64()
                * 1000.0;
            ages.push(age);
            if inject_loss(frame.sequence, loss_enabled) {
                repair_age_ms.push(age);
            }
            for (_, reason) in dropped {
                match reason {
                    DropReason::IncompleteFrame => net += 1,
                    DropReason::AwaitingKeyframe | DropReason::StaleGopJump => dep += 1,
                    DropReason::DuplicateOrLate => {}
                }
            }
            if let Some(previous) = last.replace(now) {
                gaps.push(now.duration_since(previous).as_secs_f64() * 1_000.0);
            } else {
                first_ms = Some(now.duration_since(started).as_secs_f64() * 1_000.0);
            }
            if frame.sequence + 1 == count {
                break;
            }
        }
        let delivered = gaps.len() + usize::from(last.is_some());
        let elapsed = last.unwrap_or(started).duration_since(started);
        // A freeze that lasts until the end never registers a subsequent
        // arrival. Include it in the stall count and longest interruption,
        // keeping percentiles restricted to observed inter-frame gaps.
        let tail_ms = duration.saturating_sub(elapsed).as_secs_f64() * 1_000.0;
        gaps.sort_unstable_by(f64::total_cmp);
        ages.sort_unstable_by(f64::total_cmp);
        repair_age_ms.sort_unstable_by(f64::total_cmp);
        let percentile = |samples: &[f64], p: usize| {
            if samples.is_empty() {
                return f64::NAN;
            }
            samples[(samples.len() * p).div_ceil(100) - 1]
        };
        let longest_ms = tail_ms.max(percentile(&gaps, 100));
        let stalls = gaps.iter().filter(|&&gap| gap > 100.0).count() + usize::from(tail_ms > 100.0);
        println!("age_p95_ms={:.1}", percentile(&ages, 95));
        if loss_enabled {
            println!(
                "injected_received={}/{} injected_age_p50_ms={:.1}",
                repair_age_ms.len(),
                (count + 4) / 10,
                percentile(&repair_age_ms, 50)
            );
        }
        println!(
            "received={delivered}/{count} fps={:.1} first_ms={:.1} p95_ms={:.1} p99_ms={:.1} \
             longest_ms={longest_ms:.1} tail_ms={tail_ms:.1} stalls={stalls} \
             net={net} dep={dep} nack={}/{} fec={} rtt_ms={:.1}",
            delivered as f64 / duration.max(elapsed).as_secs_f64(),
            first_ms.unwrap_or(f64::NAN),
            percentile(&gaps, 95),
            percentile(&gaps, 99),
            client.nack_recovered_frames(),
            client.nack_requests_sent(),
            client.fec_recovered_frames(),
            client.rtt().as_secs_f64() * 1_000.0
        );
    };
    let (keys, ()) = tokio::time::timeout(duration + Duration::from_secs(5), async {
        tokio::join!(sender, receiver)
    })
    .await
    .expect("motion replay timed out");
    controller.abort();
    stop.store(true, Ordering::Relaxed);
    println!(
        "link_mbps={rate} queue_packets={capacity} lost={} keyframes={keys}",
        thread.join().unwrap()
    );
}
