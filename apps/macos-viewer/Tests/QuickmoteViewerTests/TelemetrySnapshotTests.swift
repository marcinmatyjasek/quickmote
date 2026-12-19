import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class TelemetrySnapshotTests: XCTestCase {
    func testDecodesFullJsonSchema() throws {
        let json = """
        {
          "width": 1920,
          "height": 1080,
          "fps": 59.94,
          "codec": "H.264",
          "decoder_backend": "VideoToolbox",
          "hardware_accelerated": true,
          "bitrate_kbps": 8450.5,
          "network_path": "direct (LAN)",
          "rtt_ms": 2.4,
          "dropped_frames": 1,
          "capture_p50_ms": 3.2,
          "encode_p50_ms": 4.1,
          "decode_p50_ms": 1.8,
          "render_p50_ms": 0.6,
          "status_text": "Streaming"
        }
        """

        let snapshot = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(json.utf8))

        XCTAssertEqual(snapshot.width, 1920)
        XCTAssertEqual(snapshot.height, 1080)
        XCTAssertEqual(snapshot.fps, 59.94)
        XCTAssertEqual(snapshot.codec, "H.264")
        XCTAssertEqual(snapshot.decoderBackend, "VideoToolbox")
        XCTAssertEqual(snapshot.hardwareAccelerated, true)
        XCTAssertEqual(snapshot.bitrateKbps, 8450.5)
        XCTAssertEqual(snapshot.networkPath, "direct (LAN)")
        XCTAssertEqual(snapshot.rttMs, 2.4)
        XCTAssertEqual(snapshot.droppedFrames, 1)
        XCTAssertEqual(snapshot.captureP50Ms, 3.2)
        XCTAssertEqual(snapshot.encodeP50Ms, 4.1)
        XCTAssertEqual(snapshot.decodeP50Ms, 1.8)
        XCTAssertEqual(snapshot.renderP50Ms, 0.6)
        XCTAssertEqual(snapshot.statusText, "Streaming")

        // Round-trip encode/decode preserves equality.
        let encoded = try JSONEncoder().encode(snapshot)
        let roundTripped = try JSONDecoder().decode(TelemetrySnapshot.self, from: encoded)
        XCTAssertEqual(roundTripped, snapshot)
    }

    func testDecodesPartialOptionalJsonFields() throws {
        let json = """
        {
          "fps": 30.0,
          "status_text": "Connecting..."
        }
        """

        let snapshot = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(json.utf8))

        XCTAssertNil(snapshot.width)
        XCTAssertNil(snapshot.height)
        XCTAssertEqual(snapshot.fps, 30.0)
        XCTAssertNil(snapshot.hardwareAccelerated)
        XCTAssertEqual(snapshot.statusText, "Connecting...")
        XCTAssertNil(snapshot.inputEnabled)
        XCTAssertNil(snapshot.inputEventsSent)
        XCTAssertNil(snapshot.clickToDisplayP50Ms)
    }

    func testDecodesM3InputTelemetryFieldsAndPreservesM2BackwardsCompatibility() throws {
        // Legacy M2 JSON without M3 fields must still decode with nil M3 fields.
        let m2Json = """
        {
          "width": 1280,
          "height": 720,
          "fps": 60.0,
          "status_text": "Streaming"
        }
        """
        let m2Snapshot = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(m2Json.utf8))
        XCTAssertEqual(m2Snapshot.width, 1280)
        XCTAssertNil(m2Snapshot.inputEnabled)
        XCTAssertNil(m2Snapshot.inputEventsSent)
        XCTAssertNil(m2Snapshot.clickToDisplayP50Ms)

        // Full M3 JSON with input telemetry fields.
        let m3Json = """
        {
          "width": 1920,
          "height": 1080,
          "fps": 60.0,
          "input_enabled": true,
          "input_events_sent": 421,
          "click_to_display_p50_ms": 14.25
        }
        """
        let m3Snapshot = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(m3Json.utf8))
        XCTAssertEqual(m3Snapshot.inputEnabled, true)
        XCTAssertEqual(m3Snapshot.inputEventsSent, 421)
        XCTAssertEqual(m3Snapshot.clickToDisplayP50Ms, 14.25)

        let encoded = try JSONEncoder().encode(m3Snapshot)
        let roundTripped = try JSONDecoder().decode(TelemetrySnapshot.self, from: encoded)
        XCTAssertEqual(roundTripped, m3Snapshot)
    }

    func testDecodesExtendedM7DiagnosticsFieldsAndPreservesLegacyCompatibility() throws {
        // Minimal legacy JSON omits all M7.0 fields; they must decode as nil.
        let legacyJson = """
        {
          "width": 1920,
          "height": 1080,
          "fps": 60.0
        }
        """
        let legacy = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(legacyJson.utf8))
        XCTAssertEqual(legacy.width, 1920)
        XCTAssertNil(legacy.encoderBackend)
        XCTAssertNil(legacy.encoderHardwareAccelerated)
        XCTAssertNil(legacy.queueWaitP50Ms)
        XCTAssertNil(legacy.networkDroppedFrames)
        XCTAssertNil(legacy.dependencyDroppedFrames)
        XCTAssertNil(legacy.renderSkippedFrames)
        XCTAssertNil(legacy.keyframeRequests)
        XCTAssertNil(legacy.qualityMode)
        XCTAssertNil(legacy.contentMode)
        XCTAssertNil(legacy.passthroughHandoff)
        XCTAssertNil(legacy.frameIntervalP95Ms)
        XCTAssertNil(legacy.frameIntervalP99Ms)
        XCTAssertNil(legacy.stutterCount100Ms)
        XCTAssertNil(legacy.deliveryStallCount100Ms)
        XCTAssertNil(legacy.nackRequestsSent)
        XCTAssertNil(legacy.nackRecoveredFrames)
        XCTAssertNil(legacy.fecRecoveredFrames)

        // Full extended M7.0+ JSON payload including dependency drops, frame pacing, and content mode.
        let extendedJson = """
        {
          "width": 5120,
          "height": 1440,
          "fps": 60.0,
          "codec": "HEVC",
          "encoder_backend": "nvenc-cuda",
          "encoder_hardware_accelerated": true,
          "decoder_backend": "VideoToolbox",
          "hardware_accelerated": true,
          "bitrate_kbps": 32000.0,
          "network_path": "direct",
          "rtt_ms": 1.4,
          "dropped_frames": 6,
          "network_dropped_frames": 1,
          "dependency_dropped_frames": 3,
          "render_skipped_frames": 2,
          "keyframe_requests": 4,
          "nack_requests_sent": 7,
          "nack_recovered_frames": 5,
          "fec_recovered_frames": 2,
          "capture_p50_ms": 2.1,
          "encode_p50_ms": 3.5,
          "decode_p50_ms": 0.4,
          "queue_wait_p50_ms": 0.9,
          "render_p50_ms": 1.1,
          "frame_interval_p95_ms": 17.8,
          "frame_interval_p99_ms": 24.5,
          "stutter_count_100ms": 2,
          "source_pause_count_100ms": 1,
          "quality_mode": "coding",
          "content_mode": "motion",
          "passthrough_handoff": true,
          "status_text": "Streaming"
        }
        """
        let extended = try JSONDecoder().decode(TelemetrySnapshot.self, from: Data(extendedJson.utf8))
        XCTAssertEqual(extended.encoderBackend, "nvenc-cuda")
        XCTAssertEqual(extended.encoderHardwareAccelerated, true)
        XCTAssertEqual(extended.queueWaitP50Ms, 0.9)
        XCTAssertEqual(extended.networkDroppedFrames, 1)
        XCTAssertEqual(extended.dependencyDroppedFrames, 3)
        XCTAssertEqual(extended.renderSkippedFrames, 2)
        XCTAssertEqual(extended.keyframeRequests, 4)
        XCTAssertEqual(extended.nackRequestsSent, 7)
        XCTAssertEqual(extended.nackRecoveredFrames, 5)
        XCTAssertEqual(extended.fecRecoveredFrames, 2)
        XCTAssertEqual(extended.frameIntervalP95Ms, 17.8)
        XCTAssertEqual(extended.frameIntervalP99Ms, 24.5)
        XCTAssertEqual(extended.stutterCount100Ms, 2)
        XCTAssertEqual(extended.sourcePauseCount100Ms, 1)
        XCTAssertEqual(extended.deliveryStallCount100Ms, 1)
        XCTAssertNil(TelemetrySnapshot(stutterCount100Ms: 2).deliveryStallCount100Ms)
        XCTAssertNil(TelemetrySnapshot(stutterCount100Ms: 2, sourcePauseCount100Ms: 3).deliveryStallCount100Ms)
        XCTAssertEqual(extended.qualityMode, "coding")
        XCTAssertEqual(extended.contentMode, "motion")
        XCTAssertEqual(extended.passthroughHandoff, true)

        let encoded = try JSONEncoder().encode(extended)
        let roundTripped = try JSONDecoder().decode(TelemetrySnapshot.self, from: encoded)
        XCTAssertEqual(roundTripped, extended)
    }
}
