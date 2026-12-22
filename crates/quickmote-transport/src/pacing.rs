//! Smooth opening video bursts and back off after loss even when the local send queue is empty.

use std::time::{Duration, Instant};

const BURST_INTERVAL: Duration = Duration::from_millis(2);
const INITIAL_BURST: usize = 8;
const RECOVERY_BURST: usize = 6;
const LARGE_FRAME_PACKETS: usize = 4 * INITIAL_BURST;
const LARGE_KEYFRAME_PACKETS: usize = 8 * INITIAL_BURST;
const LARGE_FRAME_MAX_BURSTS: u8 = 15;
const STARTUP_MIN_RTT: Duration = Duration::from_millis(4);
const LOSS_CLUSTER: Duration = Duration::from_millis(250);
const CLEAN_INTERVAL: Duration = Duration::from_secs(5);

// Give paced bursts and normal Wi-Fi/WAN jitter (8-10 ms at 20-30 ms RTT)
// half an RTT before treating a gap as loss, bounded to 8..=20 ms.
pub(crate) fn nack_grace_us(rtt_us: u64) -> u64 {
    (rtt_us / 2).clamp(8_000, 20_000)
}

#[derive(Clone, Copy)]
enum Phase {
    Opening(Instant),
    Recovering { since: Instant, clustered: bool },
}

pub(crate) struct VideoPacer {
    phase: Option<Phase>,
    max_bursts: u8,
    large_frame_max_bursts: u8,
    last_lost_packets: u64,
    last_nack_count: u64,
    last_loss: Option<Instant>,
}

impl VideoPacer {
    pub(crate) fn new(fps: u32) -> Self {
        // Leave at least one timer interval before the next normal frame.
        // Allow large keyframes (IDRs) to spread over up to 15 bursts (28 ms)
        // so 120-180 KB frames do not blast huge salvos into shallow queues.
        let frame_ms = 1_000 / fps.max(1);
        let max_bursts = (frame_ms / BURST_INTERVAL.as_millis() as u32).clamp(1, 8) as u8;
        let large_frame_max_bursts = max_bursts.max(LARGE_FRAME_MAX_BURSTS);
        Self {
            phase: None,
            max_bursts,
            large_frame_max_bursts,
            last_lost_packets: 0,
            last_nack_count: 0,
            last_loss: None,
        }
    }

    pub(crate) fn begin_frame(
        &mut self,
        now: Instant,
        lost_packets: u64,
        nack_count: u64,
        count: usize,
        rtt: Duration,
    ) -> Option<FrameSchedule> {
        let loss_delta = lost_packets.saturating_sub(self.last_lost_packets);
        let nack_delta = nack_count.saturating_sub(self.last_nack_count);
        if loss_delta > 0 || nack_delta > 0 {
            // Isolated one- or two-packet QUIC losses can already be covered by
            // interleaved FEC. React to larger bursts, repeated losses, or any
            // client NACK feedback indicating unrecovered loss or path stress.
            let repeated = self
                .last_loss
                .is_some_and(|at| now.saturating_duration_since(at) <= LOSS_CLUSTER);
            if loss_delta > 2 || nack_delta > 0 || repeated {
                self.phase = Some(Phase::Recovering {
                    since: now,
                    clustered: repeated || nack_delta > 1,
                });
            }
            self.last_loss = Some(now);
            self.last_lost_packets = lost_packets;
            self.last_nack_count = nack_count;
        }
        let target = match *self.phase.get_or_insert(Phase::Opening(now)) {
            Phase::Recovering { since, clustered } => {
                // Leave room for repairs after repeated losses. Probe larger
                // bursts gradually and return to native pacing after 15 s.
                let clean = now.saturating_duration_since(since);
                let steps = clean.as_secs() / CLEAN_INTERVAL.as_secs();
                if steps >= 3 {
                    return None;
                }
                if clustered && clean <= LOSS_CLUSTER {
                    RECOVERY_BURST
                } else {
                    INITIAL_BURST << steps
                }
            }
            Phase::Opening(start) => {
                // The first large frame can overflow a remote queue before
                // feedback arrives. Grow by a recoverable pair of packets
                // every two RTTs. Avoid compounding a probe on scene cuts.
                let probe_ms = (rtt.as_millis() * 2).clamp(32, 80);
                let step = now.saturating_duration_since(start).as_millis() / probe_ms;
                if rtt < STARTUP_MIN_RTT || step >= 8 {
                    return None;
                }
                if count > LARGE_FRAME_PACKETS {
                    INITIAL_BURST
                } else {
                    RECOVERY_BURST + 2 * step as usize
                }
            }
        };
        let effective_max_bursts = if count > LARGE_KEYFRAME_PACKETS {
            self.large_frame_max_bursts
        } else {
            self.max_bursts
        };
        let burst = target.max(count.div_ceil(usize::from(effective_max_bursts)));
        (count > burst).then_some(FrameSchedule { start: now, burst })
    }
}

