use quickmote_media::Codec;
use quickmote_protocol::{
    negotiate_session, FeatureFlags, NegotiatedSession, NegotiationError, NegotiationOffer,
    ProtocolVersion,
};

fn offer(
    min: (u16, u16),
    max: (u16, u16),
    features: FeatureFlags,
    codecs: Vec<Codec>,
) -> NegotiationOffer {
    NegotiationOffer {
        min_version: ProtocolVersion::new(min.0, min.1),
        max_version: ProtocolVersion::new(max.0, max.1),
        features,
        codecs,
        app_version: "0.1.0".to_string(),
    }
}

#[test]
fn protocol_version_ordering_and_display() {
    assert_eq!(
        ProtocolVersion::CURRENT,
        ProtocolVersion { major: 1, minor: 0 }
    );
    assert_eq!(ProtocolVersion::CURRENT.to_string(), "1.0");
    assert_eq!(ProtocolVersion::new(2, 13).to_string(), "2.13");

    assert!(ProtocolVersion::new(1, 0) < ProtocolVersion::new(1, 1));
    assert!(ProtocolVersion::new(1, 9) < ProtocolVersion::new(2, 0));
    assert_eq!(ProtocolVersion::new(1, 2), ProtocolVersion::new(1, 2));
}

#[test]
fn feature_flags_bitmask_operations() {
    assert_eq!(FeatureFlags::empty().bits(), 0);

    let all = [
        FeatureFlags::VIDEO_H264,
        FeatureFlags::VIDEO_HEVC,
        FeatureFlags::VIDEO_AV1,
        FeatureFlags::KEYFRAME_REQUEST,
        FeatureFlags::DIAGNOSTICS,
        FeatureFlags::INPUT_CONTROL,
        FeatureFlags::CLIPBOARD_TEXT,
        FeatureFlags::FILE_TRANSFER,
        FeatureFlags::VIDEO_FEC,
        FeatureFlags::TOUCHPAD_MULTITOUCH,
    ];

    // Every defined feature flag must occupy a distinct single bit.
    let mut combined = FeatureFlags::empty();
    for flag in all {
        assert_eq!(flag.bits().count_ones(), 1);
        assert!(!combined.contains(flag));
        combined = combined.union(flag);
        assert!(combined.contains(flag));
    }

    let left = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::DIAGNOSTICS);
    let right = FeatureFlags::VIDEO_H264
        .union(FeatureFlags::KEYFRAME_REQUEST)
        .union(FeatureFlags::CLIPBOARD_TEXT);

    let common = left.intersection(right);
    assert!(common.contains(FeatureFlags::VIDEO_H264));
    assert!(common.contains(FeatureFlags::KEYFRAME_REQUEST));
    assert!(!common.contains(FeatureFlags::DIAGNOSTICS));
    assert!(!common.contains(FeatureFlags::CLIPBOARD_TEXT));

    let raw = FeatureFlags::from_bits(common.bits());
    assert_eq!(raw, common);
}

#[test]
fn negotiate_selects_highest_common_version_intersects_features_and_picks_host_codec() {
    let client = offer(
        (1, 0),
        (1, 3),
        FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::CLIPBOARD_TEXT),
        vec![Codec::Hevc, Codec::H264],
    );
    let host = offer(
        (1, 1),
        (1, 2),
        FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::FILE_TRANSFER),
        vec![Codec::H264, Codec::Hevc],
    );

    let session = negotiate_session(&client, &host).expect("negotiation should succeed");
    assert_eq!(
        session,
        NegotiatedSession {
            version: ProtocolVersion::new(1, 2),
            active_features: FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
            codec: Codec::H264,
        }
    );
}

#[test]
fn negotiate_succeeds_across_different_minor_versions_disabling_unavailable_features() {
    let older_client = offer(
        (1, 0),
        (1, 0),
        FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST),
        vec![Codec::H264],
    );
    let newer_host = offer(
        (1, 0),
        (1, 4),
        FeatureFlags::VIDEO_H264
            .union(FeatureFlags::KEYFRAME_REQUEST)
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::FILE_TRANSFER),
        vec![Codec::Av1, Codec::H264],
    );

    let session = negotiate_session(&older_client, &newer_host).expect("should negotiate 1.0");
    assert_eq!(session.version, ProtocolVersion::new(1, 0));
    assert_eq!(
        session.active_features,
        FeatureFlags::VIDEO_H264.union(FeatureFlags::KEYFRAME_REQUEST)
    );
    assert_eq!(session.codec, Codec::H264);
}

