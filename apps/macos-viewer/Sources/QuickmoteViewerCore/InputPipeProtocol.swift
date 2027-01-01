import Foundation

/// Wire-format constants for the Quickmote M3 stdout binary input pipe protocol (`QM3P` / `QM3I` / `QM3T`).
public enum InputPipeConstants {
    public static let headerByteCount = 8
    public static let pointerMagic = "QM3P"
    public static let eventMagic = "QM3I"
    public static let touchpadMagic: [UInt8] = Array("QM3T".utf8)
    public static let maxTouchpadContacts = 5
    public static let touchpadMinPayloadBytes: UInt32 = 9
    public static let touchpadContactByteCount: UInt32 = 5
    public static let touchpadMaxPayloadBytes: UInt32 = 34
    public static let pointerPayloadBytes: UInt32 = 12
    public static let pointerTotalByteCount = 20
    public static let maxEventPayloadBytes: UInt32 = 65_536
}

/// A single active contact point carried in `"QM3T"` native multitouch touchpad frames.
public struct TouchpadContact: Equatable, Hashable, Sendable {
    public let slot: UInt8
    public let xNorm: UInt16
    public let yNorm: UInt16

    public init(slot: UInt8, xNorm: UInt16, yNorm: UInt16) {
        self.slot = slot
        self.xNorm = xNorm
        self.yNorm = yNorm
    }
}

/// Mouse button identifiers carried in `"QM3I"` `mouse_button` events.
public enum InputMouseButton: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case left
    case right
    case middle
    case back
    case forward
}

/// Press/release state for mouse button events.
public enum InputButtonState: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case pressed
    case released
}

/// Press/release/repeat state for keyboard events.
public enum InputKeyState: String, Codable, Equatable, Hashable, CaseIterable, Sendable {
    case pressed
    case released
    case `repeat` = "repeat"
}

/// Modifier key bitmask carried in `"QM3I"` `key` events.
///
/// Bit layout:
/// - `1` (`1 << 0`): Shift
/// - `2` (`1 << 1`): Control
/// - `4` (`1 << 2`): Option / Alt
/// - `8` (`1 << 3`): Command / Super
/// - `16` (`1 << 4`): Right Option / AltGr
public struct InputModifiers: OptionSet, Codable, Equatable, Hashable, Sendable {
    public let rawValue: UInt8

    public init(rawValue: UInt8) {
        self.rawValue = rawValue
    }

    public static let shift = InputModifiers(rawValue: 1 << 0)
    public static let control = InputModifiers(rawValue: 1 << 1)
    public static let option = InputModifiers(rawValue: 1 << 2)
    public static let command = InputModifiers(rawValue: 1 << 3)
    public static let rightOption = InputModifiers(rawValue: 1 << 4)

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = try container.decode(UInt8.self)
        self.init(rawValue: raw)
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }
}

/// Input messages sent from `QuickmoteViewer` to the Rust client over stdout (`QM3P` / `QM3I` / `QM3T`).
public enum InputPipeMessage: Equatable, Sendable {
    case pointer(xNorm: UInt16, yNorm: UInt16, clientTsUs: UInt64)
    case mouseButton(
        button: InputMouseButton,
        state: InputButtonState,
        xNorm: UInt16,
        yNorm: UInt16,
        clientTsUs: UInt64
    )
    case mouseScroll(dx120: Int32, dy120: Int32, clientTsUs: UInt64)
    case key(
        macKeycode: UInt16,
        state: InputKeyState,
        modifiers: InputModifiers,
        characters: String?,
        clientTsUs: UInt64
    )
    case unicodeText(text: String, clientTsUs: UInt64)
    case appResize(width: UInt16, height: UInt16, clientTsUs: UInt64)
    case appClose(clientTsUs: UInt64)
    case releaseAll(clientTsUs: UInt64)
    case touchpadFrame(contacts: [TouchpadContact], clientTsUs: UInt64)
}

