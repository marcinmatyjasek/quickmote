//! H.264 Annex-B NAL unit parsing and incremental Access Unit framing.

/// H.264 NAL unit type extracted from the low 5 bits (`header & 0x1F`) of a NAL header byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NalUnitType {
    /// Coded slice of a non-IDR picture (type 1).
    NonIdrSlice,
    /// Coded slice of an IDR picture / keyframe (type 5).
    IdrSlice,
    /// Supplemental Enhancement Information (type 6).
    Sei,
    /// Sequence Parameter Set (type 7).
    Sps,
    /// Picture Parameter Set (type 8).
    Pps,
    /// Access Unit Delimiter (type 9).
    Aud,
    /// Any other NAL unit type value (`0..=31`).
    Other(u8),
}

impl NalUnitType {
    /// Parses a [`NalUnitType`] from an H.264 NAL unit header byte.
    #[must_use]
    pub const fn from_nal_header(header: u8) -> Self {
        match header & 0x1F {
            1 => Self::NonIdrSlice,
            5 => Self::IdrSlice,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::Aud,
            other => Self::Other(other),
        }
    }

    /// Returns the numeric 5-bit NAL unit type value.
    #[must_use]
    pub const fn raw_type(self) -> u8 {
        match self {
            Self::NonIdrSlice => 1,
            Self::IdrSlice => 5,
            Self::Sei => 6,
            Self::Sps => 7,
            Self::Pps => 8,
            Self::Aud => 9,
            Self::Other(v) => v,
        }
    }

    /// Returns `true` if this NAL unit is a Video Coding Layer (VCL) slice.
    #[must_use]
    pub const fn is_vcl(self) -> bool {
        matches!(self, Self::NonIdrSlice | Self::IdrSlice)
    }
}

/// Borrowed view of a single H.264 NAL unit parsed from an Annex-B byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalUnit<'a> {
    /// Parsed NAL unit type.
    pub nal_type: NalUnitType,
    /// NAL unit bytes starting at the NAL header byte (excluding the Annex-B start code).
    pub payload: &'a [u8],
}

/// Finds the first Annex-B start code (`0x00 0x00 0x01` or `0x00 0x00 0x00 0x01`) at or after
/// `from`, returning `(start_index, start_code_len)`.
///
/// Uses zero-byte scanning via `slice::iter().position(...)` so LLVM lowers the hot search across
/// entropy-coded bitstream payloads to SIMD/memchr scans instead of checking every byte scalarly.
fn find_start_code(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    let len = bytes.len();
    if from + 2 >= len {
        return None;
    }

    let mut i = from;
    while i + 2 < len {
        let rel = bytes[i..len - 2].iter().position(|&b| b == 0x00)?;
        i += rel;
        if bytes[i + 1] == 0x00 {
            if bytes[i + 2] == 0x01 {
                return Some((i, 3));
            }
            if i + 3 < len && bytes[i + 2] == 0x00 && bytes[i + 3] == 0x01 {
                return Some((i, 4));
            }
            // Skip overlapping zero runs efficiently without re-checking non-start-code zeros.
            if bytes[i + 2] != 0x00 {
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Returns the start-code length (3 or 4) if `bytes` begins with an Annex-B start code.
fn leading_start_code_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() >= 4
        && bytes[0] == 0x00
        && bytes[1] == 0x00
        && bytes[2] == 0x00
        && bytes[3] == 0x01
    {
        Some(4)
    } else if bytes.len() >= 3 && bytes[0] == 0x00 && bytes[1] == 0x00 && bytes[2] == 0x01 {
        Some(3)
    } else {
        None
    }
}

/// Parses all H.264 NAL units from an Annex-B byte stream.
///
/// Supports both 3-byte (`0x00 0x00 0x01`) and 4-byte (`0x00 0x00 0x00 0x01`) start codes and
/// ignores any leading bytes preceding the first start code.
#[must_use]
pub fn parse_annex_b_nals(bytes: &[u8]) -> Vec<NalUnit<'_>> {
    let mut nals = Vec::new();
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return nals;
    };

    loop {
        let payload_start = sc_start + sc_len;
        let next = find_start_code(bytes, payload_start);
        let payload_end = next.map_or(bytes.len(), |(next_pos, _)| next_pos);

        if payload_start < payload_end {
            let payload = &bytes[payload_start..payload_end];
            let nal_type = NalUnitType::from_nal_header(payload[0]);
            nals.push(NalUnit { nal_type, payload });
        }

        match next {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => break,
        }
    }

    nals
}

/// Returns `true` if `bytes` contains at least one H.264 IDR slice (NAL unit type 5).
#[must_use]
pub fn contains_keyframe(bytes: &[u8]) -> bool {
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return false;
    };
    loop {
        let payload_start = sc_start + sc_len;
        if payload_start < bytes.len() {
            let nal_type = NalUnitType::from_nal_header(bytes[payload_start]);
            if nal_type == NalUnitType::IdrSlice {
                return true;
            }
        }
        match find_start_code(bytes, payload_start) {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => return false,
        }
    }
}

