use std::error::Error;

use quickmote_capture::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource,
};

#[test]
fn pixel_format_bytes_per_frame_matches_worked_examples() {
    assert_eq!(
        CapturePixelFormat::Bgra8.bytes_per_frame(1920, 1080),
        Some(1920 * 1080 * 4)
    );
    assert_eq!(
        CapturePixelFormat::Rgb24.bytes_per_frame(640, 480),
        Some(640 * 480 * 3)
    );
    assert_eq!(
        CapturePixelFormat::Nv12.bytes_per_frame(1920, 1080),
        Some(3_110_400)
    );
    assert_eq!(CapturePixelFormat::Nv12.bytes_per_frame(4, 2), Some(12));

    // Reject zero dimensions and odd NV12 dimensions.
    assert_eq!(CapturePixelFormat::Bgra8.bytes_per_frame(0, 1080), None);
    assert_eq!(CapturePixelFormat::Rgb24.bytes_per_frame(640, 0), None);
    assert_eq!(CapturePixelFormat::Nv12.bytes_per_frame(3, 2), None);
    assert_eq!(CapturePixelFormat::Nv12.bytes_per_frame(4, 3), None);

    assert_eq!(CapturePixelFormat::Bgra8.as_str(), "bgra8");
    assert_eq!(CapturePixelFormat::Rgb24.as_str(), "rgb24");
    assert_eq!(CapturePixelFormat::Nv12.as_str(), "nv12");
}

#[test]
fn source_kind_and_captured_frame_duration_behave_as_specified() {
    assert_eq!(CaptureSourceKind::Synthetic.as_str(), "synthetic");
    assert_eq!(
        CaptureSourceKind::WaylandPortalPipeWire.as_str(),
        "wayland-portal-pipewire"
    );
    assert_eq!(CaptureSourceKind::X11Grab.as_str(), "x11grab");
    assert_eq!(
        CaptureSourceKind::HeadlessVirtual.as_str(),
        "headless-virtual"
    );

    let frame = CapturedFrame {
        sequence: 7,
        width: 2,
        height: 2,
        pixel_format: CapturePixelFormat::Bgra8,
        capture_start_us: 1_000,
        capture_done_us: 2_350,
        data: vec![0; 16],
    };
    assert_eq!(frame.capture_duration_us(), 1_350);

    // Saturates cleanly if clocks are skewed.
    let skewed = CapturedFrame {
        capture_start_us: 5_000,
        capture_done_us: 4_000,
        ..frame
    };
    assert_eq!(skewed.capture_duration_us(), 0);
}

#[test]
fn capture_error_variants_implement_display_and_std_error() {
    let errors: Vec<CaptureError> = vec![
        CaptureError::InvalidConfig("bad width".into()),
        CaptureError::SessionLocked("screen locked".into()),
        CaptureError::NoActiveSession("no graphical session".into()),
        CaptureError::PermissionDenied("user cancelled".into()),
        CaptureError::HeadlessNoVirtualOutput("no monitor".into()),
        CaptureError::RestoreTokenRejected("expired token".into()),
        CaptureError::BackendUnavailable("no portal".into()),
        CaptureError::EndOfStream,
        CaptureError::Io("broken pipe".into()),
    ];

    for err in errors {
        let dyn_err: &dyn Error = &err;
        assert!(!dyn_err.to_string().is_empty());
    }
}

struct StubSource {
    info: CaptureSourceInfo,
    stopped: bool,
}

impl FrameSource for StubSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        Ok(CapturedFrame {
            sequence: 0,
            width: self.info.width,
            height: self.info.height,
            pixel_format: self.info.pixel_format,
            capture_start_us: 10,
            capture_done_us: 25,
            data: vec![0; 16],
        })
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

#[test]
fn frame_source_trait_supports_pull_and_stop() {
    let mut source = StubSource {
        info: CaptureSourceInfo {
            kind: CaptureSourceKind::Synthetic,
            width: 2,
            height: 2,
            fps: 60,
            pixel_format: CapturePixelFormat::Bgra8,
            display_id: "stub-0".into(),
            used_restore_token: false,
            display_picker_shown: false,
        },
        stopped: false,
    };

    assert_eq!(source.source_info().display_id, "stub-0");
    let frame = source.next_frame().expect("first frame should succeed");
    assert_eq!(frame.capture_duration_us(), 15);
    source.stop();
    assert_eq!(source.next_frame(), Err(CaptureError::EndOfStream));
}