/// Protocol violations detected while encoding or decoding stdout input frames.
public enum InputPipeProtocolError: Error, Equatable, CustomStringConvertible, Sendable {
    case invalidMagic(String)
    case invalidPointerPayloadLength(expected: UInt32, actual: UInt32)
    case invalidTouchpadPayloadLength(actual: UInt32)
    case tooManyTouchpadContacts(count: Int, limit: Int)
    case invalidTouchpadSlot(slot: UInt8, limit: Int)
    case duplicateTouchpadSlot(slot: UInt8)
    case touchpadPayloadCountMismatch(declaredCount: Int, expectedPayloadLength: UInt32, actualPayloadLength: UInt32)
    case emptyEventPayload
    case payloadTooLarge(magic: String, length: UInt32, limit: UInt32)
    case invalidEventJson(String)
    case unknownEventKind(String)

    public var description: String {
        switch self {
        case .invalidMagic(let magic):
            return "Invalid input pipe message magic: '\(magic)'"
        case .invalidPointerPayloadLength(let expected, let actual):
            return "Pointer packet 'QM3P' payload length must be \(expected) bytes, got \(actual)"
        case .invalidTouchpadPayloadLength(let actual):
            return "Touchpad packet 'QM3T' payload length must be 9..=34 and match 9 + 5 * count, got \(actual)"
        case .tooManyTouchpadContacts(let count, let limit):
            return "Touchpad packet 'QM3T' has \(count) contacts, exceeding maximum \(limit)"
        case .invalidTouchpadSlot(let slot, let limit):
            return "Touchpad packet 'QM3T' slot \(slot) out of range (must be < \(limit))"
        case .duplicateTouchpadSlot(let slot):
            return "Touchpad packet 'QM3T' contains duplicate slot \(slot)"
        case .touchpadPayloadCountMismatch(let declaredCount, let expected, let actual):
            return "Touchpad packet 'QM3T' declares \(declaredCount) contacts (expected \(expected) payload bytes), got \(actual)"
        case .emptyEventPayload:
            return "Discrete input packet 'QM3I' must have non-empty JSON payload"
        case .payloadTooLarge(let magic, let length, let limit):
            return "Input payload for '\(magic)' exceeds limit (\(length) > \(limit) bytes)"
        case .invalidEventJson(let reason):
            return "Invalid input event JSON payload: \(reason)"
        case .unknownEventKind(let kind):
            return "Unknown input event kind: '\(kind)'"
        }
    }
}

// MARK: - Internal JSON Wire DTOs

private struct MouseButtonWirePayload: Codable {
    let kind: String
    let button: InputMouseButton
    let state: InputButtonState
    let xNorm: UInt16
    let yNorm: UInt16
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind
        case button
        case state
        case xNorm = "x_norm"
        case yNorm = "y_norm"
        case clientTsUs = "client_ts_us"
    }
}

private struct MouseScrollWirePayload: Codable {
    let kind: String
    let dx120: Int32
    let dy120: Int32
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind
        case dx120 = "dx_120"
        case dy120 = "dy_120"
        case clientTsUs = "client_ts_us"
    }
}

private struct KeyWirePayload: Codable {
    let kind: String
    let macKeycode: UInt16
    let state: InputKeyState
    let modifiers: UInt8
    let characters: String?
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind
        case macKeycode = "mac_keycode"
        case state
        case modifiers
        case characters
        case clientTsUs = "client_ts_us"
    }

    init(
        kind: String = "key",
        macKeycode: UInt16,
        state: InputKeyState,
        modifiers: UInt8,
        characters: String?,
        clientTsUs: UInt64
    ) {
        self.kind = kind
        self.macKeycode = macKeycode
        self.state = state
        self.modifiers = modifiers
        self.characters = characters
        self.clientTsUs = clientTsUs
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.kind = try container.decode(String.self, forKey: .kind)
        self.macKeycode = try container.decode(UInt16.self, forKey: .macKeycode)
        self.state = try container.decode(InputKeyState.self, forKey: .state)
        self.modifiers = try container.decode(UInt8.self, forKey: .modifiers)
        self.characters = try container.decodeIfPresent(String.self, forKey: .characters)
        self.clientTsUs = try container.decode(UInt64.self, forKey: .clientTsUs)
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(kind, forKey: .kind)
        try container.encode(macKeycode, forKey: .macKeycode)
        try container.encode(state, forKey: .state)
        try container.encode(modifiers, forKey: .modifiers)
        // Always emit `"characters": null` when nil to match the wire schema explicitly.
        try container.encode(characters, forKey: .characters)
        try container.encode(clientTsUs, forKey: .clientTsUs)
    }
}

