import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import QuickmoteViewerCore

/// Centralized `@MainActor` coordinator owning at most ONE active macOS `CGEventTap` shared across
/// all open remote viewer windows. Routes tapped gesture events exclusively to the current
/// `keyWindow`, eliminating `tapDisabledByTimeout` storms when many Seamless Apps windows are open
/// and preventing repeated TCC permission prompts.
@MainActor
public final class GestureEventTapCoordinator {
    public static let shared = GestureEventTapCoordinator()

    public typealias EventHandler = @MainActor (CGEventType, CGEvent) -> Bool
    public typealias StateObserver = @MainActor (GestureInterceptionState) -> Void

    private struct Consumer {
        var wantsCapture: Bool
        var handler: EventHandler
        var onStateChange: StateObserver
    }

    private var consumers: [ObjectIdentifier: Consumer] = [:]
    private var eventTap: CFMachPort?
    private var eventTapSource: CFRunLoopSource?
    private var retryTimer: Timer?

    private let accessibilityChecker: () -> Bool
    private let inputMonitoringChecker: () -> Bool
    private let customTapInstaller: (() -> GestureInterceptionState?)?
    private let customTapRemover: (() -> Void)?
    private let keyWindowIdProvider: () -> ObjectIdentifier?

    public private(set) var activeInterceptionState: GestureInterceptionState = .unavailable

    public var registeredConsumerCount: Int {
        consumers.count
    }

    /// Production singleton initializer backed by live macOS `CGEvent.tapCreate` and `NSApp.keyWindow`.
    private init() {
        self.accessibilityChecker = { AXIsProcessTrusted() }
        self.inputMonitoringChecker = { CGPreflightListenEventAccess() }
        self.customTapInstaller = nil
        self.customTapRemover = nil
        self.keyWindowIdProvider = {
            guard let keyWindow = NSApp?.keyWindow else { return nil }
            return ObjectIdentifier(keyWindow)
        }
    }

    /// Deterministic testable initializer allowing unit tests to inject tap installation,
    /// teardown, permission checks, and key-window resolution without touching system TCC.
    internal init(
        accessibilityChecker: @escaping () -> Bool,
        inputMonitoringChecker: @escaping () -> Bool,
        tapInstaller: @escaping () -> GestureInterceptionState?,
        tapRemover: @escaping () -> Void,
        keyWindowIdProvider: @escaping () -> ObjectIdentifier?
    ) {
        self.accessibilityChecker = accessibilityChecker
        self.inputMonitoringChecker = inputMonitoringChecker
        self.customTapInstaller = tapInstaller
        self.customTapRemover = tapRemover
        self.keyWindowIdProvider = keyWindowIdProvider
    }

    /// Registers or updates a viewer window consumer and reconciles the single shared event tap.
    public func register(
        windowId: ObjectIdentifier,
        wantsCapture: Bool,
        handler: @escaping EventHandler,
        onStateChange: @escaping StateObserver
    ) {
        consumers[windowId] = Consumer(
            wantsCapture: wantsCapture,
            handler: handler,
            onStateChange: onStateChange
        )
        reconcileTapState()
    }

    /// Updates whether a registered window currently wants gesture capture.
    public func updateCaptureWanted(windowId: ObjectIdentifier, wantsCapture: Bool) {
        guard var entry = consumers[windowId] else { return }
        entry.wantsCapture = wantsCapture
        consumers[windowId] = entry
        reconcileTapState()
    }

    /// Unregisters a closed or cleaned-up viewer window and removes the shared tap once no
    /// consumers need it.
    public func unregister(windowId: ObjectIdentifier) {
        consumers.removeValue(forKey: windowId)
        reconcileTapState()
    }