/// Returns `true` if `bytes` contains both an SPS (type 7) and a PPS (type 8) NAL unit.
#[must_use]
pub fn contains_parameter_sets(bytes: &[u8]) -> bool {
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return false;
    };
    let mut has_sps = false;
    let mut has_pps = false;
    loop {
        let payload_start = sc_start + sc_len;
        if payload_start < bytes.len() {
            match NalUnitType::from_nal_header(bytes[payload_start]) {
                NalUnitType::Sps => has_sps = true,
                NalUnitType::Pps => has_pps = true,
                _ => {}
            }
            if has_sps && has_pps {
                return true;
            }
        }
        match find_start_code(bytes, payload_start) {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => return false,
        }
    }
}

/// HEVC (H.265) NAL unit type extracted from bits 1..=6 (`(header >> 1) & 0x3F`) of the first
/// NAL header byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HevcNalUnitType {
    /// Video Parameter Set (type 32).
    Vps,
    /// Sequence Parameter Set (type 33).
    Sps,
    /// Picture Parameter Set (type 34).
    Pps,
    /// Access Unit Delimiter (type 35).
    Aud,
    /// Prefix/Suffix Supplemental Enhancement Information (types 39, 40).
    Sei,
    /// Intra Random Access Point (IRAP) keyframe slice (BLA/IDR/CRA, types 16..=21).
    IrapSlice(u8),
    /// Non-IRAP VCL slice (types 0..=15).
    NonIrapSlice(u8),
    /// Any other HEVC NAL unit type (`0..=63`).
    Other(u8),
}

impl HevcNalUnitType {
    /// Parses an [`HevcNalUnitType`] from the first byte of a 2-byte HEVC NAL header.
    #[must_use]
    pub const fn from_nal_header(first_byte: u8) -> Self {
        match (first_byte >> 1) & 0x3F {
            t @ 0..=15 => Self::NonIrapSlice(t),
            t @ 16..=21 => Self::IrapSlice(t),
            32 => Self::Vps,
            33 => Self::Sps,
            34 => Self::Pps,
            35 => Self::Aud,
            39 | 40 => Self::Sei,
            other => Self::Other(other),
        }
    }

    /// Returns `true` for IRAP keyframe slices (IDR/BLA/CRA, types `16..=21`).
    #[must_use]
    pub const fn is_irap(self) -> bool {
        matches!(self, Self::IrapSlice(_))
    }

    /// Returns `true` for Video Coding Layer (VCL) slices (`0..=31`).
    #[must_use]
    pub const fn is_vcl(self) -> bool {
        matches!(self, Self::NonIrapSlice(_) | Self::IrapSlice(_))
    }
}

/// Borrowed view of a single HEVC (H.265) NAL unit parsed from an Annex-B byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcNalUnit<'a> {
    /// Parsed HEVC NAL unit type.
    pub nal_type: HevcNalUnitType,
    /// NAL unit bytes starting at the 2-byte HEVC NAL header (excluding the Annex-B start code).
    pub payload: &'a [u8],
}