private struct UnicodeTextWirePayload: Codable {
    let kind: String
    let text: String
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind
        case text
        case clientTsUs = "client_ts_us"
    }
}

private struct AppResizeWirePayload: Codable {
    let kind: String
    let width: UInt16
    let height: UInt16
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind, width, height
        case clientTsUs = "client_ts_us"
    }
}

private struct ReleaseAllWirePayload: Codable {
    let kind: String
    let clientTsUs: UInt64

    enum CodingKeys: String, CodingKey {
        case kind
        case clientTsUs = "client_ts_us"
    }
}

private struct EventKindEnvelope: Decodable {
    let kind: String
}

// MARK: - Encoder

/// Encodes `InputPipeMessage` values into the M3 big-endian stdout binary pipe wire format.
public enum InputPipeEncoder {
    public static func encode(_ message: InputPipeMessage) throws -> Data {
        switch message {
        case .pointer(let xNorm, let yNorm, let clientTsUs):
            var out = Data()
            out.reserveCapacity(InputPipeConstants.pointerTotalByteCount)
            out.append(contentsOf: InputPipeConstants.pointerMagic.utf8)
            appendBigEndian(InputPipeConstants.pointerPayloadBytes, to: &out)
            appendBigEndian(xNorm, to: &out)
            appendBigEndian(yNorm, to: &out)
            appendBigEndian(clientTsUs, to: &out)
            return out

        case .mouseButton(let button, let state, let xNorm, let yNorm, let clientTsUs):
            return try encodeEventPayload(
                MouseButtonWirePayload(
                    kind: "mouse_button",
                    button: button,
                    state: state,
                    xNorm: xNorm,
                    yNorm: yNorm,
                    clientTsUs: clientTsUs
                )
            )

        case .mouseScroll(let dx120, let dy120, let clientTsUs):
            return try encodeEventPayload(
                MouseScrollWirePayload(
                    kind: "mouse_scroll",
                    dx120: dx120,
                    dy120: dy120,
                    clientTsUs: clientTsUs
                )
            )

        case .key(let macKeycode, let state, let modifiers, let characters, let clientTsUs):
            return try encodeEventPayload(
                KeyWirePayload(
                    kind: "key",
                    macKeycode: macKeycode,
                    state: state,
                    modifiers: modifiers.rawValue,
                    characters: characters,
                    clientTsUs: clientTsUs
                )
            )

        case .unicodeText(let text, let clientTsUs):
            return try encodeEventPayload(
                UnicodeTextWirePayload(
                    kind: "unicode_text",
                    text: text,
                    clientTsUs: clientTsUs
                )
            )

        case .appResize(let width, let height, let clientTsUs):
            return try encodeEventPayload(
                AppResizeWirePayload(kind: "app_resize", width: width, height: height, clientTsUs: clientTsUs)
            )

        case .appClose(let clientTsUs):
            return try encodeEventPayload(
                ReleaseAllWirePayload(kind: "app_close", clientTsUs: clientTsUs)
            )

        case .releaseAll(let clientTsUs):
            return try encodeEventPayload(
                ReleaseAllWirePayload(
                    kind: "release_all",
                    clientTsUs: clientTsUs
                )
            )

        case .touchpadFrame(let contacts, let clientTsUs):
            try validateTouchpadContacts(contacts)
            let payloadLen = InputPipeConstants.touchpadMinPayloadBytes
                + UInt32(contacts.count) * InputPipeConstants.touchpadContactByteCount
            var out = Data()
            out.reserveCapacity(InputPipeConstants.headerByteCount + Int(payloadLen))
            out.append(contentsOf: InputPipeConstants.touchpadMagic)
            appendBigEndian(payloadLen, to: &out)
            appendBigEndian(clientTsUs, to: &out)
            out.append(UInt8(contacts.count))
            for contact in contacts {
                out.append(contact.slot)
                appendBigEndian(contact.xNorm, to: &out)
                appendBigEndian(contact.yNorm, to: &out)
            }
            return out
        }
    }

