//! Verify what a second process actually receives, including AppKit's window-local coordinates.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

use quickmote_input::{CgDisplayBounds, InputInjector, MacOsCgEventInjector};
use quickmote_protocol::{ButtonState, MouseButton};

// A disposable accessory app keeps the user's foreground window and physical pointer intact.
const RECEIVER: &str = r#"
import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let window = NSWindow(contentRect: NSRect(x: 130, y: 170, width: 420, height: 300),
                      styleMask: [.borderless], backing: .buffered, defer: false)
window.acceptsMouseMovedEvents = true
let sender = Int64(ProcessInfo.processInfo.environment["QUICKMOTE_TEST_SENDER"]!)!
let monitor = NSEvent.addLocalMonitorForEvents(
    matching: [.mouseMoved, .leftMouseDown, .leftMouseDragged, .leftMouseUp]
) { event in
    guard event.windowNumber == window.windowNumber,
          event.cgEvent?.getIntegerValueField(.eventSourceUnixProcessID) == sender else { return event }
    let p = event.locationInWindow
    print(event.type.rawValue, Int(p.x.rounded()), Int((300 - p.y).rounded()))
    fflush(stdout)
    if event.type == .leftMouseUp { exit(0) }
    return nil
}
DispatchQueue.main.async {
    window.orderBack(nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) {
        print(getpid(), window.windowNumber)
        fflush(stdout)
    }
}
DispatchQueue.main.asyncAfter(deadline: .now() + 4) { exit(1) }
app.run()
"#;

#[test]
#[ignore = "requires a macOS GUI session, Swift and Accessibility permission"]
fn window_receives_local_motion_click_and_drag_without_global_posting() {
    let mut child = Command::new("swift")
        .args(["-e", RECEIVER])
        .env("QUICKMOTE_TEST_SENDER", std::process::id().to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let identity = lines.next().unwrap().unwrap();
    let (pid, id) = identity.split_once(' ').unwrap();
    // Deliberately stale bounds. The injector must query the live window.
    let mut input = MacOsCgEventInjector::connect_window(
        id.parse().unwrap(),
        pid.parse().unwrap(),
        CgDisplayBounds::new(0.0, 0.0, 100.0, 100.0).unwrap(),
    )
    .unwrap();
    input.move_pointer_absolute(13107, 26214).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    input
        .mouse_button(MouseButton::Left, ButtonState::Pressed, 13107, 26214)
        .unwrap();
    input.move_pointer_absolute(52428, 13107).unwrap();
    input
        .mouse_button(MouseButton::Left, ButtonState::Released, 52428, 13107)
        .unwrap();
    let received = lines.collect::<Result<Vec<_>, _>>().unwrap();
    let status = child.wait().unwrap();
    // AppKit quantizes motion and button locations slightly differently on scaled Retina displays.
    let expected = [(5, 84, 120), (1, 84, 120), (6, 335, 60), (2, 335, 60)];
    assert_eq!(received.len(), expected.len(), "{received:?}");
    for (line, (kind, x, y)) in received.iter().zip(expected) {
        let [actual, px, py]: [i32; 3] = line
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(actual, kind);
        assert!(px.abs_diff(x) <= 2 && py.abs_diff(y) <= 2, "{line}");
    }
    assert!(status.success());
}