    /// Re-evaluates TCC readiness and tap health without triggering OS permission prompts.
    public func reconcileTapState() {
        let anyWantsCapture = consumers.values.contains(where: \.wantsCapture)
        let previous = activeInterceptionState
        let next: GestureInterceptionState

        if anyWantsCapture {
            next = .probe(
                accessibilityGranted: accessibilityChecker(),
                inputMonitoringGranted: inputMonitoringChecker()
            ) {
                if hasLiveTap() {
                    return previous.isBlockingMacOsGestures ? previous : .hidTap
                }
                removeSharedTap()
                return installSharedTap()
            }
        } else {
            next = .unavailable
        }

        if !next.isBlockingMacOsGestures {
            removeSharedTap()
        }

        activeInterceptionState = next

        for consumer in consumers.values {
            let reported: GestureInterceptionState = consumer.wantsCapture ? next : .unavailable
            consumer.onStateChange(reported)
        }

        if !anyWantsCapture || next.isBlockingMacOsGestures {
            retryTimer?.invalidate()
            retryTimer = nil
        } else if customTapInstaller == nil, retryTimer == nil {
            retryTimer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if self.activeInterceptionState.missingPermission == .inputMonitoring
                        && !self.inputMonitoringChecker()
                        && self.accessibilityChecker()
                    {
                        return
                    }
                    self.reconcileTapState()
                }
            }
        }
    }

    /// Dispatches a tapped `CGEvent` exclusively to the registered consumer matching `keyWindow`.
    /// Returns `true` if the event should be swallowed (not delivered to macOS).
    public func dispatchTappedEvent(type: CGEventType, event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.removeSharedTap()
                self.reconcileTapState()
            }
            return false
        }

        guard let keyId = keyWindowIdProvider(),
              let consumer = consumers[keyId],
              consumer.wantsCapture
        else {
            return false
        }

        return consumer.handler(type, event)
    }

    private func hasLiveTap() -> Bool {
        if customTapInstaller != nil {
            return activeInterceptionState.isBlockingMacOsGestures
        }
        guard let tap = eventTap else { return false }
        return CFMachPortIsValid(tap) && CGEvent.tapIsEnabled(tap: tap)
    }

    private func installSharedTap() -> GestureInterceptionState? {
        if let customInstaller = customTapInstaller {
            return customInstaller()
        }

        let levels: [(CGEventTapLocation, GestureInterceptionState)] = [
            (.cghidEventTap, .hidTap),
            (.cgSessionEventTap, .sessionTap),
        ]
        for (location, level) in levels {
            guard let tap = CGEvent.tapCreate(
                tap: location,
                place: .headInsertEventTap,
                options: .defaultTap,
                eventsOfInterest: CGEventMask(TouchpadEventTapPolicy.gestureEventMask),
                callback: Self.sharedEventTapCallback,
                userInfo: Unmanaged.passUnretained(self).toOpaque()
            ) else {
                continue
            }
            guard let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) else {
                CFMachPortInvalidate(tap)
                continue
            }
            CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
            CGEvent.tapEnable(tap: tap, enable: true)
            guard CFMachPortIsValid(tap), CGEvent.tapIsEnabled(tap: tap) else {
                CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
                CFMachPortInvalidate(tap)
                continue
            }
            eventTap = tap
            eventTapSource = source
            return level
        }
        return nil
    }

    private func removeSharedTap() {
        if let customRemover = customTapRemover {
            if activeInterceptionState.isBlockingMacOsGestures {
                customRemover()
            }
            return
        }
        if let source = eventTapSource {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
            eventTapSource = nil
        }
        if let tap = eventTap {
            CGEvent.tapEnable(tap: tap, enable: false)
            CFMachPortInvalidate(tap)
            eventTap = nil
        }
    }

    private struct CallbackContext: @unchecked Sendable {
        let userInfo: UnsafeMutableRawPointer
        let event: CGEvent
    }

    private nonisolated static let sharedEventTapCallback: CGEventTapCallBack = { _, type, event, userInfo in
        guard let userInfo else {
            return Unmanaged.passUnretained(event)
        }
        let context = CallbackContext(userInfo: userInfo, event: event)
        let shouldConsume = MainActor.assumeIsolated {
            let coordinator = Unmanaged<GestureEventTapCoordinator>.fromOpaque(context.userInfo).takeUnretainedValue()
            return coordinator.dispatchTappedEvent(type: type, event: context.event)
        }
        return shouldConsume ? nil : Unmanaged.passUnretained(event)
    }
}
