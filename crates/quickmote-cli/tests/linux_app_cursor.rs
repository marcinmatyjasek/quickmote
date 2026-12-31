//! Live Linux cursor check using the same private display and X11 source as app streaming.
#![cfg(target_os = "linux")]

use std::process::Command;
use std::time::{Duration, Instant};

use quickmote_capture::IsolatedKioskSession;
use quickmote_input::{InputInjector, X11XTestConfig, X11XTestInjector};

// A browser can use its own cursor texture even when the desktop theme is transparent.
const TEST_APP: &str = r#"
import os, gi
os.environ.update(GTK_A11Y="none", GSK_RENDERER="cairo", GDK_DEBUG="no-portals")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GLib, Gtk
app = Gtk.Application(application_id="org.example.QuickmoteCursorTest")
def activate(app):
    window = Gtk.ApplicationWindow(application=app, decorated=False)
    area = Gtk.DrawingArea()
    window.set_child(area)
    pixels = GLib.Bytes.new(bytes((255, 0, 0, 255)) * 16 * 16)
    texture = Gdk.MemoryTexture.new(16, 16, Gdk.MemoryFormat.R8G8B8A8, pixels, 64)
    area.set_cursor(Gdk.Cursor.new_from_texture(texture, 0, 0, None))
    # Change the background on motion so an empty or stale frame cannot pass.
    css = Gtk.CssProvider()
    css.load_from_data(b".left { background: lime; } .right { background: blue; }")
    Gtk.StyleContext.add_provider_for_display(window.get_display(), css, 600)
    motion = Gtk.EventControllerMotion()
    def moved(_, x, y):
        area.set_css_classes(["left" if x < 480 else "right"])
    motion.connect("enter", moved)
    motion.connect("motion", moved)
    area.add_controller(motion)
    window.present()
app.connect("activate", activate)
app.run([])
"#;

fn capture(kiosk: &IsolatedKioskSession) -> Vec<u8> {
    let frame = Command::new("gst-launch-1.0")
        .args([
            "-q",
            "ximagesrc",
            &format!("display-name={}", kiosk.x11_display()),
            "endx=959",
            "endy=599",
            "show-pointer=false",
            "use-damage=false",
            "num-buffers=1",
            "!",
            "videoconvert",
            "!",
            "video/x-raw,format=RGB",
            "!",
            "fdsink",
        ])
        .output()
        .unwrap();
    assert!(frame.status.success());
    assert_eq!(frame.stdout.len(), 960 * 600 * 3);
    frame.stdout
}

fn check_cursor(client_cursor: bool, expected_pixels: usize) {
    let mut kiosk =
        IsolatedKioskSession::start_with_client_cursor(960, 600, client_cursor).unwrap();
    kiosk
        .spawn_app("python3", &["-c".into(), TEST_APP.into()])
        .unwrap();
    let mut input =
        X11XTestInjector::connect(X11XTestConfig::new(kiosk.x11_display(), 960, 600)).unwrap();
    for (x, background) in [(16384, [0, 255, 0]), (49152, [0, 0, 255])] {
        let deadline = Instant::now() + Duration::from_secs(8);
        let frame = loop {
            input.move_pointer_absolute(x, 32768).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let frame = capture(&kiosk);
            if frame[..3] == background {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "Missing app repaint after motion"
            );
        };
        let (pixels, _) = frame.as_chunks::<3>();
        let red_pixels = pixels.iter().filter(|&&pixel| pixel == [255, 0, 0]).count();
        assert_eq!(red_pixels, expected_pixels);
    }
}

#[test]
#[ignore = "run from the package's usr/bin with a matching Weston module and GTK4"]
fn custom_wayland_cursor_is_absent_from_local_cursor_video() {
    check_cursor(true, 0);
}

#[test]
#[ignore = "requires Xvfb, Weston, XTest, Python GTK4 and GStreamer"]
fn embedded_mode_keeps_one_custom_wayland_cursor() {
    check_cursor(false, 16 * 16);
}
