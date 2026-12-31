import CoreGraphics
import CoreVideo
import Dispatch
import Foundation

/// Structured result emitted by `QuickmoteViewer --self-test`.
public struct SelfTestReport: Codable, Equatable, Sendable {
    public let status: String
    public let framesVerified: Int
    public let languages: [String]
    public let cgimageVerified: Bool
    public let h264Verified: Bool
    public let renderP50Ms: Double
    public let decodeP50Ms: Double?
    public let error: String?

    public enum CodingKeys: String, CodingKey {
        case status
        case framesVerified = "frames_verified"
        case languages
        case cgimageVerified = "cgimage_verified"
        case h264Verified = "h264_verified"
        case renderP50Ms = "render_p50_ms"
        case decodeP50Ms = "decode_p50_ms"
        case error
    }

    public init(
        status: String,
        framesVerified: Int,
        languages: [String],
        cgimageVerified: Bool,
        h264Verified: Bool = false,
        renderP50Ms: Double,
        decodeP50Ms: Double? = nil,
        error: String? = nil
    ) {
        self.status = status
        self.framesVerified = framesVerified
        self.languages = languages
        self.cgimageVerified = cgimageVerified
        self.h264Verified = h264Verified
        self.renderP50Ms = renderP50Ms
        self.decodeP50Ms = decodeP50Ms
        self.error = error
    }
}