pub(crate) struct FrameSchedule {
    start: Instant,
    burst: usize,
}

impl FrameSchedule {
    // Absolute deadlines avoid accumulating one timer overshoot per batch.
    pub(crate) fn deadline_after(&self, sent: usize) -> Option<Instant> {
        (sent != 0 && sent.is_multiple_of(self.burst))
            .then(|| self.start + BURST_INTERVAL * (sent / self.burst) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{effective_reassembly_age_us, TAILSCALE_SAFE_DATAGRAM_BYTES};
    use quickmote_media::{Codec, EncodedPacket, EncoderBackendKind};
    use quickmote_protocol::{
        fragment_encoded_packet_with_fec, FrameReassembler, FrameReassemblerConfig,
    };

    #[test]
    fn first_large_keyframe_survives_a_shallow_link_before_loss_feedback() {
        let start = Instant::now();
        let rtt = Duration::from_millis(8);
        let mut pacer = VideoPacer::new(60);
        // Replay the same 63 datagrams with and without a send schedule.
        // At 40 Mbps a full packet takes 240 us to leave the 12-packet queue.
        let replay = |schedule: Option<FrameSchedule>| {
            let mut now = start;
            let mut free = start;
            let mut losses = 0;
            for i in 0..63 {
                if let Some(deadline) = schedule.as_ref().and_then(|p| p.deadline_after(i)) {
                    now = deadline;
                }
                let end = free.max(now) + Duration::from_micros(240);
                if end - now > Duration::from_micros(12 * 240) {
                    losses += 1;
                } else {
                    free = end;
                }
            }
            assert!(now - start < Duration::from_secs(1) / 60);
            losses
        };
        let before = replay(None);
        let after = replay(pacer.begin_frame(start, 0, 0, 63, rtt));
        println!("Opening burst (40 Mbps, 12 packets): {before} unpaced vs {after} paced losses");
        assert_eq!((before, after), (51, 0));
        assert!(pacer
            .begin_frame(start + Duration::from_secs(1), 0, 0, 63, rtt)
            .is_none());
    }

    #[test]
    fn pacing_probes_gradually_and_reserves_room_for_repairs_after_clustered_loss() {
        let start = Instant::now();
        let rtt = Duration::from_millis(25);
        let mut pacer = VideoPacer::new(60);
        let mut burst = |ms, lost, count| {
            pacer
                .begin_frame(start + Duration::from_millis(ms), lost, 0, count, rtt)
                .map(|s| s.burst)
        };
        assert_eq!(burst(0, 0, 6), None);
        assert_eq!(burst(10, 0, 24), Some(6));
        assert_eq!(burst(50, 0, 24), Some(8));
        assert_eq!(burst(100, 0, 24), Some(10));
        assert_eq!(burst(120, 0, 63), Some(8));
        assert_eq!(burst(400, 0, 24), None);
        assert_eq!(burst(410, 3, 24), Some(8));
        assert_eq!(burst(450, 4, 24), Some(6));
        assert_eq!(burst(701, 4, 24), Some(8));
        assert_eq!(burst(15_450, 4, 24), None);
    }

    #[test]
    fn low_rtt_hole_recovers_before_next_frame_without_nacking_reordering() {
        let packet = EncodedPacket {
            sequence: 0,
            codec: Codec::Hevc,
            backend: EncoderBackendKind::Fake,
            is_keyframe: true,
            capture_start_us: 0,
            capture_done_us: 0,
            encode_start_us: 0,
            encode_done_us: 0,
            payload: vec![42; 22_000],
        };
        let fragments =
            fragment_encoded_packet_with_fec(&packet, TAILSCALE_SAFE_DATAGRAM_BYTES).unwrap();
        let mut rx = FrameReassembler::new(FrameReassemblerConfig::low_latency());
        let rtt = 8_290;
        let grace = nack_grace_us(rtt);
        assert_eq!(nack_grace_us(0), 8_000);
        assert_eq!(nack_grace_us(16_000), 8_000);
        assert_eq!(nack_grace_us(28_000), 14_000);
        assert_eq!(nack_grace_us(40_000), 20_000);
        assert_eq!(nack_grace_us(100_000), 20_000);
        for (i, data) in fragments.iter().enumerate() {
            if !matches!(i, 0 | 2) {
                rx.push_datagram(data, 0).unwrap();
            }
        }
        assert!(rx.collect_nacks_with_rtt(1_000, grace, rtt).is_empty());
        let due = rx.next_nack_delay_with_rtt_us(0, grace, rtt).unwrap();
        let old_due = rx.next_nack_delay_with_rtt_us(0, 10_000, rtt).unwrap();
        println!(
            "Fragment repair (8.29 ms RTT): {} vs {} us including one RTT",
            old_due + rtt,
            due + rtt
        );
        assert!(old_due + rtt > 16_666);
        assert!(due + rtt < 16_666, "repair took {} us", due + rtt);
        let nacks = rx.collect_nacks_with_rtt(due, grace, rtt);
        assert_eq!(nacks.len(), 1);
        assert_eq!(nacks[0].missing_fragments, [0, 2]);
        assert!(rx
            .collect_nacks_with_rtt(due + 1_000, grace, rtt)
            .is_empty());
        let out = rx.push_datagram(&fragments[0], due + rtt).unwrap();
        assert_eq!(out.ready_frames[0].payload, packet.payload);
        assert_eq!(rx.dependency_drops(), 0);
    }

    #[test]
    fn motion_after_burst_loss_keeps_frames_in_order_on_a_shallow_link() {
        // Replay the sender after QUIC has reported a burst loss. The local
        // send buffer is empty, but the path can only queue 16 MTU-sized packets.
        let rtt = Duration::from_millis(25);
        let mut pacer = VideoPacer::new(60);
        let mut rx = FrameReassembler::new(FrameReassemblerConfig {
            max_frame_age_us: effective_reassembly_age_us(60_000, rtt),
            ..FrameReassemblerConfig::low_latency()
        });
        let start = Instant::now();
        let mut free = start;
        let mut delivered = Vec::new();
        let mut losses = 0;
        let mut last_us = None;
        let mut max_gap_us = 0;
        for seq in 0..120 {
            let at = seq * 1_000_000 / 60;
            let size = if seq % 30 == 0 { 60_000 } else { 22_000 };
            let packet = EncodedPacket {
                sequence: seq,
                codec: Codec::Hevc,
                backend: EncoderBackendKind::Fake,
                is_keyframe: seq == 0,
                capture_start_us: at,
                capture_done_us: at,
                encode_start_us: at,
                encode_done_us: at + 6_790,
                payload: vec![seq as u8; size],
            };
            let fragments =
                fragment_encoded_packet_with_fec(&packet, TAILSCALE_SAFE_DATAGRAM_BYTES).unwrap();
            let mut now = start + Duration::from_micros(at);
            let plan = pacer.begin_frame(now, 12, 0, fragments.len(), rtt);
            for (index, fragment) in fragments.iter().enumerate() {
                if let Some(deadline) = plan.as_ref().and_then(|p| p.deadline_after(index)) {
                    now = deadline;
                }
                // Serialization time for a full 1200-byte packet at 40 Mbit/s.
                let end = free.max(now) + Duration::from_micros(240);
                if end - now > Duration::from_micros(16 * 240) {
                    losses += 1;
                    continue;
                }
                free = end;
                let arrival_us = (end - start + rtt / 2).as_micros() as u64;
                let output = rx.push_datagram(fragment, arrival_us).unwrap();
                for frame in output.ready_frames {
                    delivered.push(frame.sequence);
                    if let Some(previous_us) = last_us.replace(arrival_us) {
                        max_gap_us = max_gap_us.max(arrival_us - previous_us);
                    }
                    assert_eq!(frame.payload, packet.payload);
                }
            }
        }
        println!(
            "Motion after loss (25 ms RTT, 40 Mbps, 16 packets): {} frames, {losses} losses, {} dependency drops, max gap {max_gap_us} us",
            delivered.len(),
            rx.dependency_drops()
        );
        assert_eq!(losses, 0);
        assert_eq!(rx.dependency_drops(), 0);
        assert_eq!(delivered, (0..120).collect::<Vec<_>>());
        assert!(max_gap_us < 100_000);
    }

    #[test]
    fn clean_links_small_frames_and_recovered_paths_skip_extra_pacing() {
        let start = Instant::now();
        let mut pacer = VideoPacer::new(60);
        assert!(pacer
            .begin_frame(start, 0, 0, 500, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(start, 12, 0, 8, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(start, 12, 0, 24, Duration::ZERO)
            .is_some());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL, 12, 0, 16, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL, 12, 0, 17, Duration::ZERO)
            .is_some());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL * 2, 12, 0, 32, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL * 2, 12, 0, 33, Duration::ZERO)
            .is_some());
        let recovered = start + CLEAN_INTERVAL * 3;
        assert!(pacer
            .begin_frame(recovered, 12, 0, 500, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(recovered, 15, 0, 24, Duration::ZERO)
            .is_some());
    }

    #[test]
    fn repeated_small_losses_trigger_pacing_but_isolated_loss_does_not() {
        let start = Instant::now();
        let mut pacer = VideoPacer::new(60);
        assert!(pacer
            .begin_frame(start, 2, 0, 70, Duration::ZERO)
            .is_none());
        let later = start + Duration::from_secs(1);
        assert!(pacer
            .begin_frame(later, 3, 0, 70, Duration::ZERO)
            .is_none());
        assert!(pacer
            .begin_frame(later + Duration::from_millis(25), 4, 0, 70, Duration::ZERO)
            .is_some());
    }

    #[test]
    fn nack_feedback_enters_and_maintains_recovering_pacing() {
        let start = Instant::now();
        let rtt = Duration::from_millis(28);
        let mut pacer = VideoPacer::new(60);

        // Advance past the opening phase with zero loss and zero NACKs.
        assert!(pacer
            .begin_frame(start, 0, 0, 24, rtt)
            .is_some());
        let steady = start + Duration::from_secs(1);
        assert!(pacer.begin_frame(steady, 0, 0, 24, rtt).is_none());

        // A single client NACK immediately puts the pacer into Recovering (8-packet bursts).
        let after_first_nack = pacer
            .begin_frame(steady + Duration::from_millis(16), 0, 1, 24, rtt)
            .expect("client NACK must trigger recovery pacing");
        assert_eq!(after_first_nack.burst, INITIAL_BURST);

        // A second NACK within LOSS_CLUSTER tightens bursts to RECOVERY_BURST (6 packets).
        let after_clustered_nack = pacer
            .begin_frame(steady + Duration::from_millis(100), 0, 2, 24, rtt)
            .expect("clustered NACK must tighten recovery pacing");
        assert_eq!(after_clustered_nack.burst, RECOVERY_BURST);

        // After 15 seconds without further loss or NACKs, native pacing resumes.
        assert!(pacer
            .begin_frame(
                steady + Duration::from_millis(100) + CLEAN_INTERVAL * 3,
                0,
                2,
                24,
                rtt,
            )
            .is_none());
    }

    #[test]
    fn large_keyframe_spreads_across_more_bursts_within_30ms_while_normal_frames_stay_snappy() {
        let start = Instant::now();
        let rtt = Duration::from_millis(28);
        let mut pacer = VideoPacer::new(60);

        // 150-packet (~170 KB) IDR keyframe spreads across up to 15 bursts (<= 28 ms total)
        // with <= 10 packets per burst instead of blasting 19-packet salvos.
        let idr_plan = pacer
            .begin_frame(start, 0, 0, 150, rtt)
            .expect("opening IDR must be paced");
        assert_eq!(idr_plan.burst, 10);
        let idr_deadlines: Vec<_> = (1..150)
            .filter_map(|i| idr_plan.deadline_after(i))
            .collect();
        assert_eq!(idr_deadlines.len(), 14);
        assert_eq!(
            idr_deadlines.last().unwrap().duration_since(start),
            Duration::from_millis(28)
        );

        // Normal-sized delta frames stay strictly within one frame interval across refresh rates.
        for fps in [30, 60, 90, 120, 144, 240] {
            let mut fps_pacer = VideoPacer::new(fps);
            let plan = fps_pacer
                .begin_frame(start, 10, 0, LARGE_FRAME_PACKETS, Duration::ZERO)
                .unwrap();
            let deadlines: Vec<_> = (1..LARGE_FRAME_PACKETS)
                .filter_map(|i| plan.deadline_after(i))
                .collect();
            assert!(!deadlines.is_empty());
            assert!(deadlines.len() <= 7);
            assert!(
                deadlines.last().unwrap().duration_since(start) < Duration::from_secs(1) / fps
            );
        }
    }
}