    private static func validateTouchpadContacts(_ contacts: [TouchpadContact]) throws {
        guard contacts.count <= InputPipeConstants.maxTouchpadContacts else {
            throw InputPipeProtocolError.tooManyTouchpadContacts(
                count: contacts.count,
                limit: InputPipeConstants.maxTouchpadContacts
            )
        }
        var seenSlots: UInt8 = 0
        for contact in contacts {
            guard Int(contact.slot) < InputPipeConstants.maxTouchpadContacts else {
                throw InputPipeProtocolError.invalidTouchpadSlot(
                    slot: contact.slot,
                    limit: InputPipeConstants.maxTouchpadContacts
                )
            }
            let mask: UInt8 = 1 << contact.slot
            if (seenSlots & mask) != 0 {
                throw InputPipeProtocolError.duplicateTouchpadSlot(slot: contact.slot)
            }
            seenSlots |= mask
        }
    }

    private static func encodeEventPayload<T: Encodable>(_ payload: T) throws -> Data {
        let jsonData: Data
        do {
            let encoder = JSONEncoder()
            jsonData = try encoder.encode(payload)
        } catch {
            throw InputPipeProtocolError.invalidEventJson(error.localizedDescription)
        }

        guard !jsonData.isEmpty else {
            throw InputPipeProtocolError.emptyEventPayload
        }
        guard jsonData.count <= Int(InputPipeConstants.maxEventPayloadBytes) else {
            throw InputPipeProtocolError.payloadTooLarge(
                magic: InputPipeConstants.eventMagic,
                length: UInt32(min(jsonData.count, Int(UInt32.max))),
                limit: InputPipeConstants.maxEventPayloadBytes
            )
        }

        var out = Data()
        out.reserveCapacity(InputPipeConstants.headerByteCount + jsonData.count)
        out.append(contentsOf: InputPipeConstants.eventMagic.utf8)
        appendBigEndian(UInt32(jsonData.count), to: &out)
        out.append(jsonData)
        return out
    }