/// Non-GUI headless verification suite invoked by `QuickmoteViewer --self-test`.
public enum SelfTestRunner {
    // Minimal 64x64 H.264 Baseline Annex-B Access Units (SPS+PPS+IDR and follow-up P-slice).
    private static let sampleH264KeyframeAnnexB = Data([
        // SPS (type 7)
        0x00, 0x00, 0x00, 0x01,
        0x67, 0x42, 0xC0, 0x0A, 0xD9, 0x04, 0x26, 0xC0,
        0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00,
        0x03, 0x01, 0xE2, 0x3C, 0x48, 0x99, 0x20,
        // PPS (type 8)
        0x00, 0x00, 0x00, 0x01,
        0x68, 0xCB, 0x83, 0xCB, 0x20,
        // IDR (type 5)
        0x00, 0x00, 0x01,
        0x65, 0x88, 0x84, 0x04, 0xBC, 0x46, 0x28, 0x00,
        0x0C, 0xC4, 0xC7, 0x00, 0x01, 0x7D, 0x68, 0xE0,
        0x00, 0x22, 0x43, 0x27, 0x27, 0x27, 0x5D, 0x75,
        0xD7, 0x5D, 0x75, 0xD7, 0x5D, 0x75, 0xD7, 0x80,
    ])
    private static let sampleH264DeltaAnnexB = Data([
        // Non-IDR P-slice (type 1)
        0x00, 0x00, 0x00, 0x01,
        0x41, 0x9A, 0x38, 0x0A, 0x78, 0x46,
    ])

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
                    h264Verified: false,
                    renderP50Ms: 0,
                    error: "Localization verification failed"
                )
            }

            // 2. Build synthetic BGRA8888 (QM2F) + H.264 Annex-B (QM2H) + telemetry (QM2M) + EOS (QM2E).
            let frame1 = makeSyntheticFrame(sequence: 1, width: 64, height: 36, seed: 10)
            let frame2 = makeSyntheticFrame(sequence: 2, width: 64, height: 36, seed: 80)
            let h264Frame1 = H264FramePacket(
                sequence: 3,
                width: 64,
                height: 64,
                isKeyframe: true,
                captureUs: 1_000,
                encodeUs: 1_500,
                annexBData: sampleH264KeyframeAnnexB
            )
            let h264Frame2 = H264FramePacket(
                sequence: 4,
                width: 64,
                height: 64,
                isKeyframe: false,
                captureUs: 17_667,
                encodeUs: 18_100,
                annexBData: sampleH264DeltaAnnexB
            )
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
            stream.append(try PipeMessageEncoder.encodeH264Frame(h264Frame1))
            stream.append(try PipeMessageEncoder.encode(.h264Frame(h264Frame2)))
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
                  decoded.count == 6,
                  decoded[0] == .telemetry(telemetry),
                  decoded[1] == .frame(frame1),
                  decoded[2] == .frame(frame2),
                  decoded[3] == .h264Frame(h264Frame1),
                  decoded[4] == .h264Frame(h264Frame2),
                  decoded[5] == .endOfStream
            else {
                return SelfTestReport(
                    status: "FAIL",
                    framesVerified: 0,
                    languages: languages,
                    cgimageVerified: false,
                    h264Verified: false,
                    renderP50Ms: 0,
                    error: "Pipe protocol round-trip verification failed"
                )
            }

            // 4. Verify CGImage creation for QM2F and in-process VideoToolbox decode for QM2H.
            var renderTracker = RenderLatencyTracker()
            var decodeTracker = RenderLatencyTracker()
            let vtDecoder = VideoToolboxH264Decoder()
            defer { vtDecoder.invalidate() }

            var rawVerifiedCount = 0
            var h264VerifiedCount = 0

            for message in decoded {
                switch message {
                case .frame(let packet):
                    let startNs = DispatchTime.now().uptimeNanoseconds
                    guard let image = packet.makeCGImage(),
                          image.width == Int(packet.width),
                          image.height == Int(packet.height)
                    else {
                        return SelfTestReport(
                            status: "FAIL",
                            framesVerified: rawVerifiedCount + h264VerifiedCount,
                            languages: languages,
                            cgimageVerified: false,
                            h264Verified: false,
                            renderP50Ms: 0,
                            error: "CGImage creation failed for frame \(packet.sequence)"
                        )
                    }
                    let elapsedNs = DispatchTime.now().uptimeNanoseconds &- startNs
                    renderTracker.record(durationUs: max(1, elapsedNs / 1_000))
                    rawVerifiedCount += 1

                case .h264Frame(let packet):
                    guard let decodedSurface = try vtDecoder.decodeSurface(packet),
                          decodedSurface.width == packet.width,
                          decodedSurface.height == packet.height,
                          decodedSurface.ioSurfaceObject != nil,
                          CVPixelBufferGetPixelFormatType(decodedSurface.pixelBuffer)
                            == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
                    else {
                        return SelfTestReport(
                            status: "FAIL",
                            framesVerified: rawVerifiedCount + h264VerifiedCount,
                            languages: languages,
                            cgimageVerified: rawVerifiedCount > 0,
                            h264Verified: false,
                            renderP50Ms: renderTracker.stats()?.p50Ms ?? 0,
                            error: "VideoToolbox H.264 decode failed for frame \(packet.sequence)"
                        )
                    }
                    decodeTracker.record(durationUs: decodedSurface.decodeDurationUs)
                    h264VerifiedCount += 1

                case .audio, .telemetry, .endOfStream:
                    break
                }
            }

            let totalVerified = rawVerifiedCount + h264VerifiedCount
            guard let renderStats = renderTracker.stats(),
                  renderStats.renderedFrameCount == UInt64(rawVerifiedCount),
                  let decodeStats = decodeTracker.stats(),
                  decodeStats.renderedFrameCount == UInt64(h264VerifiedCount),
                  h264VerifiedCount == 2
            else {
                return SelfTestReport(
                    status: "FAIL",
                    framesVerified: totalVerified,
                    languages: languages,
                    cgimageVerified: rawVerifiedCount > 0,
                    h264Verified: false,
                    renderP50Ms: renderTracker.stats()?.p50Ms ?? 0,
                    decodeP50Ms: decodeTracker.stats()?.p50Ms,
                    error: "Latency tracker or H.264 decode count verification failed"
                )
            }

            return SelfTestReport(
                status: "PASS",
                framesVerified: totalVerified,
                languages: languages,
                cgimageVerified: true,
                h264Verified: true,
                renderP50Ms: renderStats.p50Ms,
                decodeP50Ms: decodeStats.p50Ms
            )
        } catch {
            return SelfTestReport(
                status: "FAIL",
                framesVerified: 0,
                languages: ViewerLanguage.allCases.map(\.rawValue),
                cgimageVerified: false,
                h264Verified: false,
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
