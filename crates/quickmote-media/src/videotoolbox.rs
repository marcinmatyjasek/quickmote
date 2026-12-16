//! In-process Apple VideoToolbox H.264 hardware encoder/decoder and cross-platform H.264
//! Annex-B <-> AVCC bitstream conversion helpers.

use crate::h264::{parse_annex_b_nals, NalUnitType};
use crate::types::MediaError;

/// Four-byte Annex-B H.264 NAL unit start code (`0x00 0x00 0x00 0x01`).
const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// H.264 filler data NAL unit type (`12`).
const NAL_TYPE_FILLER_DATA: u8 = 12;

/// Parsed H.264 Access Unit converted from Annex-B start-code framing into 4-byte length-prefixed
/// AVCC framing suitable for Apple VideoToolbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvccAccessUnit {
    /// Extracted Sequence Parameter Set (NAL type 7), if present in the Access Unit.
    pub sps: Option<Vec<u8>>,
    /// Extracted Picture Parameter Set (NAL type 8), if present in the Access Unit.
    pub pps: Option<Vec<u8>>,
    /// Concatenated 4-byte big-endian length-prefixed VCL and SEI NAL units.
    pub avcc_data: Vec<u8>,
    /// `true` if the Access Unit contains at least one IDR slice (NAL type 5).
    pub is_keyframe: bool,
}

/// Returns `true` when the in-process Apple VideoToolbox H.264 encoder and decoder are available
/// on the current target platform (`target_os = "macos"`).
#[must_use]
pub const fn is_native_videotoolbox_available() -> bool {
    cfg!(target_os = "macos")
}

/// Converts an Annex-B H.264 Access Unit (3- or 4-byte start codes) into an [`AvccAccessUnit`].
///
/// Extracts SPS (NAL type 7) and PPS (NAL type 8) parameter sets, omits Access Unit Delimiter
/// (NAL type 9) and filler data (NAL type 12) units, writes all VCL slices and SEI NAL units into
/// `avcc_data` with 4-byte big-endian length prefixes, and sets [`AvccAccessUnit::is_keyframe`]
/// when an IDR slice (NAL type 5) is present.
///
/// # Errors
///
/// Returns [`MediaError::InvalidConfig`] if `annex_b` contains no valid Annex-B NAL units or if a
/// single NAL unit exceeds `u32::MAX` bytes.
pub fn annexb_to_avcc(annex_b: &[u8]) -> Result<AvccAccessUnit, MediaError> {
    let nals = parse_annex_b_nals(annex_b);
    if nals.is_empty() {
        return Err(MediaError::InvalidConfig {
            reason: "Annex-B H.264 buffer contains no valid NAL units".to_string(),
        });
    }

    let mut sps = None;
    let mut pps = None;
    let mut is_keyframe = false;
    let mut avcc_data = Vec::with_capacity(annex_b.len());

    for nal in nals {
        if nal.payload.is_empty() {
            continue;
        }
        match nal.nal_type {
            NalUnitType::Sps => {
                sps = Some(nal.payload.to_vec());
            }
            NalUnitType::Pps => {
                pps = Some(nal.payload.to_vec());
            }
            NalUnitType::Aud | NalUnitType::Other(NAL_TYPE_FILLER_DATA) => {}
            NalUnitType::IdrSlice => {
                is_keyframe = true;
                push_avcc_nal(&mut avcc_data, nal.payload)?;
            }
            NalUnitType::NonIdrSlice | NalUnitType::Sei | NalUnitType::Other(2..=4) => {
                push_avcc_nal(&mut avcc_data, nal.payload)?;
            }
            NalUnitType::Other(_) => {}
        }
    }

    Ok(AvccAccessUnit {
        sps,
        pps,
        avcc_data,
        is_keyframe,
    })
}

fn push_avcc_nal(dest: &mut Vec<u8>, payload: &[u8]) -> Result<(), MediaError> {
    let len = u32::try_from(payload.len()).map_err(|_| MediaError::InvalidConfig {
        reason: format!(
            "H.264 NAL unit length {} exceeds 4-byte AVCC limit",
            payload.len()
        ),
    })?;
    dest.extend_from_slice(&len.to_be_bytes());
    dest.extend_from_slice(payload);
    Ok(())
}