    private static func appendBigEndian(_ value: UInt16, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func appendBigEndian(_ value: UInt32, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func appendBigEndian(_ value: UInt64, to data: inout Data) {
        var be = value.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }
}

// MARK: - Incremental Streaming Decoder

/// Incremental streaming parser for the Quickmote M3 stdout input pipe protocol (`QM3P` / `QM3I` / `QM3T`).
public struct InputPipeDecoder: Sendable {
    private enum PacketKind {
        case pointer
        case event
        case touchpad
    }

    private var buffer = Data()
    private var readOffset = 0

    public init() {}

    /// Number of unconsumed bytes currently retained in the internal stream buffer.
    public var bufferedByteCount: Int {
        buffer.count - readOffset
    }

    /// Appends an arbitrary chunk of bytes from the stream and returns all complete
    /// decoded input messages available.
    public mutating func append(_ data: Data) throws -> [InputPipeMessage] {
        if !data.isEmpty {
            buffer.append(data)
        }

        var messages: [InputPipeMessage] = []

        while bufferedByteCount >= InputPipeConstants.headerByteCount {
            let headerStart = readOffset
            let kind = try parseMagic(at: headerStart)
            let payloadLen = readBigEndianUInt32(at: headerStart + 4)

            // Validate header bounds immediately before waiting for payload bytes.
            try validateHeader(kind: kind, payloadLength: payloadLen)

            let totalMessageBytes = InputPipeConstants.headerByteCount + Int(payloadLen)
            if bufferedByteCount < totalMessageBytes {
                break
            }

            let payloadStart = headerStart + InputPipeConstants.headerByteCount
            let payloadEnd = payloadStart + Int(payloadLen)

            let message: InputPipeMessage
            switch kind {
            case .pointer:
                message = decodePointerPayload(start: payloadStart)
            case .event:
                let jsonSlice = buffer.subdata(in: payloadStart..<payloadEnd)
                message = try decodeEventPayload(jsonSlice)
            case .touchpad:
                message = try decodeTouchpadPayload(start: payloadStart, payloadLength: payloadLen)
            }

            readOffset = payloadEnd
            messages.append(message)
        }

        compactBufferIfNeeded()
        return messages
    }

    private func parseMagic(at offset: Int) throws -> PacketKind {
        let b0 = buffer[offset]
        let b1 = buffer[offset + 1]
        let b2 = buffer[offset + 2]
        let b3 = buffer[offset + 3]

        // ASCII 'Q' = 0x51, 'M' = 0x4D, '3' = 0x33
        if b0 == 0x51 && b1 == 0x4D && b2 == 0x33 {
            switch b3 {
            case 0x50: // 'P'
                return .pointer
            case 0x49: // 'I'
                return .event
            case 0x54: // 'T'
                return .touchpad
            default:
                break
            }
        }

        let bytes = [b0, b1, b2, b3]
        let rendered = String(bytes: bytes, encoding: .ascii)
            ?? bytes.map { String(format: "%02X", $0) }.joined()
        throw InputPipeProtocolError.invalidMagic(rendered)
    }

    private func validateHeader(kind: PacketKind, payloadLength: UInt32) throws {
        switch kind {
        case .pointer:
            if payloadLength != InputPipeConstants.pointerPayloadBytes {
                throw InputPipeProtocolError.invalidPointerPayloadLength(
                    expected: InputPipeConstants.pointerPayloadBytes,
                    actual: payloadLength
                )
            }
        case .event:
            if payloadLength == 0 {
                throw InputPipeProtocolError.emptyEventPayload
            }
            if payloadLength > InputPipeConstants.maxEventPayloadBytes {
                throw InputPipeProtocolError.payloadTooLarge(
                    magic: InputPipeConstants.eventMagic,
                    length: payloadLength,
                    limit: InputPipeConstants.maxEventPayloadBytes
                )
            }
        case .touchpad:
            if payloadLength < InputPipeConstants.touchpadMinPayloadBytes
                || payloadLength > InputPipeConstants.touchpadMaxPayloadBytes
                || (payloadLength - InputPipeConstants.touchpadMinPayloadBytes)
                    % InputPipeConstants.touchpadContactByteCount != 0
            {
                throw InputPipeProtocolError.invalidTouchpadPayloadLength(actual: payloadLength)
            }
        }
    }

    private func decodePointerPayload(start: Int) -> InputPipeMessage {
        let xNorm = readBigEndianUInt16(at: start)
        let yNorm = readBigEndianUInt16(at: start + 2)
        let clientTsUs = readBigEndianUInt64(at: start + 4)
        return .pointer(xNorm: xNorm, yNorm: yNorm, clientTsUs: clientTsUs)
    }

    private func decodeTouchpadPayload(start: Int, payloadLength: UInt32) throws -> InputPipeMessage {
        let clientTsUs = readBigEndianUInt64(at: start)
        let count = Int(buffer[start + 8])
        guard count <= InputPipeConstants.maxTouchpadContacts else {
            throw InputPipeProtocolError.tooManyTouchpadContacts(
                count: count,
                limit: InputPipeConstants.maxTouchpadContacts
            )
        }
        let expectedLen = InputPipeConstants.touchpadMinPayloadBytes
            + UInt32(count) * InputPipeConstants.touchpadContactByteCount
        guard expectedLen == payloadLength else {
            throw InputPipeProtocolError.touchpadPayloadCountMismatch(
                declaredCount: count,
                expectedPayloadLength: expectedLen,
                actualPayloadLength: payloadLength
            )
        }

        var contacts: [TouchpadContact] = []
        contacts.reserveCapacity(count)
        var seenSlots: UInt8 = 0
        for index in 0..<count {
            let offset = start + 9 + index * Int(InputPipeConstants.touchpadContactByteCount)
            let slot = buffer[offset]
            guard Int(slot) < InputPipeConstants.maxTouchpadContacts else {
                throw InputPipeProtocolError.invalidTouchpadSlot(
                    slot: slot,
                    limit: InputPipeConstants.maxTouchpadContacts
                )
            }
            let mask: UInt8 = 1 << slot
            if (seenSlots & mask) != 0 {
                throw InputPipeProtocolError.duplicateTouchpadSlot(slot: slot)
            }
            seenSlots |= mask
            let xNorm = readBigEndianUInt16(at: offset + 1)
            let yNorm = readBigEndianUInt16(at: offset + 3)
            contacts.append(TouchpadContact(slot: slot, xNorm: xNorm, yNorm: yNorm))
        }

        return .touchpadFrame(contacts: contacts, clientTsUs: clientTsUs)
    }

    private func decodeEventPayload(_ data: Data) throws -> InputPipeMessage {
        let decoder = JSONDecoder()
        let envelope: EventKindEnvelope
        do {
            envelope = try decoder.decode(EventKindEnvelope.self, from: data)
        } catch {
            throw InputPipeProtocolError.invalidEventJson(error.localizedDescription)
        }

        do {
            switch envelope.kind {
            case "mouse_button":
                let payload = try decoder.decode(MouseButtonWirePayload.self, from: data)
                return .mouseButton(
                    button: payload.button,
                    state: payload.state,
                    xNorm: payload.xNorm,
                    yNorm: payload.yNorm,
                    clientTsUs: payload.clientTsUs
                )

            case "mouse_scroll":
                let payload = try decoder.decode(MouseScrollWirePayload.self, from: data)
                return .mouseScroll(
                    dx120: payload.dx120,
                    dy120: payload.dy120,
                    clientTsUs: payload.clientTsUs
                )

            case "key":
                let payload = try decoder.decode(KeyWirePayload.self, from: data)
                return .key(
                    macKeycode: payload.macKeycode,
                    state: payload.state,
                    modifiers: InputModifiers(rawValue: payload.modifiers),
                    characters: payload.characters,
                    clientTsUs: payload.clientTsUs
                )

            case "unicode_text":
                let payload = try decoder.decode(UnicodeTextWirePayload.self, from: data)
                return .unicodeText(
                    text: payload.text,
                    clientTsUs: payload.clientTsUs
                )

            case "app_resize":
                let payload = try decoder.decode(AppResizeWirePayload.self, from: data)
                return .appResize(width: payload.width, height: payload.height, clientTsUs: payload.clientTsUs)

            case "app_close":
                let payload = try decoder.decode(ReleaseAllWirePayload.self, from: data)
                return .appClose(clientTsUs: payload.clientTsUs)

            case "release_all":
                let payload = try decoder.decode(ReleaseAllWirePayload.self, from: data)
                return .releaseAll(clientTsUs: payload.clientTsUs)

            default:
                throw InputPipeProtocolError.unknownEventKind(envelope.kind)
            }
        } catch let error as InputPipeProtocolError {
            throw error
        } catch {
            throw InputPipeProtocolError.invalidEventJson(error.localizedDescription)
        }
    }

    private func readBigEndianUInt16(at offset: Int) -> UInt16 {
        (UInt16(buffer[offset]) << 8) | UInt16(buffer[offset + 1])
    }

    private func readBigEndianUInt32(at offset: Int) -> UInt32 {
        (UInt32(buffer[offset]) << 24)
            | (UInt32(buffer[offset + 1]) << 16)
            | (UInt32(buffer[offset + 2]) << 8)
            | UInt32(buffer[offset + 3])
    }

    private func readBigEndianUInt64(at offset: Int) -> UInt64 {
        (UInt64(readBigEndianUInt32(at: offset)) << 32)
            | UInt64(readBigEndianUInt32(at: offset + 4))
    }

    private mutating func compactBufferIfNeeded() {
        if readOffset == 0 {
            return
        }
        if readOffset >= buffer.count {
            buffer.removeAll(keepingCapacity: true)
            readOffset = 0
        } else if readOffset >= 65_536 {
            buffer = buffer.subdata(in: readOffset..<buffer.count)
            readOffset = 0
        }
    }
}
