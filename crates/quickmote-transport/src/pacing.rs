//! Smooth video bursts when the path drops packets despite a healthy local send queue.

use std::time::{Duration, Instant};

const BURST_INTERVAL: Duration = Duration::from_millis(2);
const INITIAL_BURST: usize = 8;
const LOSS_CLUSTER: Duration = Duration::from_millis(250);
const CLEAN_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) struct VideoPacer {
    max_bursts: usize,
    last_lost_packets: u64,
    last_loss: Option<Instant>,
    last_burst_loss: Option<Instant>,
}

impl VideoPacer {
    pub(crate) fn new(fps: u32) -> Self {
        // Leave at least one timer interval before the next frame. Cap the
        // spread at 14 ms even for low frame rates and very large IDRs.
        let frame_ms = 1_000 / fps.max(1);
        let max_bursts = (frame_ms / BURST_INTERVAL.as_millis() as u32).clamp(1, 8);
        Self {
            max_bursts: max_bursts as usize,
            last_lost_packets: 0,
            last_loss: None,
            last_burst_loss: None,
        }
    }

    pub(crate) fn begin_frame(
        &mut self,
        now: Instant,
        lost_packets: u64,
        count: usize,
    ) -> Option<FrameSchedule> {
        if lost_packets > self.last_lost_packets {
            // Isolated one- or two-packet losses can already be covered by
            // interleaved FEC. React to larger bursts or repeated losses.
            let repeated = self
                .last_loss
                .is_some_and(|at| now.saturating_duration_since(at) <= LOSS_CLUSTER);
            if lost_packets - self.last_lost_packets > 2 || repeated {
                self.last_burst_loss = Some(now);
            }
            self.last_loss = Some(now);
            self.last_lost_packets = lost_packets;
        }
        // Probe larger bursts gradually. A cumulative QUIC loss counter
        // must never keep a recovered connection paced indefinitely.
        let clean_intervals = now
            .saturating_duration_since(self.last_burst_loss?)
            .as_secs()
            / CLEAN_INTERVAL.as_secs();
        if clean_intervals >= 3 {
            return None;
        }
        let burst = (INITIAL_BURST << clean_intervals).max(count.div_ceil(self.max_bursts));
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
            let plan = pacer.begin_frame(now, 12, fragments.len());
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
        assert!(pacer.begin_frame(start, 0, 500).is_none());
        assert!(pacer.begin_frame(start, 12, 8).is_none());
        assert!(pacer.begin_frame(start, 12, 24).is_some());
        assert!(pacer.begin_frame(start + CLEAN_INTERVAL, 12, 16).is_none());
        assert!(pacer.begin_frame(start + CLEAN_INTERVAL, 12, 17).is_some());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL * 2, 12, 32)
            .is_none());
        assert!(pacer
            .begin_frame(start + CLEAN_INTERVAL * 2, 12, 33)
            .is_some());
        let recovered = start + CLEAN_INTERVAL * 3;
        assert!(pacer.begin_frame(recovered, 12, 500).is_none());
        assert!(pacer.begin_frame(recovered, 15, 24).is_some());
    }

    #[test]
    fn repeated_small_losses_trigger_pacing_but_isolated_loss_does_not() {
        let start = Instant::now();
        let mut pacer = VideoPacer::new(60);
        assert!(pacer.begin_frame(start, 2, 70).is_none());
        let later = start + Duration::from_secs(1);
        assert!(pacer.begin_frame(later, 3, 70).is_none());
        assert!(pacer
            .begin_frame(later + Duration::from_millis(25), 4, 70)
            .is_some());
    }

    #[test]
    fn burst_deadlines_stay_inside_one_frame_at_high_refresh_rates() {
        let start = Instant::now();
        for fps in [30, 60, 90, 120, 144, 240] {
            let mut pacer = VideoPacer::new(fps);
            let plan = pacer.begin_frame(start, 10, 1_501).unwrap();
            let deadlines: Vec<_> = (1..1_501).filter_map(|i| plan.deadline_after(i)).collect();
            assert!(!deadlines.is_empty());
            assert!(deadlines.len() <= 7);
            assert!(deadlines.last().unwrap().duration_since(start) < Duration::from_secs(1) / fps);
        }
    }
}
