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
            .appResize(width: 1918, height: 1080, clientTsUs: 550),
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

    func testTouchpadFrameMatchesExactBigEndianWireFormatForZeroTwoAndFiveContacts() throws {
        XCTAssertEqual(InputPipeConstants.touchpadMagic, [0x51, 0x4D, 0x33, 0x54])
        XCTAssertEqual(InputPipeConstants.maxTouchpadContacts, 5)

        // 1. Empty lift frame (0 contacts -> payloadLen = 9, total = 17)
        let liftMessage = InputPipeMessage.touchpadFrame(
            contacts: [],
            clientTsUs: 0x1122_3344_5566_7788
        )
        let encodedLift = try InputPipeEncoder.encode(liftMessage)
        XCTAssertEqual(encodedLift.count, 17)

        var expectedLift = Data([0x51, 0x4D, 0x33, 0x54]) // "QM3T"
        appendBigEndianUInt32(9, to: &expectedLift)
        appendBigEndianUInt64(0x1122_3344_5566_7788, to: &expectedLift)
        expectedLift.append(0)
        XCTAssertEqual(encodedLift, expectedLift)

        // 2. Two contacts (payloadLen = 19, total = 27)
        let twoContacts = [
            TouchpadContact(slot: 0, xNorm: 0x1234, yNorm: 0x5678),
            TouchpadContact(slot: 3, xNorm: 0x9ABC, yNorm: 0xDEF0),
        ]
        let twoMessage = InputPipeMessage.touchpadFrame(
            contacts: twoContacts,
            clientTsUs: 0x0102_0304_0506_0708
        )
        let encodedTwo = try InputPipeEncoder.encode(twoMessage)
        XCTAssertEqual(encodedTwo.count, 27)

        var expectedTwo = Data([0x51, 0x4D, 0x33, 0x54]) // "QM3T"
        appendBigEndianUInt32(19, to: &expectedTwo)
        appendBigEndianUInt64(0x0102_0304_0506_0708, to: &expectedTwo)
        expectedTwo.append(2)
        expectedTwo.append(0)
        appendBigEndianUInt16(0x1234, to: &expectedTwo)
        appendBigEndianUInt16(0x5678, to: &expectedTwo)
        expectedTwo.append(3)
        appendBigEndianUInt16(0x9ABC, to: &expectedTwo)
        appendBigEndianUInt16(0xDEF0, to: &expectedTwo)
        XCTAssertEqual(encodedTwo, expectedTwo)

        // 3. Five contacts (max: payloadLen = 34, total = 42)
        let fiveContacts: [TouchpadContact] = (0..<5).map { (idx: Int) in
            let step = UInt16(idx * 10_000)
            return TouchpadContact(
                slot: UInt8(idx),
                xNorm: step,
                yNorm: UInt16.max - step
            )
        }
        let fiveMessage = InputPipeMessage.touchpadFrame(contacts: fiveContacts, clientTsUs: 999_999)
        let encodedFive = try InputPipeEncoder.encode(fiveMessage)
        XCTAssertEqual(encodedFive.count, 42)

        // Streaming round-trip mixed with pointer + discrete events byte-by-byte.
        let mixed: [InputPipeMessage] = [
            .pointer(xNorm: 100, yNorm: 200, clientTsUs: 1),
            twoMessage,
            fiveMessage,
            liftMessage,
            .releaseAll(clientTsUs: 2),
        ]
        var stream = Data()
        for msg in mixed {
            stream.append(try InputPipeEncoder.encode(msg))
        }
        var decoder = InputPipeDecoder()
        var decoded: [InputPipeMessage] = []
        for byte in stream {
            decoded.append(contentsOf: try decoder.append(Data([byte])))
        }
        XCTAssertEqual(decoder.bufferedByteCount, 0)
        XCTAssertEqual(decoded, mixed)
    }

    func testTouchpadValidationRejectsInvalidContactsOnEncodeAndDecode() {
        // Encode: > 5 contacts
        let sixContacts = (0..<6).map { TouchpadContact(slot: UInt8($0 % 5), xNorm: 0, yNorm: 0) }
        XCTAssertThrowsError(
            try InputPipeEncoder.encode(.touchpadFrame(contacts: sixContacts, clientTsUs: 1))
        ) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .tooManyTouchpadContacts(count: 6, limit: 5))
        }

        // Encode: slot >= 5
        XCTAssertThrowsError(
            try InputPipeEncoder.encode(
                .touchpadFrame(contacts: [TouchpadContact(slot: 5, xNorm: 1, yNorm: 2)], clientTsUs: 1)
            )
        ) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidTouchpadSlot(slot: 5, limit: 5))
        }

        // Encode: duplicate slot
        XCTAssertThrowsError(
            try InputPipeEncoder.encode(
                .touchpadFrame(
                    contacts: [
                        TouchpadContact(slot: 2, xNorm: 10, yNorm: 20),
                        TouchpadContact(slot: 2, xNorm: 30, yNorm: 40),
                    ],
                    clientTsUs: 1
                )
            )
        ) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .duplicateTouchpadSlot(slot: 2))
        }

        // Decode: payload length < 9
        var tooShort = Data("QM3T".utf8)
        appendBigEndianUInt32(8, to: &tooShort)
        var d1 = InputPipeDecoder()
        XCTAssertThrowsError(try d1.append(tooShort)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidTouchpadPayloadLength(actual: 8))
        }

        // Decode: payload length > 34
        var tooLong = Data("QM3T".utf8)
        appendBigEndianUInt32(39, to: &tooLong)
        var d2 = InputPipeDecoder()
        XCTAssertThrowsError(try d2.append(tooLong)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidTouchpadPayloadLength(actual: 39))
        }

        // Decode: payload length not matching 9 + 5 * k (e.g. 10)
        var unaligned = Data("QM3T".utf8)
        appendBigEndianUInt32(10, to: &unaligned)
        var d3 = InputPipeDecoder()
        XCTAssertThrowsError(try d3.append(unaligned)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidTouchpadPayloadLength(actual: 10))
        }

        // Decode: declared count > 5
        var badCount = Data("QM3T".utf8)
        appendBigEndianUInt32(14, to: &badCount)
        appendBigEndianUInt64(123, to: &badCount)
        badCount.append(6)
        badCount.append(contentsOf: [0, 0, 0, 0, 0])
        var d4 = InputPipeDecoder()
        XCTAssertThrowsError(try d4.append(badCount)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .tooManyTouchpadContacts(count: 6, limit: 5))
        }

        // Decode: declared count mismatches payloadLen (payloadLen=14 expects count=1, but count=0)
        var mismatch = Data("QM3T".utf8)
        appendBigEndianUInt32(14, to: &mismatch)
        appendBigEndianUInt64(123, to: &mismatch)
        mismatch.append(0)
        mismatch.append(contentsOf: [0, 0, 0, 0, 0])
        var d5 = InputPipeDecoder()
        XCTAssertThrowsError(try d5.append(mismatch)) { error in
            XCTAssertEqual(
                error as? InputPipeProtocolError,
                .touchpadPayloadCountMismatch(
                    declaredCount: 0,
                    expectedPayloadLength: 9,
                    actualPayloadLength: 14
                )
            )
        }

        // Decode: slot >= 5
        var badSlot = Data("QM3T".utf8)
        appendBigEndianUInt32(14, to: &badSlot)
        appendBigEndianUInt64(123, to: &badSlot)
        badSlot.append(1)
        badSlot.append(contentsOf: [5, 0x00, 0x01, 0x00, 0x02])
        var d6 = InputPipeDecoder()
        XCTAssertThrowsError(try d6.append(badSlot)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .invalidTouchpadSlot(slot: 5, limit: 5))
        }

        // Decode: duplicate slot
        var dupSlot = Data("QM3T".utf8)
        appendBigEndianUInt32(19, to: &dupSlot)
        appendBigEndianUInt64(123, to: &dupSlot)
        dupSlot.append(2)
        dupSlot.append(contentsOf: [1, 0x00, 0x01, 0x00, 0x02])
        dupSlot.append(contentsOf: [1, 0x00, 0x03, 0x00, 0x04])
        var d7 = InputPipeDecoder()
        XCTAssertThrowsError(try d7.append(dupSlot)) { error in
            XCTAssertEqual(error as? InputPipeProtocolError, .duplicateTouchpadSlot(slot: 1))
        }
    }

    func testAppCloseRoundTrip() throws {
        let encoded = try InputPipeEncoder.encode(.appClose(clientTsUs: 987_654))
        var decoder = InputPipeDecoder()
        let decoded = try decoder.append(encoded)
        XCTAssertEqual(decoded, [.appClose(clientTsUs: 987_654)])
        XCTAssertEqual(decoder.bufferedByteCount, 0)
    }
}