/// Parses all HEVC (H.265) NAL units from an Annex-B byte stream.
///
/// Supports both 3-byte (`0x00 0x00 0x01`) and 4-byte (`0x00 0x00 0x00 0x01`) start codes and
/// ignores any leading bytes preceding the first start code.
#[must_use]
pub fn parse_annex_b_hevc_nals(bytes: &[u8]) -> Vec<HevcNalUnit<'_>> {
    let mut nals = Vec::new();
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return nals;
    };

    loop {
        let payload_start = sc_start + sc_len;
        let next = find_start_code(bytes, payload_start);
        let payload_end = next.map_or(bytes.len(), |(next_pos, _)| next_pos);

        if payload_start < payload_end {
            let payload = &bytes[payload_start..payload_end];
            let nal_type = HevcNalUnitType::from_nal_header(payload[0]);
            nals.push(HevcNalUnit { nal_type, payload });
        }

        match next {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => break,
        }
    }

    nals
}

/// Returns `true` if `bytes` contains at least one HEVC IRAP keyframe slice (types `16..=21`).
#[must_use]
pub fn contains_hevc_keyframe(bytes: &[u8]) -> bool {
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return false;
    };
    loop {
        let payload_start = sc_start + sc_len;
        if payload_start < bytes.len()
            && HevcNalUnitType::from_nal_header(bytes[payload_start]).is_irap()
        {
            return true;
        }
        match find_start_code(bytes, payload_start) {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => return false,
        }
    }
}

/// Returns `true` if `bytes` contains HEVC VPS (type 32), SPS (type 33), and PPS (type 34) NAL
/// units.
#[must_use]
pub fn contains_hevc_parameter_sets(bytes: &[u8]) -> bool {
    let Some((mut sc_start, mut sc_len)) = find_start_code(bytes, 0) else {
        return false;
    };
    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    loop {
        let payload_start = sc_start + sc_len;
        if payload_start < bytes.len() {
            match HevcNalUnitType::from_nal_header(bytes[payload_start]) {
                HevcNalUnitType::Vps => has_vps = true,
                HevcNalUnitType::Sps => has_sps = true,
                HevcNalUnitType::Pps => has_pps = true,
                _ => {}
            }
            if has_vps && has_sps && has_pps {
                return true;
            }
        }
        match find_start_code(bytes, payload_start) {
            Some((next_pos, next_len)) => {
                sc_start = next_pos;
                sc_len = next_len;
            }
            None => return false,
        }
    }
}

/// Returns `true` if `nal_type` begins a new Access Unit given whether the in-progress Access Unit
/// already contains a VCL slice and the optional first byte after the NAL header (used to check
/// `first_mb_in_slice == 0` in Exp-Golomb encoding, i.e., MSB == 1, for multi-slice pictures).
const fn starts_new_access_unit(
    nal_type: NalUnitType,
    slice_first_byte: Option<u8>,
    current_au_has_vcl: bool,
) -> bool {
    match nal_type {
        NalUnitType::Aud => true,
        NalUnitType::Sps | NalUnitType::Pps | NalUnitType::Sei => current_au_has_vcl,
        NalUnitType::NonIdrSlice | NalUnitType::IdrSlice => {
            if !current_au_has_vcl {
                return false;
            }
            match slice_first_byte {
                Some(b) => (b & 0x80) != 0,
                None => true,
            }
        }
        NalUnitType::Other(_) => false,
    }
}

/// Incremental H.264 Annex-B byte-stream splitter that groups NAL units into complete Access Units
/// (encoded video frames).
#[derive(Debug, Default)]
pub struct AnnexBAccessUnitSplitter {
    pending: Vec<u8>,
    synchronized: bool,
    current_au: Vec<u8>,
    current_au_has_vcl: bool,
}

impl AnnexBAccessUnitSplitter {
    /// Creates an empty [`AnnexBAccessUnitSplitter`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds an arbitrary chunk of raw Annex-B bytes and returns any Access Units completed by
    /// this chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.pending.extend_from_slice(chunk);

