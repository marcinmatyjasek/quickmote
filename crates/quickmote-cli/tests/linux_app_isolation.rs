//! Optional live regression check. All events and capture target private test displays.
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use quickmote_capture::{
    DirectEncoderPreference, EncodedFrameSource, IsolatedKioskConfig, IsolatedKioskSession,
    X11EncodedCaptureSource,
};
use quickmote_input::{evdev, InputInjector, X11XTestConfig, X11XTestInjector};
use quickmote_protocol::{ButtonState, KeyState, ModifierFlags, MouseButton};

// Both instances deliberately use the same GApplication ID. Reusing the desktop
// session bus would activate the first instance instead of creating a second window.
const TEST_APP: &str = r#"
import os, pathlib, gi
os.environ.update(GTK_A11Y="none", GSK_RENDERER="cairo", GDK_DEBUG="no-portals")
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, GLib
assert "DISPLAY" not in os.environ
root = pathlib.Path(os.environ["XDG_RUNTIME_DIR"])
app = Gtk.Application(application_id="org.example.QuickmoteKioskTest")
def record(text):
    with (root / "events").open("a") as out:
        print(text, file=out)
def activate(app):
    window = Gtk.ApplicationWindow(application=app, decorated=False)
    surface = Gtk.DrawingArea()
    surface.connect("resize", lambda _, w, h: record("size %d %d" % (w, h)))
    window.set_child(surface)
    keys = Gtk.EventControllerKey()
    keys.connect("key-pressed", lambda _, key, *_args: record("key " + chr(key)))
    window.add_controller(keys)
    click = Gtk.GestureClick()
    click.connect("pressed", lambda _, n, x, y: record("click %d %d" % (x, y)))
    window.add_controller(click)
    motion = Gtk.EventControllerMotion()
    # Xvfb can start the pointer outside the smaller nested Weston output.
    motion.connect("enter", lambda _, x, y: record("enter %d %d" % (x, y)))
    motion.connect("motion", lambda _, x, y: record("move %d %d" % (x, y)))
    window.add_controller(motion)
    window.present()
    GLib.timeout_add(200, lambda: record("ready"))
app.connect("activate", activate)
app.run([])
"#;