/// Converts a 4-byte big-endian length-prefixed AVCC H.264 sample buffer into an Annex-B byte
/// stream (`00 00 00 01` start codes).
///
/// When `include_param_sets` is `true`, any non-empty `sps` and `pps` slices are prepended with
/// 4-byte Annex-B start codes ahead of the converted sample NAL units.
///
/// # Errors
///
/// Returns [`MediaError::InvalidConfig`] if `avcc` contains a truncated 4-byte length header, a
/// zero-length NAL unit, or a NAL length that extends past the end of `avcc`.
pub fn avcc_to_annexb(
    avcc: &[u8],
    sps: Option<&[u8]>,
    pps: Option<&[u8]>,
    include_param_sets: bool,
) -> Result<Vec<u8>, MediaError> {
    let param_extra = if include_param_sets {
        sps.map_or(0, |s| if s.is_empty() { 0 } else { 4 + s.len() })
            + pps.map_or(0, |p| if p.is_empty() { 0 } else { 4 + p.len() })
    } else {
        0
    };
    let mut out = Vec::with_capacity(avcc.len().saturating_add(param_extra));

    if include_param_sets {
        if let Some(sps_bytes) = sps {
            if !sps_bytes.is_empty() {
                out.extend_from_slice(&ANNEX_B_START_CODE);
                out.extend_from_slice(sps_bytes);
            }
        }
        if let Some(pps_bytes) = pps {
            if !pps_bytes.is_empty() {
                out.extend_from_slice(&ANNEX_B_START_CODE);
                out.extend_from_slice(pps_bytes);
            }
        }
    }

    let mut offset = 0usize;
    while offset < avcc.len() {
        let remaining = avcc.len() - offset;
        if remaining < 4 {
            return Err(MediaError::InvalidConfig {
                reason: format!(
                    "truncated AVCC NAL length prefix at offset {offset}: only {remaining} byte(s) remain"
                ),
            });
        }
        let nal_len = u32::from_be_bytes([
            avcc[offset],
            avcc[offset + 1],
            avcc[offset + 2],
            avcc[offset + 3],
        ]) as usize;
        offset += 4;

        if nal_len == 0 {
            return Err(MediaError::InvalidConfig {
                reason: format!("invalid zero-length AVCC NAL unit at offset {offset}"),
            });
        }

        let end = offset
            .checked_add(nal_len)
            .filter(|&end| end <= avcc.len())
            .ok_or_else(|| MediaError::InvalidConfig {
                reason: format!(
                    "truncated AVCC NAL payload at offset {offset}: declared {nal_len} bytes, only {} remain",
                    avcc.len() - offset
                ),
            })?;

        out.extend_from_slice(&ANNEX_B_START_CODE);
        out.extend_from_slice(&avcc[offset..end]);
        offset = end;
    }

    Ok(out)
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_int, c_void};
    use std::fmt;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::ptr::{self, NonNull};
    use std::slice;
    use std::sync::Mutex;
    use std::time::Instant;

    use crate::decoder::{DecodedFrame, DecoderBackendKind, DecoderConfig, VideoDecoder};
    use crate::encoder::VideoEncoder;
    use crate::h264::contains_keyframe;
    use crate::types::{
        Codec, EncodedPacket, EncoderBackendKind, EncoderConfig, MediaError, PixelFormat, RawFrame,
        VideoDimensions,
    };
    use crate::videotoolbox::{annexb_to_avcc, avcc_to_annexb};

    type OsStatus = i32;
    type CvReturn = i32;
    type OsType = u32;
    type CmVideoCodecType = u32;
    type CmBlockBufferFlags = u32;
    type CmItemCount = isize;
    type VtEncodeInfoFlags = u32;
    type VtDecodeFrameFlags = u32;
    type VtDecodeInfoFlags = u32;
    type CfIndex = isize;
    type CfNumberType = isize;
    type CfTypeRef = *const c_void;
    type CfAllocatorRef = *const c_void;
    type CfStringRef = *const c_void;
    type CfBooleanRef = *const c_void;
    type CfNumberRef = *const c_void;
    type CfDictionaryRef = *const c_void;
    type CfMutableDictionaryRef = *mut c_void;
    type CfArrayRef = *const c_void;
    type CvPixelBufferRef = *mut c_void;
    type CvImageBufferRef = *mut c_void;
    type CmBlockBufferRef = *mut c_void;
    type CmFormatDescriptionRef = *const c_void;
    type CmSampleBufferRef = *mut c_void;
    type VtSessionRef = *mut c_void;
    type VtCompressionSessionRef = *mut c_void;
    type VtDecompressionSessionRef = *mut c_void;

    const NO_ERR: OsStatus = 0;
    const VT_PROPERTY_NOT_SUPPORTED_ERR: OsStatus = -12_900;
    const CM_VIDEO_CODEC_TYPE_H264: CmVideoCodecType = u32::from_be_bytes(*b"avc1");
    const CM_BLOCK_BUFFER_ASSURE_MEMORY_NOW_FLAG: CmBlockBufferFlags = 1;
    const CV_PIXEL_FORMAT_32BGRA: OsType = u32::from_be_bytes(*b"BGRA");
    const CV_PIXEL_FORMAT_420V: OsType = u32::from_be_bytes(*b"420v");
    const CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
    const CF_NUMBER_SINT32_TYPE: CfNumberType = 3;
    const CF_NUMBER_SINT64_TYPE: CfNumberType = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CmTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CmSampleTimingInfo {
        duration: CmTime,
        presentation_time_stamp: CmTime,
        decode_time_stamp: CmTime,
    }

    type VtCompressionOutputCallback = extern "C" fn(
        output_callback_ref_con: *mut c_void,
        source_frame_ref_con: *mut c_void,
        status: OsStatus,
        info_flags: VtEncodeInfoFlags,
        sample_buffer: CmSampleBufferRef,
    );

    type VtDecompressionOutputCallback = extern "C" fn(
        decompression_output_ref_con: *mut c_void,
        source_frame_ref_con: *mut c_void,
        status: OsStatus,
        info_flags: VtDecodeInfoFlags,
        image_buffer: CvImageBufferRef,
        presentation_time_stamp: CmTime,
        presentation_duration: CmTime,
    );

    #[repr(C)]
    struct VtDecompressionOutputCallbackRecord {
        decompression_output_callback: Option<VtDecompressionOutputCallback>,
        decompression_output_ref_con: *mut c_void,
    }

    extern "C" {
        // CoreFoundation
        #[link_name = "CFRelease"]
        fn cf_release(cf: CfTypeRef);
        #[link_name = "CFNumberCreate"]
        fn cf_number_create(
            allocator: CfAllocatorRef,
            the_type: CfNumberType,
            value_ptr: *const c_void,
        ) -> CfNumberRef;
        #[link_name = "CFDictionaryCreate"]
        fn cf_dictionary_create(
            allocator: CfAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: CfIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CfDictionaryRef;
        #[link_name = "CFDictionaryGetValue"]
        fn cf_dictionary_get_value(dict: CfDictionaryRef, key: *const c_void) -> *const c_void;
        #[link_name = "CFDictionarySetValue"]
        fn cf_dictionary_set_value(
            dict: CfMutableDictionaryRef,
            key: *const c_void,
            value: *const c_void,
        );
        #[link_name = "CFArrayGetCount"]
        fn cf_array_get_count(array: CfArrayRef) -> CfIndex;
        #[link_name = "CFArrayGetValueAtIndex"]
        fn cf_array_get_value_at_index(array: CfArrayRef, idx: CfIndex) -> *const c_void;
        #[link_name = "CFBooleanGetValue"]
        fn cf_boolean_get_value(boolean: CfBooleanRef) -> u8;

        #[link_name = "kCFBooleanTrue"]
        static CF_BOOLEAN_TRUE: CfBooleanRef;
        #[link_name = "kCFBooleanFalse"]
        static CF_BOOLEAN_FALSE: CfBooleanRef;
        #[link_name = "kCFTypeDictionaryKeyCallBacks"]
        static CF_TYPE_DICTIONARY_KEY_CALLBACKS: u8;
        #[link_name = "kCFTypeDictionaryValueCallBacks"]
        static CF_TYPE_DICTIONARY_VALUE_CALLBACKS: u8;

        // CoreVideo
        #[link_name = "CVPixelBufferCreate"]
        fn cv_pixel_buffer_create(
            allocator: CfAllocatorRef,
            width: usize,
            height: usize,
            pixel_format_type: OsType,
            pixel_buffer_attributes: CfDictionaryRef,
            pixel_buffer_out: *mut CvPixelBufferRef,
        ) -> CvReturn;
        #[link_name = "CVPixelBufferLockBaseAddress"]
        fn cv_pixel_buffer_lock_base_address(
            pixel_buffer: CvPixelBufferRef,
            lock_flags: u64,
        ) -> CvReturn;
        #[link_name = "CVPixelBufferUnlockBaseAddress"]
        fn cv_pixel_buffer_unlock_base_address(
            pixel_buffer: CvPixelBufferRef,
            unlock_flags: u64,
        ) -> CvReturn;
        #[link_name = "CVPixelBufferGetBaseAddress"]
        fn cv_pixel_buffer_get_base_address(pixel_buffer: CvPixelBufferRef) -> *mut c_void;
        #[link_name = "CVPixelBufferGetBytesPerRow"]
        fn cv_pixel_buffer_get_bytes_per_row(pixel_buffer: CvPixelBufferRef) -> usize;
        #[link_name = "CVPixelBufferGetBaseAddressOfPlane"]
        fn cv_pixel_buffer_get_base_address_of_plane(
            pixel_buffer: CvPixelBufferRef,
            plane_index: usize,
        ) -> *mut c_void;
        #[link_name = "CVPixelBufferGetBytesPerRowOfPlane"]
        fn cv_pixel_buffer_get_bytes_per_row_of_plane(
            pixel_buffer: CvPixelBufferRef,
            plane_index: usize,
        ) -> usize;
        #[link_name = "CVPixelBufferGetWidth"]
        fn cv_pixel_buffer_get_width(pixel_buffer: CvPixelBufferRef) -> usize;
        #[link_name = "CVPixelBufferGetHeight"]
        fn cv_pixel_buffer_get_height(pixel_buffer: CvPixelBufferRef) -> usize;
        #[link_name = "kCVPixelBufferPixelFormatTypeKey"]
        static CV_PIXEL_BUFFER_PIXEL_FORMAT_TYPE_KEY: CfStringRef;

        // CoreMedia
        #[link_name = "CMTimeMake"]
        fn cm_time_make(value: i64, timescale: i32) -> CmTime;
        #[link_name = "kCMTimeInvalid"]
        static CM_TIME_INVALID: CmTime;
        #[link_name = "CMSampleBufferCreateReady"]
        fn cm_sample_buffer_create_ready(
            allocator: CfAllocatorRef,
            data_buffer: CmBlockBufferRef,
            format_description: CmFormatDescriptionRef,
            num_samples: CmItemCount,
            num_sample_timing_entries: CmItemCount,
            sample_timing_array: *const CmSampleTimingInfo,
            num_sample_size_entries: CmItemCount,
            sample_size_array: *const usize,
            sample_buffer_out: *mut CmSampleBufferRef,
        ) -> OsStatus;
        #[link_name = "CMSampleBufferGetFormatDescription"]
        fn cm_sample_buffer_get_format_description(
            sbuf: CmSampleBufferRef,
        ) -> CmFormatDescriptionRef;
        #[link_name = "CMSampleBufferGetDataBuffer"]
        fn cm_sample_buffer_get_data_buffer(sbuf: CmSampleBufferRef) -> CmBlockBufferRef;
        #[link_name = "CMSampleBufferGetSampleAttachmentsArray"]
        fn cm_sample_buffer_get_sample_attachments_array(
            sbuf: CmSampleBufferRef,
            create_if_necessary: u8,
        ) -> CfArrayRef;
        #[link_name = "CMBlockBufferCreateWithMemoryBlock"]
        fn cm_block_buffer_create_with_memory_block(
            structure_allocator: CfAllocatorRef,
            memory_block: *mut c_void,
            block_length: usize,
            block_allocator: CfAllocatorRef,
            custom_block_source: *const c_void,
            offset_to_data: usize,
            data_length: usize,
            flags: CmBlockBufferFlags,
            block_buffer_out: *mut CmBlockBufferRef,
        ) -> OsStatus;
        #[link_name = "CMBlockBufferReplaceDataBytes"]
        fn cm_block_buffer_replace_data_bytes(
            source_bytes: *const c_void,
            destination_buffer: CmBlockBufferRef,
            offset_into_destination: usize,
            data_length: usize,
        ) -> OsStatus;
        #[link_name = "CMBlockBufferGetDataLength"]
        fn cm_block_buffer_get_data_length(buffer: CmBlockBufferRef) -> usize;
        #[link_name = "CMBlockBufferCopyDataBytes"]
        fn cm_block_buffer_copy_data_bytes(
            source_buffer: CmBlockBufferRef,
            offset_to_data: usize,
            data_length: usize,
            destination: *mut c_void,
        ) -> OsStatus;
        #[link_name = "CMVideoFormatDescriptionCreateFromH264ParameterSets"]
        fn cm_video_format_description_create_from_h264_parameter_sets(
            allocator: CfAllocatorRef,
            parameter_set_count: usize,
            parameter_set_pointers: *const *const u8,
            parameter_set_sizes: *const usize,
            nal_unit_header_length: c_int,
            format_description_out: *mut CmFormatDescriptionRef,
        ) -> OsStatus;
        #[link_name = "CMVideoFormatDescriptionGetH264ParameterSetAtIndex"]
        fn cm_video_format_description_get_h264_parameter_set_at_index(
            video_desc: CmFormatDescriptionRef,
            parameter_set_index: usize,
            parameter_set_pointer_out: *mut *const u8,
            parameter_set_size_out: *mut usize,
            parameter_set_count_out: *mut usize,
            nal_unit_header_length_out: *mut c_int,
        ) -> OsStatus;
        #[link_name = "kCMSampleAttachmentKey_NotSync"]
        static CM_SAMPLE_ATTACHMENT_KEY_NOT_SYNC: CfStringRef;
        #[link_name = "kCMSampleAttachmentKey_DisplayImmediately"]
        static CM_SAMPLE_ATTACHMENT_KEY_DISPLAY_IMMEDIATELY: CfStringRef;

        // VideoToolbox
        #[link_name = "VTSessionSetProperty"]
        fn vt_session_set_property(
            session: VtSessionRef,
            property_key: CfStringRef,
            property_value: CfTypeRef,
        ) -> OsStatus;
        #[link_name = "VTCompressionSessionCreate"]
        fn vt_compression_session_create(
            allocator: CfAllocatorRef,
            width: i32,
            height: i32,
            codec_type: CmVideoCodecType,
            encoder_specification: CfDictionaryRef,
            source_image_buffer_attributes: CfDictionaryRef,
            compressed_data_allocator: CfAllocatorRef,
            output_callback: Option<VtCompressionOutputCallback>,
            output_callback_ref_con: *mut c_void,
            compression_session_out: *mut VtCompressionSessionRef,
        ) -> OsStatus;
        #[link_name = "VTCompressionSessionPrepareToEncodeFrames"]
        fn vt_compression_session_prepare_to_encode_frames(
            session: VtCompressionSessionRef,
        ) -> OsStatus;
        #[link_name = "VTCompressionSessionEncodeFrame"]
        fn vt_compression_session_encode_frame(
            session: VtCompressionSessionRef,
            image_buffer: CvImageBufferRef,
            presentation_time_stamp: CmTime,
            duration: CmTime,
            frame_properties: CfDictionaryRef,
            source_frame_ref_con: *mut c_void,
            info_flags_out: *mut VtEncodeInfoFlags,
        ) -> OsStatus;
        #[link_name = "VTCompressionSessionCompleteFrames"]
        fn vt_compression_session_complete_frames(
            session: VtCompressionSessionRef,
            complete_until_pts: CmTime,
        ) -> OsStatus;
        #[link_name = "VTCompressionSessionInvalidate"]
        fn vt_compression_session_invalidate(session: VtCompressionSessionRef);
        #[link_name = "VTDecompressionSessionCreate"]
        fn vt_decompression_session_create(
            allocator: CfAllocatorRef,
            video_format_description: CmFormatDescriptionRef,
            video_decoder_specification: CfDictionaryRef,
            destination_image_buffer_attributes: CfDictionaryRef,
            output_callback: *const VtDecompressionOutputCallbackRecord,
            decompression_session_out: *mut VtDecompressionSessionRef,
        ) -> OsStatus;
        #[link_name = "VTDecompressionSessionDecodeFrame"]
        fn vt_decompression_session_decode_frame(
            session: VtDecompressionSessionRef,
            sample_buffer: CmSampleBufferRef,
            decode_flags: VtDecodeFrameFlags,
            source_frame_ref_con: *mut c_void,
            info_flags_out: *mut VtDecodeInfoFlags,
        ) -> OsStatus;
        #[link_name = "VTDecompressionSessionWaitForAsynchronousFrames"]
        fn vt_decompression_session_wait_for_asynchronous_frames(
            session: VtDecompressionSessionRef,
        ) -> OsStatus;
        #[link_name = "VTDecompressionSessionInvalidate"]
        fn vt_decompression_session_invalidate(session: VtDecompressionSessionRef);

        #[link_name = "kVTCompressionPropertyKey_RealTime"]
        static VT_COMPRESSION_PROPERTY_KEY_REAL_TIME: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_AllowFrameReordering"]
        static VT_COMPRESSION_PROPERTY_KEY_ALLOW_FRAME_REORDERING: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_MaxFrameDelayCount"]
        static VT_COMPRESSION_PROPERTY_KEY_MAX_FRAME_DELAY_COUNT: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_ProfileLevel"]
        static VT_COMPRESSION_PROPERTY_KEY_PROFILE_LEVEL: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_AverageBitRate"]
        static VT_COMPRESSION_PROPERTY_KEY_AVERAGE_BIT_RATE: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_MaxKeyFrameInterval"]
        static VT_COMPRESSION_PROPERTY_KEY_MAX_KEY_FRAME_INTERVAL: CfStringRef;
        #[link_name = "kVTCompressionPropertyKey_ExpectedFrameRate"]
        static VT_COMPRESSION_PROPERTY_KEY_EXPECTED_FRAME_RATE: CfStringRef;
        #[link_name = "kVTProfileLevel_H264_High_AutoLevel"]
        static VT_PROFILE_LEVEL_H264_HIGH_AUTO_LEVEL: CfStringRef;
        #[link_name = "kVTProfileLevel_H264_Main_AutoLevel"]
        static VT_PROFILE_LEVEL_H264_MAIN_AUTO_LEVEL: CfStringRef;
        #[link_name = "kVTProfileLevel_H264_Baseline_AutoLevel"]
        static VT_PROFILE_LEVEL_H264_BASELINE_AUTO_LEVEL: CfStringRef;
        #[link_name = "kVTEncodeFrameOptionKey_ForceKeyFrame"]
        static VT_ENCODE_FRAME_OPTION_KEY_FORCE_KEY_FRAME: CfStringRef;
        #[link_name = "kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder"]
        static VT_VIDEO_DECODER_SPEC_ENABLE_HW_ACCELERATED_DECODER: CfStringRef;
        #[link_name = "kVTDecompressionPropertyKey_RealTime"]
        static VT_DECOMPRESSION_PROPERTY_KEY_REAL_TIME: CfStringRef;
    }

    /// RAII wrapper for owned CoreFoundation / CoreVideo / CoreMedia references released via
    /// `CFRelease`.
    struct OwnedCf {
        ptr: NonNull<c_void>,
    }

    impl OwnedCf {
        /// Takes ownership of a retained CoreFoundation object pointer.
        ///
        /// # Safety
        ///
        /// `ptr` must be a non-null, owned (retained) CoreFoundation object pointer.
        unsafe fn from_raw(ptr: *const c_void) -> Option<Self> {
            NonNull::new(ptr.cast_mut()).map(|nn| Self { ptr: nn })
        }

        const fn as_const_ptr(&self) -> *const c_void {
            self.ptr.as_ptr().cast_const()
        }

        const fn as_mut_ptr(&self) -> *mut c_void {
            self.ptr.as_ptr()
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` is a valid, retained CoreFoundation reference owned exclusively
            // by this guard.
            unsafe {
                cf_release(self.ptr.as_ptr().cast_const());
            }
        }
    }

    /// RAII lock guard for a locked `CVPixelBuffer` base address.
    struct PixelBufferLockGuard {
        pixel_buffer: CvPixelBufferRef,
        flags: u64,
    }

    impl PixelBufferLockGuard {
        fn lock(pixel_buffer: CvPixelBufferRef, flags: u64) -> Result<Self, MediaError> {
            // SAFETY: `pixel_buffer` is a valid `CVPixelBufferRef` held alive by the caller.
            let status = unsafe { cv_pixel_buffer_lock_base_address(pixel_buffer, flags) };
            if status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!("CVPixelBufferLockBaseAddress failed (OSStatus {status})"),
                });
            }
            Ok(Self {
                pixel_buffer,
                flags,
            })
        }
    }

    impl Drop for PixelBufferLockGuard {
        fn drop(&mut self) {
            // SAFETY: `self.pixel_buffer` was successfully locked with `self.flags` and remains
            // alive for the lifetime of this guard.
            unsafe {
                let _ = cv_pixel_buffer_unlock_base_address(self.pixel_buffer, self.flags);
            }
        }
    }

    /// RAII wrapper for `VTCompressionSessionRef` that calls `VTCompressionSessionInvalidate`
    /// followed by `CFRelease`.
    struct CompressionSessionGuard {
        ptr: NonNull<c_void>,
    }

    impl CompressionSessionGuard {
        const fn as_ptr(&self) -> VtCompressionSessionRef {
            self.ptr.as_ptr()
        }
    }

    impl Drop for CompressionSessionGuard {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` is a valid `VTCompressionSessionRef` owned exclusively by this
            // guard. Invalidating before `CFRelease` tears down internal callbacks synchronously.
            unsafe {
                vt_compression_session_invalidate(self.ptr.as_ptr());
                cf_release(self.ptr.as_ptr().cast_const());
            }
        }
    }

    fn make_cf_number_i32(value: i32) -> Result<OwnedCf, MediaError> {
        // SAFETY: `CFNumberCreate` reads `sizeof(i32)` bytes from `&value` and returns a retained
        // `CFNumberRef` (or null on allocation failure).
        let raw = unsafe {
            cf_number_create(
                ptr::null(),
                CF_NUMBER_SINT32_TYPE,
                ptr::addr_of!(value).cast(),
            )
        };
        // SAFETY: `raw` is a freshly created retained `CFNumberRef`.
        unsafe { OwnedCf::from_raw(raw) }.ok_or_else(|| MediaError::EncoderProcess {
            message: "CFNumberCreate(i32) returned null".to_string(),
        })
    }

    fn make_cf_number_i64(value: i64) -> Result<OwnedCf, MediaError> {
        // SAFETY: `CFNumberCreate` reads `sizeof(i64)` bytes from `&value` and returns a retained
        // `CFNumberRef` (or null on allocation failure).
        let raw = unsafe {
            cf_number_create(
                ptr::null(),
                CF_NUMBER_SINT64_TYPE,
                ptr::addr_of!(value).cast(),
            )
        };
        // SAFETY: `raw` is a freshly created retained `CFNumberRef`.
        unsafe { OwnedCf::from_raw(raw) }.ok_or_else(|| MediaError::EncoderProcess {
            message: "CFNumberCreate(i64) returned null".to_string(),
        })
    }

    fn make_cf_dictionary(
        keys: &[*const c_void],
        values: &[*const c_void],
    ) -> Result<OwnedCf, MediaError> {
        debug_assert_eq!(keys.len(), values.len());
        let count = CfIndex::try_from(keys.len()).map_err(|_| MediaError::InvalidConfig {
            reason: "CFDictionary entry count overflow".to_string(),
        })?;
        // SAFETY: `keys` and `values` point to valid CFTypeRef pointers of equal length `count`,
        // and the callback statics are CoreFoundation's standard CFType dictionary callbacks.
        let raw = unsafe {
            cf_dictionary_create(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                count,
                ptr::addr_of!(CF_TYPE_DICTIONARY_KEY_CALLBACKS).cast(),
                ptr::addr_of!(CF_TYPE_DICTIONARY_VALUE_CALLBACKS).cast(),
            )
        };
        // SAFETY: `raw` is a freshly created retained `CFDictionaryRef`.
        unsafe { OwnedCf::from_raw(raw) }.ok_or_else(|| MediaError::EncoderProcess {
            message: "CFDictionaryCreate returned null".to_string(),
        })
    }

    fn validate_frame_against_config(
        frame: &RawFrame,
        config: &EncoderConfig,
    ) -> Result<(), MediaError> {
        if frame.dimensions != config.dimensions {
            return Err(MediaError::InvalidDimensions {
                width: frame.dimensions.width,
                height: frame.dimensions.height,
                reason: format!(
                    "frame dimensions {}x{} do not match encoder dimensions {}x{}",
                    frame.dimensions.width,
                    frame.dimensions.height,
                    config.dimensions.width,
                    config.dimensions.height
                ),
            });
        }
        if frame.pixel_format != config.input_format {
            return Err(MediaError::InvalidConfig {
                reason: format!(
                    "frame pixel format `{}` does not match encoder input format `{}`",
                    frame.pixel_format.ffmpeg_pix_fmt(),
                    config.input_format.ffmpeg_pix_fmt()
                ),
            });
        }
        let expected = config
            .input_format
            .bytes_per_frame(config.dimensions.width, config.dimensions.height)
            .ok_or_else(|| MediaError::InvalidConfig {
                reason: "configured frame dimensions are incompatible with input pixel format"
                    .to_string(),
            })?;
        if frame.data.len() != expected {
            return Err(MediaError::FrameSizeMismatch {
                expected,
                actual: frame.data.len(),
            });
        }
        Ok(())
    }

    fn create_pixel_buffer_from_frame(frame: &RawFrame) -> Result<OwnedCf, MediaError> {
        let width = frame.dimensions.width as usize;
        let height = frame.dimensions.height as usize;
        let cv_pixel_format = match frame.pixel_format {
            PixelFormat::Bgra8 | PixelFormat::Rgb24 => CV_PIXEL_FORMAT_32BGRA,
            PixelFormat::Nv12 => CV_PIXEL_FORMAT_420V,
        };

        let mut raw_pb: CvPixelBufferRef = ptr::null_mut();
        // SAFETY: `raw_pb` is a valid out-pointer; `CVPixelBufferCreate` returns a retained
        // `CVPixelBufferRef` when status is `NO_ERR`.
        let status = unsafe {
            cv_pixel_buffer_create(
                ptr::null(),
                width,
                height,
                cv_pixel_format,
                ptr::null(),
                &mut raw_pb,
            )
        };
        if status != NO_ERR || raw_pb.is_null() {
            return Err(MediaError::EncoderProcess {
                message: format!("CVPixelBufferCreate failed (OSStatus {status})"),
            });
        }
        // SAFETY: `raw_pb` is non-null and retained by `CVPixelBufferCreate`.
        let pb = unsafe { OwnedCf::from_raw(raw_pb.cast_const()) }.ok_or_else(|| {
            MediaError::EncoderProcess {
                message: "CVPixelBufferCreate returned null buffer".to_string(),
            }
        })?;

        let _lock = PixelBufferLockGuard::lock(pb.as_mut_ptr(), 0)?;

        match frame.pixel_format {
            PixelFormat::Bgra8 => {
                // SAFETY: Pixel buffer is locked for writing with `CV_PIXEL_FORMAT_32BGRA`.
                let base =
                    unsafe { cv_pixel_buffer_get_base_address(pb.as_mut_ptr()) }.cast::<u8>();
                // SAFETY: Pixel buffer is locked and valid.
                let dst_stride = unsafe { cv_pixel_buffer_get_bytes_per_row(pb.as_mut_ptr()) };
                let row_bytes = width * 4;
                if base.is_null() || dst_stride < row_bytes {
                    return Err(MediaError::EncoderProcess {
                        message: "invalid BGRA CVPixelBuffer base address or stride".to_string(),
                    });
                }
                for row in 0..height {
                    let src_offset = row * row_bytes;
                    let dst_offset = row * dst_stride;
                    // SAFETY: `dst_offset + row_bytes <= height * dst_stride` within the locked
                    // `CVPixelBuffer` allocation, and `src_offset + row_bytes <= frame.data.len()`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            frame.data.as_ptr().add(src_offset),
                            base.add(dst_offset),
                            row_bytes,
                        );
                    }
                }
            }
            PixelFormat::Rgb24 => {
                // Convert packed RGB24 into VideoToolbox-native 32BGRA row by row.
                // SAFETY: Pixel buffer is locked for writing with `CV_PIXEL_FORMAT_32BGRA`.
                let base =
                    unsafe { cv_pixel_buffer_get_base_address(pb.as_mut_ptr()) }.cast::<u8>();
                // SAFETY: Pixel buffer is locked and valid.
                let dst_stride = unsafe { cv_pixel_buffer_get_bytes_per_row(pb.as_mut_ptr()) };
                let dst_row_bytes = width * 4;
                let src_row_bytes = width * 3;
                if base.is_null() || dst_stride < dst_row_bytes {
                    return Err(MediaError::EncoderProcess {
                        message:
                            "invalid BGRA CVPixelBuffer base address or stride for RGB24 input"
                                .to_string(),
                    });
                }
                for row in 0..height {
                    let src_row = &frame.data[row * src_row_bytes..(row + 1) * src_row_bytes];
                    // SAFETY: `row * dst_stride + dst_row_bytes` is within the locked buffer.
                    let dst_row = unsafe {
                        slice::from_raw_parts_mut(base.add(row * dst_stride), dst_row_bytes)
                    };
                    let (src_pixels, _) = src_row.as_chunks::<3>();
                    let (dst_pixels, _) = dst_row.as_chunks_mut::<4>();
                    for (src_px, dst_px) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
                        dst_px[0] = src_px[2]; // B
                        dst_px[1] = src_px[1]; // G
                        dst_px[2] = src_px[0]; // R
                        dst_px[3] = 0xFF; // A
                    }
                }
            }
            PixelFormat::Nv12 => {
                let y_plane_len = width * height;
                let uv_height = height / 2;
                // SAFETY: Pixel buffer is locked for writing with bi-planar `420v`.
                let y_base =
                    unsafe { cv_pixel_buffer_get_base_address_of_plane(pb.as_mut_ptr(), 0) }
                        .cast::<u8>();
                // SAFETY: Pixel buffer is locked and valid.
                let y_stride =
                    unsafe { cv_pixel_buffer_get_bytes_per_row_of_plane(pb.as_mut_ptr(), 0) };
                // SAFETY: Pixel buffer is locked for writing with bi-planar `420v`.
                let uv_base =
                    unsafe { cv_pixel_buffer_get_base_address_of_plane(pb.as_mut_ptr(), 1) }
                        .cast::<u8>();
                // SAFETY: Pixel buffer is locked and valid.
                let uv_stride =
                    unsafe { cv_pixel_buffer_get_bytes_per_row_of_plane(pb.as_mut_ptr(), 1) };

                if y_base.is_null() || uv_base.is_null() || y_stride < width || uv_stride < width {
                    return Err(MediaError::EncoderProcess {
                        message: "invalid NV12 CVPixelBuffer plane addresses or strides"
                            .to_string(),
                    });
                }

                for row in 0..height {
                    // SAFETY: Source and destination row slices are within bounds of `frame.data`
                    // and the locked NV12 Y plane respectively.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            frame.data.as_ptr().add(row * width),
                            y_base.add(row * y_stride),
                            width,
                        );
                    }
                }
                for row in 0..uv_height {
                    // SAFETY: Source and destination row slices are within bounds of `frame.data`
                    // and the locked NV12 UV plane respectively.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            frame.data.as_ptr().add(y_plane_len + row * width),
                            uv_base.add(row * uv_stride),
                            width,
                        );
                    }
                }
            }
        }

        drop(_lock);
        Ok(pb)
    }

    struct EncodedSample {
        payload: Vec<u8>,
        is_keyframe: bool,
    }

    #[derive(Default)]
    struct EncoderCallbackBuffer {
        samples: Vec<EncodedSample>,
        error: Option<String>,
    }

    struct EncoderCallbackState {
        buffer: Mutex<EncoderCallbackBuffer>,
    }

    impl EncoderCallbackState {
        fn new() -> Self {
            Self {
                buffer: Mutex::new(EncoderCallbackBuffer::default()),
            }
        }
    }

    fn extract_h264_parameter_set(
        format_desc: CmFormatDescriptionRef,
        index: usize,
    ) -> Option<Vec<u8>> {
        if format_desc.is_null() {
            return None;
        }
        let mut ptr_out: *const u8 = ptr::null();
        let mut size_out: usize = 0;
        // SAFETY: `format_desc` is a valid `CMFormatDescriptionRef` borrowed from `CMSampleBuffer`.
        let status = unsafe {
            cm_video_format_description_get_h264_parameter_set_at_index(
                format_desc,
                index,
                &mut ptr_out,
                &mut size_out,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status != NO_ERR || ptr_out.is_null() || size_out == 0 {
            return None;
        }
        // SAFETY: VideoToolbox guarantees `ptr_out` points to `size_out` valid bytes for the
        // lifetime of `format_desc`.
        Some(unsafe { slice::from_raw_parts(ptr_out, size_out) }.to_vec())
    }

    fn sample_buffer_is_sync(sample_buffer: CmSampleBufferRef) -> bool {
        // SAFETY: `sample_buffer` is a valid `CMSampleBufferRef` from the compression callback.
        let attachments =
            unsafe { cm_sample_buffer_get_sample_attachments_array(sample_buffer, 0) };
        if attachments.is_null() {
            return true;
        }
        // SAFETY: `attachments` is a non-null `CFArrayRef`.
        if unsafe { cf_array_get_count(attachments) } <= 0 {
            return true;
        }
        // SAFETY: Index 0 is in bounds because count > 0.
        let dict = unsafe { cf_array_get_value_at_index(attachments, 0) };
        if dict.is_null() {
            return true;
        }
        // SAFETY: `dict` is a valid `CFDictionaryRef` and `CM_SAMPLE_ATTACHMENT_KEY_NOT_SYNC` is
        // a valid `CFStringRef`.
        let not_sync = unsafe { cf_dictionary_get_value(dict, CM_SAMPLE_ATTACHMENT_KEY_NOT_SYNC) };
        if not_sync.is_null() {
            return true;
        }
        // SAFETY: `not_sync` is a `CFBooleanRef` per Apple CoreMedia documentation.
        unsafe { cf_boolean_get_value(not_sync) == 0 }
    }

    fn avcc_contains_idr(avcc: &[u8]) -> bool {
        let mut offset = 0usize;
        while offset + 4 <= avcc.len() {
            let nal_len = u32::from_be_bytes([
                avcc[offset],
                avcc[offset + 1],
                avcc[offset + 2],
                avcc[offset + 3],
            ]) as usize;
            offset += 4;
            if nal_len == 0
                || offset
                    .checked_add(nal_len)
                    .is_none_or(|end| end > avcc.len())
            {
                break;
            }
            if (avcc[offset] & 0x1F) == 5 {
                return true;
            }
            offset += nal_len;
        }
        false
    }

    extern "C" fn compression_output_callback(
        output_callback_ref_con: *mut c_void,
        _source_frame_ref_con: *mut c_void,
        status: OsStatus,
        _info_flags: VtEncodeInfoFlags,
        sample_buffer: CmSampleBufferRef,
    ) {
        if output_callback_ref_con.is_null() {
            return;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `output_callback_ref_con` is the heap-pinned `EncoderCallbackState` pointer
            // kept alive until after `VTCompressionSessionInvalidate` completes in `Drop`.
            let state = unsafe { &*output_callback_ref_con.cast::<EncoderCallbackState>() };
            let Ok(mut guard) = state.buffer.lock() else {
                return;
            };

            if status != NO_ERR {
                guard.error = Some(format!(
                    "VideoToolbox compression callback error (OSStatus {status})"
                ));
                return;
            }
            if sample_buffer.is_null() {
                return;
            }

            // SAFETY: `sample_buffer` is non-null and valid for the duration of the callback.
            let block_buffer = unsafe { cm_sample_buffer_get_data_buffer(sample_buffer) };
            if block_buffer.is_null() {
                return;
            }
            // SAFETY: `block_buffer` is a valid `CMBlockBufferRef`.
            let data_len = unsafe { cm_block_buffer_get_data_length(block_buffer) };
            if data_len == 0 {
                return;
            }

            let mut avcc = vec![0u8; data_len];
            // SAFETY: `avcc` has capacity and length `data_len`; `CMBlockBufferCopyDataBytes`
            // copies `data_len` bytes starting at offset 0.
            let copy_status = unsafe {
                cm_block_buffer_copy_data_bytes(block_buffer, 0, data_len, avcc.as_mut_ptr().cast())
            };
            if copy_status != NO_ERR {
                guard.error = Some(format!(
                    "CMBlockBufferCopyDataBytes failed (OSStatus {copy_status})"
                ));
                return;
            }

            let is_keyframe = sample_buffer_is_sync(sample_buffer) || avcc_contains_idr(&avcc);
            // SAFETY: `sample_buffer` is non-null and valid.
            let format_desc = unsafe { cm_sample_buffer_get_format_description(sample_buffer) };
            let sps = if is_keyframe {
                extract_h264_parameter_set(format_desc, 0)
            } else {
                None
            };
            let pps = if is_keyframe {
                extract_h264_parameter_set(format_desc, 1)
            } else {
                None
            };

            match avcc_to_annexb(&avcc, sps.as_deref(), pps.as_deref(), is_keyframe) {
                Ok(payload) => {
                    let is_keyframe = is_keyframe || contains_keyframe(&payload);
                    guard.samples.push(EncodedSample {
                        payload,
                        is_keyframe,
                    });
                }
                Err(err) => {
                    guard.error =
                        Some(format!("failed converting VideoToolbox AVCC sample: {err}"));
                }
            }
        }));
    }

    /// Heap-allocated callback state owned via a raw [`NonNull`] pointer rather than [`Box`] so
    /// moving the owning session or taking `&mut self` never asserts LLVM `noalias` uniqueness
    /// against the `ref_con` pointer held by VideoToolbox callbacks.
    struct RawBoxState<T> {
        ptr: NonNull<T>,
    }

    impl<T> RawBoxState<T> {
        fn new(value: T) -> Self {
            let raw = Box::into_raw(Box::new(value));
            // SAFETY: `Box::into_raw` never returns a null pointer.
            let ptr = unsafe { NonNull::new_unchecked(raw) };
            Self { ptr }
        }

        const fn as_ref_con(&self) -> *mut c_void {
            self.ptr.as_ptr().cast::<c_void>()
        }

        const fn get(&self) -> &T {
            // SAFETY: `self.ptr` points to a valid heap allocation created by `Box::into_raw`
            // that stays alive until `Drop` runs after the VideoToolbox session is invalidated.
            // Shared references are sound because inner fields are synchronized behind a `Mutex`.
            unsafe { self.ptr.as_ref() }
        }
    }

    impl<T> Drop for RawBoxState<T> {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` was allocated via `Box::into_raw` and is reclaimed exactly once,
            // strictly after any VideoToolbox session referencing `ref_con` has been invalidated.
            unsafe {
                drop(Box::from_raw(self.ptr.as_ptr()));
            }
        }
    }

    /// In-process Apple VideoToolbox H.264 hardware encoder implementing [`VideoEncoder`] with
    /// synchronous per-frame completion and zero multi-frame buffering.
    pub struct NativeVideoToolboxEncoder {
        config: EncoderConfig,
        // `session` must be invalidated and released before `callback_state` is dropped.
        session: Option<CompressionSessionGuard>,
        callback_state: RawBoxState<EncoderCallbackState>,
        frames_encoded: u64,
        force_next_keyframe: bool,
    }

    // SAFETY: `NativeVideoToolboxEncoder` owns its `VTCompressionSessionRef` exclusively and only
    // accesses it through `&mut self`. The callback state is heap-pinned behind a `Mutex` and
    // outlives `VTCompressionSessionInvalidate` in `Drop`.
    unsafe impl Send for NativeVideoToolboxEncoder {}

    impl fmt::Debug for NativeVideoToolboxEncoder {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("NativeVideoToolboxEncoder")
                .field("config", &self.config)
                .field("frames_encoded", &self.frames_encoded)
                .field("force_next_keyframe", &self.force_next_keyframe)
                .finish_non_exhaustive()
        }
    }

    impl Drop for NativeVideoToolboxEncoder {
        fn drop(&mut self) {
            // Explicitly invalidate and release the session before `callback_state` drops.
            self.session.take();
        }
    }

    impl NativeVideoToolboxEncoder {
        /// Creates a new in-process Apple VideoToolbox H.264 encoder configured for low-latency
        /// real-time streaming (zero B-frames, zero frame delay queue).
        ///
        /// # Errors
        ///
        /// Returns [`MediaError::InvalidDimensions`] or [`MediaError::InvalidConfig`] if `config`
        /// fails validation, or [`MediaError::EncoderProcess`] if VideoToolbox session creation or
        /// configuration fails.
        pub fn new(config: EncoderConfig) -> Result<Self, MediaError> {
            config.validate()?;

            let width = i32::try_from(config.dimensions.width).map_err(|_| {
                MediaError::InvalidDimensions {
                    width: config.dimensions.width,
                    height: config.dimensions.height,
                    reason: "width exceeds VideoToolbox i32 range".to_string(),
                }
            })?;
            let height = i32::try_from(config.dimensions.height).map_err(|_| {
                MediaError::InvalidDimensions {
                    width: config.dimensions.width,
                    height: config.dimensions.height,
                    reason: "height exceeds VideoToolbox i32 range".to_string(),
                }
            })?;

            let callback_state = RawBoxState::new(EncoderCallbackState::new());
            let ref_con = callback_state.as_ref_con();

            let mut session_raw: VtCompressionSessionRef = ptr::null_mut();
            // SAFETY: All pointers are valid; `ref_con` points to the heap-allocated
            // `callback_state` that will be stored in `Self` and outlive session invalidation.
            let create_status = unsafe {
                vt_compression_session_create(
                    ptr::null(),
                    width,
                    height,
                    CM_VIDEO_CODEC_TYPE_H264,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    Some(compression_output_callback),
                    ref_con,
                    &mut session_raw,
                )
            };
            if create_status != NO_ERR || session_raw.is_null() {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTCompressionSessionCreate failed (OSStatus {create_status})"
                    ),
                });
            }

            let session = CompressionSessionGuard {
                ptr: NonNull::new(session_raw).ok_or_else(|| MediaError::EncoderProcess {
                    message: "VTCompressionSessionCreate returned null session".to_string(),
                })?,
            };

            configure_compression_session(session.as_ptr(), &config)?;

            // SAFETY: `session` is valid and configured.
            let prep_status =
                unsafe { vt_compression_session_prepare_to_encode_frames(session.as_ptr()) };
            if prep_status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTCompressionSessionPrepareToEncodeFrames failed (OSStatus {prep_status})"
                    ),
                });
            }

            Ok(Self {
                config,
                session: Some(session),
                callback_state,
                frames_encoded: 0,
                force_next_keyframe: false,
            })
        }

        /// Updates the target average bitrate (`kVTCompressionPropertyKey_AverageBitRate`) live on
        /// the active VideoToolbox session without recreating it.
        ///
        /// # Errors
        ///
        /// Returns [`MediaError::InvalidConfig`] when `bitrate_kbps == 0`, or
        /// [`MediaError::EncoderProcess`] if VideoToolbox rejects the property update.
        pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), MediaError> {
            if bitrate_kbps == 0 {
                return Err(MediaError::InvalidConfig {
                    reason: "bitrate_kbps must be greater than zero".to_string(),
                });
            }
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| MediaError::EncoderProcess {
                    message: "VideoToolbox compression session is not active".to_string(),
                })?;
            let bitrate_bps = i64::from(bitrate_kbps) * 1_000;
            let cf_bitrate = make_cf_number_i64(bitrate_bps)?;
            // SAFETY: `session` and `cf_bitrate` are valid CoreFoundation/VideoToolbox objects.
            let status = unsafe {
                vt_session_set_property(
                    session.as_ptr(),
                    VT_COMPRESSION_PROPERTY_KEY_AVERAGE_BIT_RATE,
                    cf_bitrate.as_const_ptr(),
                )
            };
            if status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "failed updating VideoToolbox AverageBitRate to {bitrate_kbps} kbps (OSStatus {status})"
                    ),
                });
            }
            self.config.bitrate_kbps = bitrate_kbps;
            Ok(())
        }
    }

    fn set_vt_property_required(
        session: VtCompressionSessionRef,
        key: CfStringRef,
        value: CfTypeRef,
        name: &str,
    ) -> Result<(), MediaError> {
        // SAFETY: `session`, `key`, and `value` are valid VideoToolbox/CoreFoundation references.
        let status = unsafe { vt_session_set_property(session, key, value) };
        if status != NO_ERR {
            return Err(MediaError::EncoderProcess {
                message: format!("VTSessionSetProperty({name}) failed (OSStatus {status})"),
            });
        }
        Ok(())
    }

    fn configure_compression_session(
        session: VtCompressionSessionRef,
        config: &EncoderConfig,
    ) -> Result<(), MediaError> {
        // SAFETY: Static CoreFoundation/VideoToolbox keys and booleans are valid process-lifetime
        // constants.
        let (
            key_real_time,
            key_reordering,
            key_max_delay,
            key_profile,
            key_bitrate,
            key_keyframe_interval,
            key_expected_fps,
            cf_true,
            cf_false,
            profile_high,
            profile_main,
            profile_baseline,
        ) = unsafe {
            (
                VT_COMPRESSION_PROPERTY_KEY_REAL_TIME,
                VT_COMPRESSION_PROPERTY_KEY_ALLOW_FRAME_REORDERING,
                VT_COMPRESSION_PROPERTY_KEY_MAX_FRAME_DELAY_COUNT,
                VT_COMPRESSION_PROPERTY_KEY_PROFILE_LEVEL,
                VT_COMPRESSION_PROPERTY_KEY_AVERAGE_BIT_RATE,
                VT_COMPRESSION_PROPERTY_KEY_MAX_KEY_FRAME_INTERVAL,
                VT_COMPRESSION_PROPERTY_KEY_EXPECTED_FRAME_RATE,
                CF_BOOLEAN_TRUE,
                CF_BOOLEAN_FALSE,
                VT_PROFILE_LEVEL_H264_HIGH_AUTO_LEVEL,
                VT_PROFILE_LEVEL_H264_MAIN_AUTO_LEVEL,
                VT_PROFILE_LEVEL_H264_BASELINE_AUTO_LEVEL,
            )
        };

        set_vt_property_required(session, key_real_time, cf_true, "RealTime")?;
        set_vt_property_required(session, key_reordering, cf_false, "AllowFrameReordering")?;

        let cf_zero_delay = make_cf_number_i32(0)?;
        // SAFETY: `session`, `key_max_delay`, and `cf_zero_delay` are valid references.
        let delay_status = unsafe {
            vt_session_set_property(session, key_max_delay, cf_zero_delay.as_const_ptr())
        };
        if delay_status != NO_ERR && delay_status != VT_PROPERTY_NOT_SUPPORTED_ERR {
            return Err(MediaError::EncoderProcess {
                message: format!(
                    "VTSessionSetProperty(MaxFrameDelayCount) failed (OSStatus {delay_status})"
                ),
            });
        }

        // Try H.264 High AutoLevel, falling back to Main then Baseline if unsupported.
        let mut profile_ok = false;
        let mut last_profile_status = NO_ERR;
        for profile in [profile_high, profile_main, profile_baseline] {
            // SAFETY: `session`, `key_profile`, and `profile` are valid references.
            let status = unsafe { vt_session_set_property(session, key_profile, profile) };
            if status == NO_ERR {
                profile_ok = true;
                break;
            }
            last_profile_status = status;
        }
        if !profile_ok {
            return Err(MediaError::EncoderProcess {
                message: format!(
                    "VTSessionSetProperty(ProfileLevel) failed for High/Main/Baseline (OSStatus {last_profile_status})"
                ),
            });
        }

        let bitrate_bps = i64::from(config.bitrate_kbps) * 1_000;
        let cf_bitrate = make_cf_number_i64(bitrate_bps)?;
        set_vt_property_required(
            session,
            key_bitrate,
            cf_bitrate.as_const_ptr(),
            "AverageBitRate",
        )?;

        let gop = i32::try_from(config.keyframe_interval).unwrap_or(i32::MAX);
        let cf_gop = make_cf_number_i32(gop)?;
        set_vt_property_required(
            session,
            key_keyframe_interval,
            cf_gop.as_const_ptr(),
            "MaxKeyFrameInterval",
        )?;

        let fps = i32::try_from(config.fps).unwrap_or(i32::MAX);
        let cf_fps = make_cf_number_i32(fps)?;
        set_vt_property_required(
            session,
            key_expected_fps,
            cf_fps.as_const_ptr(),
            "ExpectedFrameRate",
        )?;

        Ok(())
    }

    impl VideoEncoder for NativeVideoToolboxEncoder {
        fn backend(&self) -> EncoderBackendKind {
            EncoderBackendKind::VideoToolbox
        }

        fn codec(&self) -> Codec {
            Codec::H264
        }

        fn encode(&mut self, frame: &RawFrame) -> Result<Vec<EncodedPacket>, MediaError> {
            validate_frame_against_config(frame, &self.config)?;

            let session = self
                .session
                .as_ref()
                .ok_or_else(|| MediaError::EncoderProcess {
                    message: "VideoToolbox compression session is not active".to_string(),
                })?;

            let encode_start_instant = Instant::now();
            let pixel_buffer = create_pixel_buffer_from_frame(frame)?;

            let force_idr = self.force_next_keyframe || self.frames_encoded == 0;
            let frame_props = if force_idr {
                // SAFETY: Static CoreFoundation/VideoToolbox constants are valid.
                let (key, val) =
                    unsafe { (VT_ENCODE_FRAME_OPTION_KEY_FORCE_KEY_FRAME, CF_BOOLEAN_TRUE) };
                Some(make_cf_dictionary(&[key], &[val])?)
            } else {
                None
            };

            let fps_scale = i32::try_from(self.config.fps).unwrap_or(60).max(1);
            let pts_value = i64::try_from(self.frames_encoded).unwrap_or(i64::MAX);
            // SAFETY: `CMTimeMake` is a pure value constructor.
            let pts = unsafe { cm_time_make(pts_value, fps_scale) };
            // SAFETY: `CMTimeMake` is a pure value constructor.
            let duration = unsafe { cm_time_make(1, fps_scale) };
            let mut info_flags: VtEncodeInfoFlags = 0;

            {
                let mut guard = self.callback_state.get().buffer.lock().map_err(|_| {
                    MediaError::EncoderProcess {
                        message: "VideoToolbox encoder callback mutex poisoned".to_string(),
                    }
                })?;
                guard.samples.clear();
                guard.error = None;
            }

            let props_ptr = frame_props
                .as_ref()
                .map_or(ptr::null(), OwnedCf::as_const_ptr);

            // SAFETY: `session`, `pixel_buffer`, and optional `frame_props` are valid references
            // held alive across the call.
            let encode_status = unsafe {
                vt_compression_session_encode_frame(
                    session.as_ptr(),
                    pixel_buffer.as_mut_ptr(),
                    pts,
                    duration,
                    props_ptr,
                    ptr::null_mut(),
                    &mut info_flags,
                )
            };
            if encode_status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTCompressionSessionEncodeFrame failed on frame {} (OSStatus {encode_status})",
                        frame.sequence
                    ),
                });
            }

            // Force synchronous completion so zero frames sit queued inside VideoToolbox.
            // SAFETY: `session` is valid and `CM_TIME_INVALID` completes all pending frames.
            let complete_status = unsafe {
                vt_compression_session_complete_frames(session.as_ptr(), CM_TIME_INVALID)
            };
            if complete_status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTCompressionSessionCompleteFrames failed on frame {} (OSStatus {complete_status})",
                        frame.sequence
                    ),
                });
            }

            let encode_done_instant = Instant::now();
            self.force_next_keyframe = false;
            self.frames_encoded = self.frames_encoded.saturating_add(1);

            let (samples, callback_error) = {
                let mut guard = self.callback_state.get().buffer.lock().map_err(|_| {
                    MediaError::EncoderProcess {
                        message: "VideoToolbox encoder callback mutex poisoned".to_string(),
                    }
                })?;
                (std::mem::take(&mut guard.samples), guard.error.take())
            };

            if let Some(err_msg) = callback_error {
                return Err(MediaError::EncoderProcess { message: err_msg });
            }

            let measured_encode_us = u64::try_from(
                encode_done_instant
                    .saturating_duration_since(encode_start_instant)
                    .as_micros(),
            )
            .unwrap_or(u64::MAX);
            let encode_start_us = frame.timestamps.capture_done_us;
            let encode_done_us = encode_start_us.saturating_add(measured_encode_us);

            let packets = samples
                .into_iter()
                .map(|sample| EncodedPacket {
                    sequence: frame.sequence,
                    codec: Codec::H264,
                    backend: EncoderBackendKind::VideoToolbox,
                    is_keyframe: sample.is_keyframe,
                    capture_start_us: frame.timestamps.capture_start_us,
                    capture_done_us: frame.timestamps.capture_done_us,
                    encode_start_us,
                    encode_done_us,
                    payload: sample.payload,
                })
                .collect();

            Ok(packets)
        }

        fn finish(&mut self) -> Result<Vec<EncodedPacket>, MediaError> {
            let Some(ref session) = self.session else {
                return Ok(Vec::new());
            };
            // SAFETY: `session` is valid and `CM_TIME_INVALID` flushes any remaining frames.
            let status = unsafe {
                vt_compression_session_complete_frames(session.as_ptr(), CM_TIME_INVALID)
            };
            if status != NO_ERR {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTCompressionSessionCompleteFrames(finish) failed (OSStatus {status})"
                    ),
                });
            }
            let (samples, callback_error) = {
                let mut guard = self.callback_state.get().buffer.lock().map_err(|_| {
                    MediaError::EncoderProcess {
                        message: "VideoToolbox encoder callback mutex poisoned".to_string(),
                    }
                })?;
                (std::mem::take(&mut guard.samples), guard.error.take())
            };
            if let Some(err_msg) = callback_error {
                return Err(MediaError::EncoderProcess { message: err_msg });
            }
            let packets = samples
                .into_iter()
                .map(|sample| EncodedPacket {
                    sequence: self.frames_encoded.saturating_sub(1),
                    codec: Codec::H264,
                    backend: EncoderBackendKind::VideoToolbox,
                    is_keyframe: sample.is_keyframe,
                    capture_start_us: 0,
                    capture_done_us: 0,
                    encode_start_us: 0,
                    encode_done_us: 0,
                    payload: sample.payload,
                })
                .collect();
            Ok(packets)
        }

        fn request_keyframe(&mut self) -> Result<(), MediaError> {
            self.force_next_keyframe = true;
            Ok(())
        }

        fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), MediaError> {
            Self::set_bitrate_kbps(self, bitrate_kbps)
        }
    }

    /// RAII wrapper for `VTDecompressionSessionRef` that calls `VTDecompressionSessionInvalidate`
    /// followed by `CFRelease`.
    struct DecompressionSessionGuard {
        ptr: NonNull<c_void>,
    }

    impl DecompressionSessionGuard {
        const fn as_ptr(&self) -> VtDecompressionSessionRef {
            self.ptr.as_ptr()
        }
    }

    impl Drop for DecompressionSessionGuard {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` is a valid `VTDecompressionSessionRef` owned exclusively by this
            // guard. Invalidating before `CFRelease` tears down internal callbacks synchronously.
            unsafe {
                vt_decompression_session_invalidate(self.ptr.as_ptr());
                cf_release(self.ptr.as_ptr().cast_const());
            }
        }
    }

    struct DecodedSample {
        width: u32,
        height: u32,
        data: Vec<u8>,
    }

    #[derive(Default)]
    struct DecoderCallbackBuffer {
        frame: Option<DecodedSample>,
        error: Option<String>,
    }

    struct DecoderCallbackState {
        output_format: PixelFormat,
        buffer: Mutex<DecoderCallbackBuffer>,
    }

    impl DecoderCallbackState {
        fn new(output_format: PixelFormat) -> Self {
            Self {
                output_format,
                buffer: Mutex::new(DecoderCallbackBuffer::default()),
            }
        }
    }

    fn copy_decoded_pixel_buffer(
        pixel_buffer: CvPixelBufferRef,
        output_format: PixelFormat,
    ) -> Result<DecodedSample, String> {
        let _lock = PixelBufferLockGuard::lock(pixel_buffer, CV_PIXEL_BUFFER_LOCK_READ_ONLY)
            .map_err(|err| err.to_string())?;

        // SAFETY: `pixel_buffer` is locked and valid.
        let width = unsafe { cv_pixel_buffer_get_width(pixel_buffer) };
        // SAFETY: `pixel_buffer` is locked and valid.
        let height = unsafe { cv_pixel_buffer_get_height(pixel_buffer) };
        let width_u32 =
            u32::try_from(width).map_err(|_| "decoded width overflows u32".to_string())?;
        let height_u32 =
            u32::try_from(height).map_err(|_| "decoded height overflows u32".to_string())?;

        let expected_bytes = output_format
            .bytes_per_frame(width_u32, height_u32)
            .ok_or_else(|| {
                format!(
                    "decoded dimensions {width_u32}x{height_u32} incompatible with {}",
                    output_format.ffmpeg_pix_fmt()
                )
            })?;
        let mut data = vec![0u8; expected_bytes];

        match output_format {
            PixelFormat::Bgra8 => {
                // SAFETY: `pixel_buffer` is locked read-only with `32BGRA` format.
                let base = unsafe { cv_pixel_buffer_get_base_address(pixel_buffer) }.cast::<u8>();
                // SAFETY: `pixel_buffer` is locked and valid.
                let src_stride = unsafe { cv_pixel_buffer_get_bytes_per_row(pixel_buffer) };
                let row_bytes = width * 4;
                if base.is_null() || src_stride < row_bytes {
                    return Err(
                        "invalid BGRA decoded CVPixelBuffer base address or stride".to_string()
                    );
                }
                for row in 0..height {
                    // SAFETY: Source row lies within `height * src_stride` and destination row
                    // lies within `data`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            base.add(row * src_stride),
                            data.as_mut_ptr().add(row * row_bytes),
                            row_bytes,
                        );
                    }
                }
            }
            PixelFormat::Rgb24 => {
                // Convert VideoToolbox `32BGRA` output into tightly packed `RGB24`.
                // SAFETY: `pixel_buffer` is locked read-only with `32BGRA` format.
                let base = unsafe { cv_pixel_buffer_get_base_address(pixel_buffer) }.cast::<u8>();
                // SAFETY: `pixel_buffer` is locked and valid.
                let src_stride = unsafe { cv_pixel_buffer_get_bytes_per_row(pixel_buffer) };
                let src_row_bytes = width * 4;
                let dst_row_bytes = width * 3;
                if base.is_null() || src_stride < src_row_bytes {
                    return Err(
                        "invalid BGRA decoded CVPixelBuffer base address or stride for RGB24 output"
                            .to_string(),
                    );
                }
                for row in 0..height {
                    // SAFETY: `row * src_stride + src_row_bytes` is within the locked buffer.
                    let src_row =
                        unsafe { slice::from_raw_parts(base.add(row * src_stride), src_row_bytes) };
                    let dst_row = &mut data[row * dst_row_bytes..(row + 1) * dst_row_bytes];
                    let (src_pixels, _) = src_row.as_chunks::<4>();
                    let (dst_pixels, _) = dst_row.as_chunks_mut::<3>();
                    for (src_px, dst_px) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
                        dst_px[0] = src_px[2]; // R
                        dst_px[1] = src_px[1]; // G
                        dst_px[2] = src_px[0]; // B
                    }
                }
            }
            PixelFormat::Nv12 => {
                let y_plane_len = width * height;
                let uv_height = height / 2;
                // SAFETY: `pixel_buffer` is locked read-only with bi-planar `420v` format.
                let y_base = unsafe { cv_pixel_buffer_get_base_address_of_plane(pixel_buffer, 0) }
                    .cast::<u8>();
                // SAFETY: `pixel_buffer` is locked and valid.
                let y_stride =
                    unsafe { cv_pixel_buffer_get_bytes_per_row_of_plane(pixel_buffer, 0) };
                // SAFETY: `pixel_buffer` is locked read-only with bi-planar `420v` format.
                let uv_base = unsafe { cv_pixel_buffer_get_base_address_of_plane(pixel_buffer, 1) }
                    .cast::<u8>();
                // SAFETY: `pixel_buffer` is locked and valid.
                let uv_stride =
                    unsafe { cv_pixel_buffer_get_bytes_per_row_of_plane(pixel_buffer, 1) };

                if y_base.is_null() || uv_base.is_null() || y_stride < width || uv_stride < width {
                    return Err(
                        "invalid NV12 decoded CVPixelBuffer plane addresses or strides".to_string(),
                    );
                }
                for row in 0..height {
                    // SAFETY: Both row spans are within bounds of the locked Y plane and `data`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            y_base.add(row * y_stride),
                            data.as_mut_ptr().add(row * width),
                            width,
                        );
                    }
                }
                for row in 0..uv_height {
                    // SAFETY: Both row spans are within bounds of the locked UV plane and `data`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            uv_base.add(row * uv_stride),
                            data.as_mut_ptr().add(y_plane_len + row * width),
                            width,
                        );
                    }
                }
            }
        }

        drop(_lock);
        Ok(DecodedSample {
            width: width_u32,
            height: height_u32,
            data,
        })
    }

    extern "C" fn decompression_output_callback(
        decompression_output_ref_con: *mut c_void,
        _source_frame_ref_con: *mut c_void,
        status: OsStatus,
        _info_flags: VtDecodeInfoFlags,
        image_buffer: CvImageBufferRef,
        _presentation_time_stamp: CmTime,
        _presentation_duration: CmTime,
    ) {
        if decompression_output_ref_con.is_null() {
            return;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `decompression_output_ref_con` is the heap-pinned `DecoderCallbackState`
            // pointer kept alive until after `VTDecompressionSessionInvalidate` completes.
            let state = unsafe { &*decompression_output_ref_con.cast::<DecoderCallbackState>() };
            let Ok(mut guard) = state.buffer.lock() else {
                return;
            };

            if status != NO_ERR {
                guard.error = Some(format!(
                    "VideoToolbox decompression callback error (OSStatus {status})"
                ));
                return;
            }
            if image_buffer.is_null() {
                return;
            }

            match copy_decoded_pixel_buffer(image_buffer, state.output_format) {
                Ok(sample) => {
                    guard.frame = Some(sample);
                }
                Err(msg) => {
                    guard.error = Some(msg);
                }
            }
        }));
    }

    /// In-process Apple VideoToolbox H.264 hardware decoder implementing [`VideoDecoder`] with
    /// synchronous per-packet decoding (zero frame reordering / zero multi-frame pipe delay).
    pub struct NativeVideoToolboxDecoder {
        config: DecoderConfig,
        base_instant: Instant,
        sps: Option<Vec<u8>>,
        pps: Option<Vec<u8>>,
        // `session` must be invalidated and released before `format_description` and
        // `callback_state` are dropped.
        session: Option<DecompressionSessionGuard>,
        format_description: Option<OwnedCf>,
        callback_state: RawBoxState<DecoderCallbackState>,
        seen_keyframe: bool,
    }

    // SAFETY: `NativeVideoToolboxDecoder` owns its `VTDecompressionSessionRef` and
    // `CMFormatDescriptionRef` exclusively and accesses them only through `&mut self`. The
    // callback state is heap-pinned behind a `Mutex` and outlives session invalidation in `Drop`.
    unsafe impl Send for NativeVideoToolboxDecoder {}

    impl fmt::Debug for NativeVideoToolboxDecoder {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("NativeVideoToolboxDecoder")
                .field("config", &self.config)
                .field("has_sps", &self.sps.is_some())
                .field("has_pps", &self.pps.is_some())
                .field("session_active", &self.session.is_some())
                .field("seen_keyframe", &self.seen_keyframe)
                .finish_non_exhaustive()
        }
    }

    impl Drop for NativeVideoToolboxDecoder {
        fn drop(&mut self) {
            // Explicitly invalidate and release the session before `format_description` and
            // `callback_state` drop.
            self.session.take();
            self.format_description.take();
        }
    }

    impl NativeVideoToolboxDecoder {
        /// Creates a new in-process Apple VideoToolbox H.264 decoder configured for `config`.
        ///
        /// The underlying `VTDecompressionSession` is created lazily upon receiving the first
        /// SPS/PPS parameter sets and automatically rebuilt whenever SPS/PPS change (e.g.,
        /// mid-stream resolution changes).
        ///
        /// # Errors
        ///
        /// Returns [`MediaError::InvalidDimensions`] if `config.validate()` fails.
        pub fn new(config: DecoderConfig) -> Result<Self, MediaError> {
            config.validate()?;
            let callback_state = RawBoxState::new(DecoderCallbackState::new(config.output_format));
            Ok(Self {
                config,
                base_instant: Instant::now(),
                sps: None,
                pps: None,
                session: None,
                format_description: None,
                callback_state,
                seen_keyframe: false,
            })
        }

        fn rebuild_session(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), MediaError> {
            // Tear down any existing session before replacing format description.
            self.session.take();
            self.format_description.take();

            let param_ptrs = [sps.as_ptr(), pps.as_ptr()];
            let param_sizes = [sps.len(), pps.len()];
            let mut format_desc_raw: CmFormatDescriptionRef = ptr::null();
            // SAFETY: `param_ptrs` and `param_sizes` each have 2 valid entries pointing to SPS/PPS.
            let fmt_status = unsafe {
                cm_video_format_description_create_from_h264_parameter_sets(
                    ptr::null(),
                    2,
                    param_ptrs.as_ptr(),
                    param_sizes.as_ptr(),
                    4,
                    &mut format_desc_raw,
                )
            };
            if fmt_status != NO_ERR || format_desc_raw.is_null() {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "CMVideoFormatDescriptionCreateFromH264ParameterSets failed (OSStatus {fmt_status})"
                    ),
                });
            }
            // SAFETY: `format_desc_raw` is non-null and retained by CoreMedia.
            let format_desc = unsafe { OwnedCf::from_raw(format_desc_raw) }.ok_or_else(|| {
                MediaError::EncoderProcess {
                    message: "CMVideoFormatDescriptionCreateFromH264ParameterSets returned null"
                        .to_string(),
                }
            })?;

            // Request hardware-accelerated H.264 decoding.
            // SAFETY: Static CoreFoundation/VideoToolbox constants are valid.
            let (hw_key, cf_true, pix_fmt_key, real_time_key) = unsafe {
                (
                    VT_VIDEO_DECODER_SPEC_ENABLE_HW_ACCELERATED_DECODER,
                    CF_BOOLEAN_TRUE,
                    CV_PIXEL_BUFFER_PIXEL_FORMAT_TYPE_KEY,
                    VT_DECOMPRESSION_PROPERTY_KEY_REAL_TIME,
                )
            };
            let decoder_spec = make_cf_dictionary(&[hw_key], &[cf_true])?;

            let target_cv_pix_fmt = match self.config.output_format {
                PixelFormat::Bgra8 | PixelFormat::Rgb24 => CV_PIXEL_FORMAT_32BGRA,
                PixelFormat::Nv12 => CV_PIXEL_FORMAT_420V,
            };
            let cf_pix_fmt = make_cf_number_i32(target_cv_pix_fmt as i32)?;
            let dest_attrs = make_cf_dictionary(&[pix_fmt_key], &[cf_pix_fmt.as_const_ptr()])?;

            let callback_record = VtDecompressionOutputCallbackRecord {
                decompression_output_callback: Some(decompression_output_callback),
                decompression_output_ref_con: self.callback_state.as_ref_con(),
            };

            let mut session_raw: VtDecompressionSessionRef = ptr::null_mut();
            // SAFETY: All pointers are valid; `callback_state` is heap-pinned in `self` and
            // outlives `DecompressionSessionGuard`.
            let sess_status = unsafe {
                vt_decompression_session_create(
                    ptr::null(),
                    format_desc.as_const_ptr(),
                    decoder_spec.as_const_ptr(),
                    dest_attrs.as_const_ptr(),
                    &callback_record,
                    &mut session_raw,
                )
            };
            if sess_status != NO_ERR || session_raw.is_null() {
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTDecompressionSessionCreate failed (OSStatus {sess_status})"
                    ),
                });
            }

            let session = DecompressionSessionGuard {
                ptr: NonNull::new(session_raw).ok_or_else(|| MediaError::EncoderProcess {
                    message: "VTDecompressionSessionCreate returned null session".to_string(),
                })?,
            };

            // Best-effort low-latency real-time hint (supported on macOS 10.10+).
            // SAFETY: `session`, `real_time_key`, and `cf_true` are valid references.
            unsafe {
                let _ = vt_session_set_property(session.as_ptr(), real_time_key, cf_true);
            }

            self.format_description = Some(format_desc);
            self.session = Some(session);
            Ok(())
        }
    }

    fn make_block_buffer(avcc_data: &[u8]) -> Result<OwnedCf, MediaError> {
        let mut raw_block: CmBlockBufferRef = ptr::null_mut();
        // SAFETY: Allocates an owned `CMBlockBuffer` of `avcc_data.len()` bytes.
        let create_status = unsafe {
            cm_block_buffer_create_with_memory_block(
                ptr::null(),
                ptr::null_mut(),
                avcc_data.len(),
                ptr::null(),
                ptr::null(),
                0,
                avcc_data.len(),
                CM_BLOCK_BUFFER_ASSURE_MEMORY_NOW_FLAG,
                &mut raw_block,
            )
        };
        if create_status != NO_ERR || raw_block.is_null() {
            return Err(MediaError::EncoderProcess {
                message: format!(
                    "CMBlockBufferCreateWithMemoryBlock failed (OSStatus {create_status})"
                ),
            });
        }
        // SAFETY: `raw_block` is non-null and retained by CoreMedia.
        let block = unsafe { OwnedCf::from_raw(raw_block.cast_const()) }.ok_or_else(|| {
            MediaError::EncoderProcess {
                message: "CMBlockBufferCreateWithMemoryBlock returned null".to_string(),
            }
        })?;

        // SAFETY: `avcc_data` has `avcc_data.len()` valid bytes and `block` was allocated with
        // that exact capacity.
        let copy_status = unsafe {
            cm_block_buffer_replace_data_bytes(
                avcc_data.as_ptr().cast(),
                block.as_mut_ptr(),
                0,
                avcc_data.len(),
            )
        };
        if copy_status != NO_ERR {
            return Err(MediaError::EncoderProcess {
                message: format!("CMBlockBufferReplaceDataBytes failed (OSStatus {copy_status})"),
            });
        }

        Ok(block)
    }

    fn make_sample_buffer(
        block_buffer: &OwnedCf,
        sample_size: usize,
        format_desc: &OwnedCf,
        sequence: u64,
    ) -> Result<OwnedCf, MediaError> {
        // SAFETY: `CM_TIME_INVALID` and `CMTimeMake` are valid CoreMedia values/constructors.
        let timing = unsafe {
            CmSampleTimingInfo {
                duration: CM_TIME_INVALID,
                presentation_time_stamp: cm_time_make(
                    i64::try_from(sequence).unwrap_or(i64::MAX),
                    60,
                ),
                decode_time_stamp: CM_TIME_INVALID,
            }
        };

        let mut raw_sample: CmSampleBufferRef = ptr::null_mut();
        // SAFETY: `block_buffer` and `format_desc` are valid CoreMedia references and `timing` /
        // `sample_size` point to single valid entries.
        let status = unsafe {
            cm_sample_buffer_create_ready(
                ptr::null(),
                block_buffer.as_mut_ptr(),
                format_desc.as_const_ptr(),
                1,
                1,
                &timing,
                1,
                &sample_size,
                &mut raw_sample,
            )
        };
        if status != NO_ERR || raw_sample.is_null() {
            return Err(MediaError::EncoderProcess {
                message: format!("CMSampleBufferCreateReady failed (OSStatus {status})"),
            });
        }
        // SAFETY: `raw_sample` is non-null and retained by CoreMedia.
        let sample = unsafe { OwnedCf::from_raw(raw_sample.cast_const()) }.ok_or_else(|| {
            MediaError::EncoderProcess {
                message: "CMSampleBufferCreateReady returned null".to_string(),
            }
        })?;

        // Mark sample for immediate presentation (no display-order hold).
        // SAFETY: `sample` is valid; `CMSampleBufferGetSampleAttachmentsArray(..., 1)` returns a
        // CFArray containing a mutable CFDictionary at index 0.
        unsafe {
            let attachments = cm_sample_buffer_get_sample_attachments_array(sample.as_mut_ptr(), 1);
            if !attachments.is_null() && cf_array_get_count(attachments) > 0 {
                let dict = cf_array_get_value_at_index(attachments, 0).cast_mut();
                if !dict.is_null() {
                    cf_dictionary_set_value(
                        dict,
                        CM_SAMPLE_ATTACHMENT_KEY_DISPLAY_IMMEDIATELY,
                        CF_BOOLEAN_TRUE,
                    );
                }
            }
        }

        Ok(sample)
    }

    impl VideoDecoder for NativeVideoToolboxDecoder {
        fn backend(&self) -> DecoderBackendKind {
            DecoderBackendKind::VideoToolbox
        }

        fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<DecodedFrame>, MediaError> {
            if packet.codec != Codec::H264 {
                return Err(MediaError::InvalidConfig {
                    reason: format!(
                        "H.264 decoder cannot decode packet with codec `{}`",
                        packet.codec
                    ),
                });
            }

            let decode_start_instant = Instant::now();
            let au = annexb_to_avcc(&packet.payload)?;

            let mut param_sets_changed = false;
            if let Some(new_sps) = au.sps {
                if self.sps.as_deref() != Some(new_sps.as_slice()) {
                    self.sps = Some(new_sps);
                    param_sets_changed = true;
                }
            }
            if let Some(new_pps) = au.pps {
                if self.pps.as_deref() != Some(new_pps.as_slice()) {
                    self.pps = Some(new_pps);
                    param_sets_changed = true;
                }
            }

            if param_sets_changed || self.session.is_none() {
                if let (Some(sps), Some(pps)) = (self.sps.clone(), self.pps.clone()) {
                    self.rebuild_session(&sps, &pps)?;
                }
            }

            if au.avcc_data.is_empty() {
                return Ok(Vec::new());
            }

            if !self.seen_keyframe && !au.is_keyframe {
                return Ok(Vec::new());
            }

            let (Some(ref session), Some(ref format_desc)) =
                (&self.session, &self.format_description)
            else {
                return Ok(Vec::new());
            };

            let block_buffer = make_block_buffer(&au.avcc_data)?;
            let sample_buffer = make_sample_buffer(
                &block_buffer,
                au.avcc_data.len(),
                format_desc,
                packet.sequence,
            )?;

            {
                let mut guard = self.callback_state.get().buffer.lock().map_err(|_| {
                    MediaError::EncoderProcess {
                        message: "VideoToolbox decoder callback mutex poisoned".to_string(),
                    }
                })?;
                guard.frame = None;
                guard.error = None;
            }

            let mut info_flags: VtDecodeInfoFlags = 0;
            // `decode_flags = 0` executes synchronously so `decompression_output_callback` completes
            // before `VTDecompressionSessionDecodeFrame` returns.
            // SAFETY: `session` and `sample_buffer` are valid references held alive across the call.
            let decode_status = unsafe {
                vt_decompression_session_decode_frame(
                    session.as_ptr(),
                    sample_buffer.as_mut_ptr(),
                    0,
                    ptr::null_mut(),
                    &mut info_flags,
                )
            };
            if decode_status != NO_ERR {
                self.seen_keyframe = false;
                return Err(MediaError::EncoderProcess {
                    message: format!(
                        "VTDecompressionSessionDecodeFrame failed on packet {} (OSStatus {decode_status})",
                        packet.sequence
                    ),
                });
            }

            let (decoded_sample, callback_error) = {
                let mut guard = self.callback_state.get().buffer.lock().map_err(|_| {
                    MediaError::EncoderProcess {
                        message: "VideoToolbox decoder callback mutex poisoned".to_string(),
                    }
                })?;
                (guard.frame.take(), guard.error.take())
            };

            if let Some(err_msg) = callback_error {
                self.seen_keyframe = false;
                return Err(MediaError::EncoderProcess { message: err_msg });
            }

            let Some(sample) = decoded_sample else {
                return Ok(Vec::new());
            };

            if au.is_keyframe {
                self.seen_keyframe = true;
            }

            let decode_done_instant = Instant::now();
            let decode_start_us = u64::try_from(
                decode_start_instant
                    .saturating_duration_since(self.base_instant)
                    .as_micros(),
            )
            .unwrap_or(u64::MAX);
            let decode_done_us = u64::try_from(
                decode_done_instant
                    .saturating_duration_since(self.base_instant)
                    .as_micros(),
            )
            .unwrap_or(u64::MAX)
            .max(decode_start_us);

            let dimensions = VideoDimensions::new(sample.width, sample.height)?;
            Ok(vec![DecodedFrame {
                sequence: packet.sequence,
                dimensions,
                pixel_format: self.config.output_format,
                backend: DecoderBackendKind::VideoToolbox,
                is_keyframe: au.is_keyframe,
                capture_start_us: packet.capture_start_us,
                capture_done_us: packet.capture_done_us,
                encode_start_us: packet.encode_start_us,
                encode_done_us: packet.encode_done_us,
                decode_start_us,
                decode_done_us,
                data: sample.data,
            }])
        }

        fn flush(&mut self) -> Result<Vec<DecodedFrame>, MediaError> {
            if let Some(ref session) = self.session {
                // SAFETY: `session` is a valid `VTDecompressionSessionRef`.
                let status = unsafe {
                    vt_decompression_session_wait_for_asynchronous_frames(session.as_ptr())
                };
                if status != NO_ERR {
                    return Err(MediaError::EncoderProcess {
                        message: format!(
                            "VTDecompressionSessionWaitForAsynchronousFrames failed (OSStatus {status})"
                        ),
                    });
                }
            }
            Ok(Vec::new())
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{NativeVideoToolboxDecoder, NativeVideoToolboxEncoder};
