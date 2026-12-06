//! Minimal HEVC / H.264 Annex-B helpers used to enforce PROTOCOL.md §3.1
//! ("every keyframe carries VPS + SPS + PPS in-band"; H.264: SPS + PPS).

pub const HEVC_NAL_IDR_W_RADL: u8 = 19;
pub const HEVC_NAL_IDR_N_LP: u8 = 20;
pub const HEVC_NAL_VPS: u8 = 32;
pub const HEVC_NAL_SPS: u8 = 33;
pub const HEVC_NAL_PPS: u8 = 34;

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Splits an Annex-B byte stream into NAL units (without start codes).
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        // Trailing zero bytes belong to the next 4-byte start code / trailing_zero_8bits.
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        out.push(&data[s..end]);
    }
    out
}

pub fn hevc_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| (b >> 1) & 0x3F)
}

pub fn hevc_contains_idr(data: &[u8]) -> bool {
    nal_units(data)
        .iter()
        .filter_map(|n| hevc_nal_type(n))
        .any(|t| t == HEVC_NAL_IDR_W_RADL || t == HEVC_NAL_IDR_N_LP)
}

/// Returns VPS+SPS+PPS (each with a 4-byte start code) if all three are present.
pub fn hevc_parameter_sets(data: &[u8]) -> Option<Vec<u8>> {
    let (mut vps, mut sps, mut pps) = (false, false, false);
    let mut out = Vec::new();
    for nal in nal_units(data) {
        match hevc_nal_type(nal) {
            Some(HEVC_NAL_VPS) => vps = true,
            Some(HEVC_NAL_SPS) => sps = true,
            Some(HEVC_NAL_PPS) => pps = true,
            _ => continue,
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
    }
    (vps && sps && pps).then_some(out)
}

pub const H264_NAL_IDR: u8 = 5;
pub const H264_NAL_SPS: u8 = 7;
pub const H264_NAL_PPS: u8 = 8;

pub fn h264_nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1F)
}

pub fn h264_contains_idr(data: &[u8]) -> bool {
    nal_units(data).iter().filter_map(|n| h264_nal_type(n)).any(|t| t == H264_NAL_IDR)
}

/// Returns SPS+PPS (each with a 4-byte start code) if both are present.
pub fn h264_parameter_sets(data: &[u8]) -> Option<Vec<u8>> {
    let (mut sps, mut pps) = (false, false);
    let mut out = Vec::new();
    for nal in nal_units(data) {
        match h264_nal_type(nal) {
            Some(H264_NAL_SPS) => sps = true,
            Some(H264_NAL_PPS) => pps = true,
            _ => continue,
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
    }
    (sps && pps).then_some(out)
}

/// `codec` is the PROTOCOL codec name: `"h264"`, anything else is treated as HEVC.
pub fn contains_idr(codec: &str, data: &[u8]) -> bool {
    if codec.eq_ignore_ascii_case("h264") { h264_contains_idr(data) } else { hevc_contains_idr(data) }
}

/// See [`contains_idr`] for `codec`.
pub fn parameter_sets(codec: &str, data: &[u8]) -> Option<Vec<u8>> {
    if codec.eq_ignore_ascii_case("h264") { h264_parameter_sets(data) } else { hevc_parameter_sets(data) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(t: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![t << 1, 0x01];
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let mut s = vec![0, 0, 0, 1];
        s.extend(nal(HEVC_NAL_VPS, &[0xAA]));
        s.extend([0, 0, 1]);
        s.extend(nal(HEVC_NAL_SPS, &[0xBB]));
        s.extend([0, 0, 0, 1]);
        s.extend(nal(HEVC_NAL_PPS, &[0xCC]));
        s.extend([0, 0, 0, 1]);
        s.extend(nal(HEVC_NAL_IDR_W_RADL, &[0x80, 0x11]));

        let units = nal_units(&s);
        assert_eq!(units.len(), 4);
        assert_eq!(units[1], &nal(HEVC_NAL_SPS, &[0xBB])[..]);
        assert!(hevc_contains_idr(&s));
        let ps = hevc_parameter_sets(&s).unwrap();
        assert_eq!(nal_units(&ps).len(), 3);
    }

    #[test]
    fn p_frame_has_no_parameter_sets() {
        let mut s = vec![0, 0, 0, 1];
        s.extend(nal(1, &[0x80]));
        assert!(!hevc_contains_idr(&s));
        assert!(hevc_parameter_sets(&s).is_none());
    }

    #[test]
    fn h264_idr_and_parameter_sets() {
        let mut s = vec![0, 0, 0, 1, 0x67, 0x42]; // SPS
        s.extend([0, 0, 0, 1, 0x68, 0xCE]); // PPS
        s.extend([0, 0, 0, 1, 0x65, 0x88]); // IDR slice
        assert!(h264_contains_idr(&s));
        assert!(contains_idr("h264", &s));
        let ps = parameter_sets("H264", &s).unwrap();
        assert_eq!(nal_units(&ps).len(), 2);

        let p = vec![0, 0, 0, 1, 0x41, 0x9A]; // non-IDR slice
        assert!(!h264_contains_idr(&p));
        assert!(h264_parameter_sets(&p).is_none());
    }
}