        if !self.synchronized {
            if let Some((start_pos, _)) = find_start_code(&self.pending, 0) {
                if start_pos > 0 {
                    self.pending.drain(..start_pos);
                }
                self.synchronized = true;
            } else {
                // Keep at most 3 trailing bytes in case a start code spans chunk boundaries.
                let keep_from = self.pending.len().saturating_sub(3);
                if keep_from > 0 {
                    self.pending.drain(..keep_from);
                }
                return Vec::new();
            }
        }

        let mut completed = Vec::new();

        while let Some(sc_len) = leading_start_code_len(&self.pending) {
            let Some((next_sc_pos, _)) = find_start_code(&self.pending, sc_len) else {
                break;
            };

            if next_sc_pos > sc_len {
                let nal_type = NalUnitType::from_nal_header(self.pending[sc_len]);
                let slice_first_byte = if next_sc_pos > sc_len + 1 {
                    Some(self.pending[sc_len + 1])
                } else {
                    None
                };
                if !self.current_au.is_empty()
                    && starts_new_access_unit(nal_type, slice_first_byte, self.current_au_has_vcl)
                {
                    completed.push(std::mem::take(&mut self.current_au));
                    self.current_au_has_vcl = false;
                }
                self.current_au
                    .extend_from_slice(&self.pending[..next_sc_pos]);
                if nal_type.is_vcl() {
                    self.current_au_has_vcl = true;
                }
            }

            self.pending.drain(..next_sc_pos);
        }

        // Eagerly emit the completed Access Unit as soon as the next NAL header (and for VCL
        // slices, the first slice-header byte carrying `first_mb_in_slice`) arrives so live
        // streams do not incur an extra frame of framing latency.
        if !self.current_au.is_empty() {
            if let Some(sc_len) = leading_start_code_len(&self.pending) {
                if self.pending.len() > sc_len {
                    let next_nal_type = NalUnitType::from_nal_header(self.pending[sc_len]);
                    let has_enough_bytes =
                        !next_nal_type.is_vcl() || self.pending.len() > sc_len + 1;
                    if has_enough_bytes {
                        let slice_first_byte = self.pending.get(sc_len + 1).copied();
                        if starts_new_access_unit(
                            next_nal_type,
                            slice_first_byte,
                            self.current_au_has_vcl,
                        ) {
                            completed.push(std::mem::take(&mut self.current_au));
                            self.current_au_has_vcl = false;
                        }
                    }
                }
            }
        }

        completed
    }

    /// Returns `true` when the splitter currently buffers a VCL slice belonging to an unemitted
    /// Access Unit (either in `current_au` or as the trailing NAL in `pending`).
    #[must_use]
    pub fn has_pending_vcl_frame(&self) -> bool {
        if !self.synchronized {
            return false;
        }
        if self.current_au_has_vcl {
            return true;
        }
        if let Some(sc_len) = leading_start_code_len(&self.pending) {
            if self.pending.len() > sc_len {
                return NalUnitType::from_nal_header(self.pending[sc_len]).is_vcl();
            }
        }
        false
    }

    /// Emits the currently buffered VCL Access Unit when the encoder pipe goes idle between
    /// frames, keeping stream synchronization intact for subsequent frames.
    ///
    /// Returns `None` if no VCL slice is currently buffered (e.g. only SPS/PPS parameter sets
    /// have arrived so far).
    pub fn flush_idle_access_unit(&mut self) -> Option<Vec<u8>> {
        if !self.has_pending_vcl_frame() {
            return None;
        }
        if let Some(sc_len) = leading_start_code_len(&self.pending) {
            if self.pending.len() > sc_len {
                self.current_au.extend_from_slice(&self.pending);
            }
        }
        self.pending.clear();
        self.current_au_has_vcl = false;
        if self.current_au.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.current_au))
        }
    }

    /// Flushes the final buffered Access Unit at end-of-stream, if any valid NAL data remains.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if !self.synchronized {
            self.pending.clear();
            return None;
        }

        if let Some(sc_len) = leading_start_code_len(&self.pending) {
            if self.pending.len() > sc_len {
                self.current_au.extend_from_slice(&self.pending);
            }
        }
        self.pending.clear();
        self.synchronized = false;
        self.current_au_has_vcl = false;

        if self.current_au.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.current_au))
        }
    }
}