fn wait_for(kiosk: &IsolatedKioskSession, expected: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let contents =
            std::fs::read_to_string(kiosk.xdg_runtime_dir().join("events")).unwrap_or_default();
        if contents.contains(expected) {
            return contents;
        }
        assert!(
            Instant::now() < deadline,
            "Missing {expected} in {contents:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn injector(kiosk: &IsolatedKioskSession) -> X11XTestInjector {
    X11XTestInjector::connect(X11XTestConfig::new(
        kiosk.x11_display(),
        kiosk.width(),
        kiosk.height(),
    ))
    .unwrap()
    .with_viewport(kiosk.viewport())
    .with_display_guard(kiosk.display_guard())
}

fn capture_static_surface(kiosk: &IsolatedKioskSession) -> Vec<u8> {
    // Let Weston finish compositing, then read the same source used by the encoder.
    std::thread::sleep(Duration::from_millis(150));
    let output = std::process::Command::new("gst-launch-1.0")
        .args([
            "-q",
            "ximagesrc",
            &format!("display-name={}", kiosk.x11_display()),
            &format!("endx={}", kiosk.width() - 1),
            &format!("endy={}", kiosk.height() - 1),
            "show-pointer=false",
            "use-damage=false",
            "num-buffers=1",
            "!",
            "fdsink",
        ])
        .output()
        .unwrap();
    assert!(output.status.success() && !output.stdout.is_empty());
    output.stdout
}

#[test]
#[ignore = "requires Xvfb, Weston, XTest, Python GTK4 and GStreamer x264"]
fn concurrent_app_windows_receive_independent_pointer_and_keyboard_input() {
    let mut first = IsolatedKioskSession::start(960, 600).unwrap();
    let mut second = IsolatedKioskSession::start(960, 600).unwrap();
    assert_ne!(first.x11_display(), second.x11_display());
    assert_ne!(first.xdg_runtime_dir(), second.xdg_runtime_dir());
    assert!(first.spawn_app("/missing/quickmote-test-app", &[]).is_err());
    for kiosk in [&mut first, &mut second] {
        assert_ne!(
            Some(kiosk.xdg_runtime_dir().as_os_str()),
            std::env::var_os("XDG_RUNTIME_DIR").as_deref()
        );
        kiosk
            .spawn_app("python3", &["-c".into(), TEST_APP.into()])
            .unwrap();
        wait_for(kiosk, "ready");
    }

    let mut a = injector(&first);
    let mut b = injector(&second);
    for (input, kiosk) in [(&mut a, &first), (&mut b, &second)] {
        input.move_pointer_absolute(32768, 32768).unwrap();
        wait_for(kiosk, "480 300");
    }
    for (input, x, key) in [(&mut a, 16384, evdev::KEY_A), (&mut b, 49152, evdev::KEY_B)] {
        input.move_pointer_absolute(x, 32768).unwrap();
        for state in [ButtonState::Pressed, ButtonState::Released] {
            input
                .mouse_button(MouseButton::Left, state, x, 32768)
                .unwrap();
        }
        for state in [KeyState::Pressed, KeyState::Released] {
            input.key_event(key, state, ModifierFlags::empty()).unwrap();
        }
    }
    let one = wait_for(&first, "key a");
    let two = wait_for(&second, "key b");
    assert!(
        one.contains("move 240") && one.contains("click 240") && !one.contains("key b"),
        "{one}"
    );
    assert!(
        two.contains("move 719") && two.contains("click 719") && !two.contains("key a"),
        "{two}"
    );

    let before = capture_static_surface(&first);
    a.move_pointer_absolute(49152, 32768).unwrap();
    wait_for(&first, "move 719");
    let local_cursor = IsolatedKioskSession::supports_local_cursor();
    assert_eq!(
        before == capture_static_surface(&first),
        local_cursor,
        "the host must draw the pointer only in embedded mode"
    );

    let config = IsolatedKioskConfig {
        width: first.width(),
        height: first.height(),
        fps: 15,
        encoder_preference: DirectEncoderPreference::X264,
        ..Default::default()
    };
    let mut capture = X11EncodedCaptureSource::connect_with_kiosk(config, first).unwrap();
    assert!(!capture.next_encoded_frame().unwrap().payload.is_empty());
    // Keep the original application, input connection and frame sequence alive.
    // The second window must not move, even when the first becomes much wider.
    for (width, height, click) in [(1650, 740, "click 1237 370"), (800, 600, "click 599 300")] {
        capture.request_resize(width, height).unwrap();
        let mut got_idr = false;
        for _ in 0..45 {
            let frame = capture.next_encoded_frame().unwrap();
            let kiosk = capture.kiosk().unwrap();
            if frame.is_keyframe && (kiosk.width(), kiosk.height()) == (width, height) {
                got_idr = true;
                break;
            }
        }
        assert!(got_idr, "no keyframe for {width}x{height}");
        let kiosk = capture.kiosk().unwrap();
        wait_for(kiosk, &format!("size {width} {height}"));
        for state in [ButtonState::Pressed, ButtonState::Released] {
            a.mouse_button(MouseButton::Left, state, 49152, 32768)
                .unwrap();
        }
        wait_for(kiosk, click);
        let before = capture_static_surface(kiosk);
        a.move_pointer_absolute(16384, 32768).unwrap();
        assert_eq!(
            before == capture_static_surface(kiosk),
            local_cursor,
            "cursor mode changed after resize to {width}x{height}"
        );
        assert_eq!((second.width(), second.height()), (960, 600));
    }
    capture.stop();
    // Closing a stream before XCloseDisplay must not take down the host or its siblings.
    drop(a);
    b.move_pointer_absolute(16384, 32768).unwrap();
    wait_for(&second, "move 240");
}