#[test]
fn negotiate_rejects_invalid_version_ranges() {
    let bad_client = offer((2, 0), (1, 0), FeatureFlags::VIDEO_H264, vec![Codec::H264]);
    let good_host = offer((1, 0), (1, 0), FeatureFlags::VIDEO_H264, vec![Codec::H264]);

    let err = negotiate_session(&bad_client, &good_host).unwrap_err();
    assert_eq!(
        err,
        NegotiationError::InvalidRange {
            side: "client",
            min: ProtocolVersion::new(2, 0),
            max: ProtocolVersion::new(1, 0),
        }
    );
    assert!(err.to_string().contains("client"));

    let bad_host = offer((1, 5), (1, 2), FeatureFlags::VIDEO_H264, vec![Codec::H264]);
    let good_client = offer((1, 0), (1, 5), FeatureFlags::VIDEO_H264, vec![Codec::H264]);
    let err = negotiate_session(&good_client, &bad_host).unwrap_err();
    assert_eq!(
        err,
        NegotiationError::InvalidRange {
            side: "host",
            min: ProtocolVersion::new(1, 5),
            max: ProtocolVersion::new(1, 2),
        }
    );
    assert!(err.to_string().contains("host"));
}

#[test]
fn negotiate_reports_client_needs_update_when_client_max_below_host_min() {
    let old_client = offer((1, 0), (1, 2), FeatureFlags::VIDEO_H264, vec![Codec::H264]);
    let new_host = offer((2, 0), (2, 1), FeatureFlags::VIDEO_H264, vec![Codec::H264]);

    let err = negotiate_session(&old_client, &new_host).unwrap_err();
    assert_eq!(
        err,
        NegotiationError::ClientNeedsUpdate {
            client_max: ProtocolVersion::new(1, 2),
            host_min: ProtocolVersion::new(2, 0),
        }
    );
    let msg = err.to_string().to_lowercase();
    assert!(msg.contains("client"));
    assert!(msg.contains("update"));
}

#[test]
fn negotiate_reports_host_needs_update_when_host_max_below_client_min() {
    let new_client = offer((2, 0), (2, 3), FeatureFlags::VIDEO_H264, vec![Codec::H264]);
    let old_host = offer((1, 0), (1, 4), FeatureFlags::VIDEO_H264, vec![Codec::H264]);

    let err = negotiate_session(&new_client, &old_host).unwrap_err();
    assert_eq!(
        err,
        NegotiationError::HostNeedsUpdate {
            client_min: ProtocolVersion::new(2, 0),
            host_max: ProtocolVersion::new(1, 4),
        }
    );
    let msg = err.to_string().to_lowercase();
    assert!(msg.contains("host"));
    assert!(msg.contains("update"));
}

#[test]
fn negotiate_reports_no_common_codec() {
    let client = offer((1, 0), (1, 0), FeatureFlags::VIDEO_AV1, vec![Codec::Av1]);
    let host = offer(
        (1, 0),
        (1, 0),
        FeatureFlags::VIDEO_H264,
        vec![Codec::H264, Codec::Hevc],
    );

    let err = negotiate_session(&client, &host).unwrap_err();
    assert_eq!(
        err,
        NegotiationError::NoCommonCodec {
            client_codecs: vec![Codec::Av1],
            host_codecs: vec![Codec::H264, Codec::Hevc],
        }
    );
    assert!(err.to_string().to_lowercase().contains("codec"));
}

#[test]
fn touchpad_multitouch_feature_flag_negotiates_via_intersection() {
    assert_eq!(FeatureFlags::TOUCHPAD_MULTITOUCH.bits(), 1 << 9);
    assert_ne!(
        FeatureFlags::TOUCHPAD_MULTITOUCH.bits(),
        FeatureFlags::VIDEO_FEC.bits()
    );

    let both_client = offer(
        (1, 0),
        (1, 0),
        FeatureFlags::VIDEO_H264
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::TOUCHPAD_MULTITOUCH),
        vec![Codec::H264],
    );
    let both_host = offer(
        (1, 0),
        (1, 0),
        FeatureFlags::VIDEO_H264
            .union(FeatureFlags::INPUT_CONTROL)
            .union(FeatureFlags::TOUCHPAD_MULTITOUCH),
        vec![Codec::H264],
    );
    let session = negotiate_session(&both_client, &both_host).expect("negotiation should succeed");
    assert!(session
        .active_features
        .contains(FeatureFlags::TOUCHPAD_MULTITOUCH));

    let legacy_host = offer(
        (1, 0),
        (1, 0),
        FeatureFlags::VIDEO_H264.union(FeatureFlags::INPUT_CONTROL),
        vec![Codec::H264],
    );
    let legacy_session =
        negotiate_session(&both_client, &legacy_host).expect("negotiation should succeed");
    assert!(!legacy_session
        .active_features
        .contains(FeatureFlags::TOUCHPAD_MULTITOUCH));
    assert!(legacy_session
        .active_features
        .contains(FeatureFlags::INPUT_CONTROL));
}
