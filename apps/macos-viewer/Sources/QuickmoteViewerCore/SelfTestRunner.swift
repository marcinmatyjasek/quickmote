import CoreGraphics
import Dispatch
import Foundation

/// Structured result emitted by `QuickmoteViewer --self-test`.
public struct SelfTestReport: Codable, Equatable, Sendable {
    public let status: String
    public let framesVerified: Int
    public let languages: [String]
    public let cgimageVerified: Bool
    public let renderP50Ms: Double
    public let error: String?

    public enum CodingKeys: String, CodingKey {
        case status
        case framesVerified = "frames_verified"
        case languages
        case cgimageVerified = "cgimage_verified"
        case renderP50Ms = "render_p50_ms"
        case error
    }

    public init(
        status: String,
        framesVerified: Int,
        languages: [String],
        cgimageVerified: Bool,
        renderP50Ms: Double,
        error: String? = nil
    ) {
        self.status = status
        self.framesVerified = framesVerified
        self.languages = languages
        self.cgimageVerified = cgimageVerified
        self.renderP50Ms = renderP50Ms
        self.error = error
    }
}

/// Non-GUI headless verification suite invoked by `QuickmoteViewer --self-test`.
public enum SelfTestRunner {
    public static func run() -> SelfTestReport {
        do {
            // 1. Verify EN and PL localization tables.
            let languages = ViewerLanguage.allCases.map(\.rawValue)
            let en = LocalizedStrings.forLanguage(.en)
            let pl = LocalizedStrings.forLanguage(.pl)
            guard !en.waitingForVideoStream.isEmpty,
                  !pl.waitingForVideoStream.isEmpty,
                  en.yes == "Yes",
                  pl.yes == "Tak",
                  en.no == "No",
                  pl.no == "Nie",
                  en.waitingForVideoStream != pl.waitingForVideoStream
            else {
                return SelfTestReport(
                    status: "FAIL",
                    framesVerified: 0,
                    languages: languages,
                    cgimageVerified: false,
                    renderP50Ms: 0,
                    error: "Localization verification failed"
                )
            }

            // 2. Build synthetic BGRA8888 frames + telemetry + end-of-stream and encode.
            let frame1 = makeSyntheticFrame(sequence: 1, width: 64, height: 36, seed: 10)
            let frame2 = makeSyntheticFrame(sequence: 2, width: 64, height: 36, seed: 80)
            let telemetry = TelemetrySnapshot(
                width: 64,
                height: 36,
                fps: 60.0,
                codec: "H.264",
                decoderBackend: "VideoToolbox",
                hardwareAccelerated: true,
                bitrateKbps: 4200.0,
                networkPath: "loopback",
                rttMs: 0.5,
                droppedFrames: 0,
                captureP50Ms: 1.0,
                encodeP50Ms: 1.5,
                decodeP50Ms: 0.8,
                renderP50Ms: 0.3,
                statusText: "Self-test"
            )

            var stream = Data()
            stream.append(try PipeMessageEncoder.encode(.telemetry(telemetry)))
            stream.append(try PipeMessageEncoder.encode(.frame(frame1)))
            stream.append(try PipeMessageEncoder.encode(.frame(frame2)))
            stream.append(try PipeMessageEncoder.encode(.endOfStream))

            // 3. Stream-decode in irregular chunks to exercise partial buffering.
            var decoder = PipeFrameDecoder()
            var decoded: [PipeMessage] = []
            var offset = 0
            let chunkStep = 137
            while offset < stream.count {
                let end = min(offset + chunkStep, stream.count)
                decoded.append(contentsOf: try decoder.append(stream.subdata(in: offset..<end)))
                offset = end
            }

            guard decoder.bufferedByteCount == 0,
                  decoded.count == 4,
                  decoded[0] == .telemetry(telemetry),
                  decoded[1] == .frame(frame1),
                  decoded[2] == .frame(frame2),
                  decoded[3] == .endOfStream
            else {
                return SelfTestReport(
                    status: "FAIL",
                    framesVerified: 0,
                    languages: languages,
                    cgimageVerified: false,
                    renderP50Ms: 0,
                    error: "Pipe protocol round-trip verification failed"
                )
            }

            // 4. Verify CGImage creation and RenderLatencyTracker timing.
            var tracker = RenderLatencyTracker()
            var verifiedCount = 0
            for message in decoded {
                guard case .frame(let packet) = message else { continue }
                let startNs = DispatchTime.now().uptimeNanoseconds
                guard let image = packet.makeCGImage(),
                      image.width == Int(packet.width),
                      image.height == Int(packet.height)
                else {
                    return SelfTestReport(
                        status: "FAIL",
                        framesVerified: verifiedCount,
                        languages: languages,
                        cgimageVerified: false,
                        renderP50Ms: 0,
                        error: "CGImage creation failed for frame \(packet.sequence)"
                    )
                }
                let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs
                tracker.record(durationUs: max(1, elapsedNs / 1_000))
                verifiedCount += 1
            }

            guard let stats = tracker.stats(), stats.renderedFrameCount == UInt64(verifiedCount) else {
                return SelfTestReport(
                    status: "FAIL",
                    framesVerified: verifiedCount,
                    languages: languages,
                    cgimageVerified: true,
                    renderP50Ms: 0,
                    error: "RenderLatencyTracker verification failed"
                )
            }

            return SelfTestReport(
                status: "PASS",
                framesVerified: verifiedCount,
                languages: languages,
                cgimageVerified: true,
                renderP50Ms: stats.p50Ms
            )
        } catch {
            return SelfTestReport(
                status: "FAIL",
                framesVerified: 0,
                languages: ViewerLanguage.allCases.map(\.rawValue),
                cgimageVerified: false,
                renderP50Ms: 0,
                error: String(describing: error)
            )
        }
    }

    public static func encodeReportJSON(_ report: SelfTestReport) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let data = try encoder.encode(report)
        return String(decoding: data, as: UTF8.self)
    }

    private static func makeSyntheticFrame(
        sequence: UInt64,
        width: UInt32,
        height: UInt32,
        seed: UInt8
    ) -> VideoFramePacket {
        let pixelCount = Int(width) * Int(height)
        var bytes = [UInt8](repeating: 0, count: pixelCount * 4)
        for i in 0..<pixelCount {
            let base = i * 4
            bytes[base] = seed &+ UInt8(truncatingIfNeeded: i)       // B
            bytes[base + 1] = seed &+ 40                             // G
            bytes[base + 2] = 255 &- seed                            // R
            bytes[base + 3] = 255                                    // A
        }
        return VideoFramePacket(
            sequence: sequence,
            width: width,
            height: height,
            captureToDecodeUs: 1_250,
            bgraData: Data(bytes)
        )
    }
}
