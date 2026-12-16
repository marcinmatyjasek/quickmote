import Foundation
import XCTest
@testable import QuickmoteViewerCore

final class InputPipeProtocolTests: XCTestCase {
    private func appendBigEndianUInt16(_ value: UInt16, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private func appendBigEndianUInt32(_ value: UInt32, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private func appendBigEndianUInt64(_ value: UInt64, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    func testPointerMessageMatchesExact20ByteBigEndianWireFormat() throws {
        let message = InputPipeMessage.pointer(
            xNorm: 0x1234,
            yNorm: 0xABCD,
            clientTsUs: 0x0102_0304_0506_0708
        )

        let encoded = try InputPipeEncoder.encode(message)
        XCTAssertEqual(encoded.count, 20)

        var expected = Data([0x51, 0x4D, 0x33, 0x50]) // "QM3P"
        appendBigEndianUInt32(12, to: &expected)
        appendBigEndianUInt16(0x1234, to: &expected)
        appendBigEndianUInt16(0xABCD, to: &expected)
        appendBigEndianUInt64(0x0102_0304_0506_0708, to: &expected)
        XCTAssertEqual(encoded, expected)

        var decoder = InputPipeDecoder()
        let decoded = try decoder.append(encoded)
        XCTAssertEqual(decoder.bufferedByteCount, 0)
        XCTAssertEqual(decoded, [message])
    }

    func testRoundTripsAllDiscreteEventKindsIncludingPolishUtf8AndModifiers() throws {
        // Verify exact modifier bitmask values.
        XCTAssertEqual(InputModifiers.shift.rawValue, 1)
        XCTAssertEqual(InputModifiers.control.rawValue, 2)
        XCTAssertEqual(InputModifiers.option.rawValue, 4)
        XCTAssertEqual(InputModifiers.command.rawValue, 8)
        XCTAssertEqual(InputModifiers.rightOption.rawValue, 16)

        let polishText = "zażółć gęślą jaźń"
        let messages: [InputPipeMessage] = [
            .pointer(xNorm: 0, yNorm: 65_535, clientTsUs: 100),
            .mouseButton(button: .left, state: .pressed, xNorm: 32_768, yNorm: 16_384, clientTsUs: 200),
            .mouseButton(button: .right, state: .released, xNorm: 1000, yNorm: 2000, clientTsUs: 201),
            .mouseButton(button: .middle, state: .pressed, xNorm: 3000, yNorm: 4000, clientTsUs: 202),
            .mouseButton(button: .back, state: .pressed, xNorm: 5000, yNorm: 6000, clientTsUs: 203),
            .mouseButton(button: .forward, state: .released, xNorm: 7000, yNorm: 8000, clientTsUs: 204),
            .mouseScroll(dx120: -240, dy120: 120, clientTsUs: 300),
            .key(
                macKeycode: 0,
                state: .pressed,
                modifiers: [.option, .rightOption],
                characters: "ą",
                clientTsUs: 400
            ),
            .key(
                macKeycode: 56,
                state: .released,
                modifiers: [.shift, .control, .command],
                characters: nil,
                clientTsUs: 401
            ),
            .key(
                macKeycode: 36,
                state: .repeat,
                modifiers: [],
                characters: "\r",
                clientTsUs: 402
            ),
            .unicodeText(text: polishText, clientTsUs: 500),
            .releaseAll(clientTsUs: 600),
        ]

        var stream = Data()
        for message in messages {
            stream.append(try InputPipeEncoder.encode(message))
        }

        // Single-shot decode
        var fullDecoder = InputPipeDecoder()
        let decodedAll = try fullDecoder.append(stream)
        XCTAssertEqual(fullDecoder.bufferedByteCount, 0)
        XCTAssertEqual(decodedAll, messages)

        // Verify explicit `"characters":null` on the wire for nil characters key event.
        let nilCharsWire = try InputPipeEncoder.encode(
            .key(macKeycode: 61, state: .pressed, modifiers: [.option, .rightOption], characters: nil, clientTsUs: 99)
        )
        XCTAssertEqual(String(decoding: nilCharsWire.prefix(4), as: UTF8.self), "QM3I")
        let jsonBody = String(decoding: nilCharsWire.dropFirst(8), as: UTF8.self)
        XCTAssertTrue(jsonBody.contains(#""kind":"key""#))
        XCTAssertTrue(jsonBody.contains(#""modifiers":20"#))
        XCTAssertTrue(jsonBody.contains(#""characters":null"#))

        // Verify UTF-8 byte length header for Polish text (multi-byte characters).
        let polishWire = try InputPipeEncoder.encode(.unicodeText(text: polishText, clientTsUs: 500))
        let declaredLen =
            (UInt32(polishWire[4]) << 24)
            | (UInt32(polishWire[5]) << 16)
            | (UInt32(polishWire[6]) << 8)
            | UInt32(polishWire[7])
        XCTAssertEqual(Int(declaredLen), polishWire.count - 8)
        XCTAssertGreaterThan(polishText.utf8.count, polishText.count)
    }

    func testStreamingDecoderHandlesByteByByteAndIrregularChunkSplits() throws {
        let messages: [InputPipeMessage] = [
            .pointer(xNorm: 12_345, yNorm: 54_321, clientTsUs: 1001),
            .mouseButton(button: .left, state: .pressed, xNorm: 12_345, yNorm: 54_321, clientTsUs: 1002),
            .key(macKeycode: 12, state: .pressed, modifiers: [.shift], characters: "Q", clientTsUs: 1003),
            .unicodeText(text: "zażółć gęślą jaźń", clientTsUs: 1004),
            .mouseScroll(dx120: 15, dy120: -120, clientTsUs: 1005),
            .releaseAll(clientTsUs: 1006),
        ]

        var stream = Data()
        for message in messages {
            stream.append(try InputPipeEncoder.encode(message))
        }

        // Byte-by-byte feeding
        var byteDecoder = InputPipeDecoder()
        var decodedBytes: [InputPipeMessage] = []
        for byte in stream {
            decodedBytes.append(contentsOf: try byteDecoder.append(Data([byte])))
        }
        XCTAssertEqual(byteDecoder.bufferedByteCount, 0)
        XCTAssertEqual(decodedBytes, messages)

        // Prime-sized chunk feeding (13 bytes)
        var chunkDecoder = InputPipeDecoder()
        var decodedChunks: [InputPipeMessage] = []
        var offset = 0
        while offset < stream.count {
            let end = min(offset + 13, stream.count)
            decodedChunks.append(contentsOf: try chunkDecoder.append(stream.subdata(in: offset..<end)))
            offset = end
        }
        XCTAssertEqual(chunkDecoder.bufferedByteCount, 0)
        XCTAssertEqual(decodedChunks, messages)
    }

    func testRejectsInvalidMagicAndLengthBoundsImmediately() {
        // Invalid magic (e.g. M2 video magic or garbage)
        var badMagic = Data("QM2F".utf8)
        appendBigEndianUInt32(12, to: &badMagic)
        var decoder1 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder1.append(badMagic)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidMagic("QM2F"))
        }

        // Wrong QM3P payload length (must be exactly 12)
        var shortPointer = Data("QM3P".utf8)
        appendBigEndianUInt32(11, to: &shortPointer)
        var decoder2 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder2.append(shortPointer)) { error in
            XCTAssertEqual(
                error as? InputPipeProtocolError,
                .invalidPointerPayloadLength(expected: 12, actual: 11)
            )
        }

        var longPointer = Data("QM3P".utf8)
        appendBigEndianUInt32(16, to: &longPointer)
        var decoder3 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder3.append(longPointer)) { error in
            XCTAssertEqual(
                error as? InputPipeProtocolError,
                .invalidPointerPayloadLength(expected: 12, actual: 16)
            )
        }

        // Empty QM3I payload
        var emptyEvent = Data("QM3I".utf8)
        appendBigEndianUInt32(0, to: &emptyEvent)
        var decoder4 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder4.append(emptyEvent)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .emptyEventPayload)
        }

        // Oversized QM3I payload (> 65_536)
        var oversizedEvent = Data("QM3I".utf8)
        appendBigEndianUInt32(InputPipeConstants.maxEventPayloadBytes + 1, to: &oversizedEvent)
        var decoder5 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder5.append(oversizedEvent)) { error in
            XCTAssertEqual(
                error as? InputPipeProtocolError,
                .payloadTooLarge(
                    magic: "QM3I",
                    length: InputPipeConstants.maxEventPayloadBytes + 1,
                    limit: InputPipeConstants.maxEventPayloadBytes
                )
            )
        }

        // Encoder also rejects oversized JSON event payload
        let hugeText = String(repeating: "a", count: Int(InputPipeConstants.maxEventPayloadBytes))
        XCTAssertThrowsError(
            try InputPipeEncoder.encode(.unicodeText(text: hugeText, clientTsUs: 1))
        ) { error in
            guard case .payloadTooLarge(magic: "QM3I", _, limit: InputPipeConstants.maxEventPayloadBytes) =
                error as? InputPipeProtocolError
            else {
                return XCTFail("Expected payloadTooLarge, got \(error)")
            }
        }
    }

    func testRejectsMalformedJsonUnknownKindAndOutOfRangeValues() {
        // Malformed JSON
        let badJson = Data("{broken".utf8)
        var wire1 = Data("QM3I".utf8)
        appendBigEndianUInt32(UInt32(badJson.count), to: &wire1)
        wire1.append(badJson)
        var decoder1 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder1.append(wire1)) { error in
            guard case .invalidEventJson = error as? InputPipeProtocolError else {
                return XCTFail("Expected invalidEventJson, got \(error)")
            }
        }

        // Unknown event kind
        let unknownKind = Data(#"{"kind":"gamepad_axis","client_ts_us":1}"#.utf8)
        var wire2 = Data("QM3I".utf8)
        appendBigEndianUInt32(UInt32(unknownKind.count), to: &wire2)
        wire2.append(unknownKind)
        var decoder2 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder2.append(wire2)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .unknownEventKind("gamepad_axis"))
        }

        // Out-of-bounds x_norm (> UInt16.max)
        let badBounds = Data(
            #"{"kind":"mouse_button","button":"left","state":"pressed","x_norm":70000,"y_norm":0,"client_ts_us":1}"#
                .utf8
        )
        var wire3 = Data("QM3I".utf8)
        appendBigEndianUInt32(UInt32(badBounds.count), to: &wire3)
        wire3.append(badBounds)
        var decoder3 = InputPipeDecoder()
        XCTAssertThrowsError(try decoder3.append(wire3)) { error in
            guard case .invalidEventJson = error as? InputPipeProtocolError else {
                return XCTFail("Expected invalidEventJson, got \(error)")
            }
        }
    }
}
