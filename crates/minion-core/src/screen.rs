use bytes::{BufMut, Bytes, BytesMut};

pub const PROTOCOL_VERSION: u8 = 2;
pub const HEADER_SIZE: usize = 32;
pub const MAX_PAYLOAD_SIZE: usize = 2 * 1024 * 1024;
pub const MAX_PACKET_SIZE: usize = HEADER_SIZE + MAX_PAYLOAD_SIZE;
pub const MAX_WIDTH: u16 = 1920;
pub const MAX_HEIGHT: u16 = 1080;
pub const MAX_PIXELS: u32 = 2_073_600;
pub const MAX_FPS: u32 = 60;
pub const BITRATE_BPS: u32 = 6_000_000;
pub const FANOUT_CAPACITY: usize = 4;

#[derive(Debug, thiserror::Error)]
#[error("invalid video packet: {0}")]
pub struct VideoError(pub &'static str);

#[derive(Clone, Debug)]
pub struct VideoPacket {
    pub sequence: u64,
    pub presentation_time_us: u64,
    pub width: u16,
    pub height: u16,
    pub keyframe: bool,
    pub payload: Bytes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnnexBInfo {
    pub sps: bool,
    pub pps: bool,
    pub idr: bool,
}

fn start_code(data: &[u8], offset: usize) -> Option<usize> {
    if data.get(offset..offset + 4) == Some(&[0, 0, 0, 1]) {
        Some(4)
    } else if data.get(offset..offset + 3) == Some(&[0, 0, 1]) {
        Some(3)
    } else {
        None
    }
}

pub fn validate_annex_b(data: &[u8], keyframe: bool) -> Result<AnnexBInfo, VideoError> {
    if data.is_empty() || data.len() > MAX_PAYLOAD_SIZE {
        return Err(VideoError("payload size outside bounds"));
    }
    let mut info = AnnexBInfo::default();
    let mut offset = 0;
    let mut vcl = false;
    while offset < data.len() {
        let length = start_code(data, offset).ok_or(VideoError("Annex-B start code missing"))?;
        let begin = offset + length;
        let mut end = begin;
        while end < data.len() && start_code(data, end).is_none() {
            end += 1;
        }
        let nal = data.get(begin..end).filter(|n| !n.is_empty())
            .ok_or(VideoError("empty NAL unit"))?;
        if nal[0] & 0x80 != 0 {
            return Err(VideoError("forbidden NAL bit set"));
        }
        match nal[0] & 0x1f {
            1..=4 => vcl = true,
            5 => {
                if keyframe && (!info.sps || !info.pps) {
                    return Err(VideoError("IDR must follow SPS and PPS"));
                }
                info.idr = true;
                vcl = true;
            }
            7 => info.sps = true,
            8 => info.pps = true,
            6 | 9..=12 => {},
            _ => return Err(VideoError("unsupported NAL unit")),
        }
        offset = end;
    }
    if !vcl || keyframe != info.idr || (keyframe && (!info.sps || !info.pps)) {
        return Err(VideoError("access unit is not a complete declared frame"));
    }
    Ok(info)
}

impl VideoPacket {
    pub fn validate(&self) -> Result<(), VideoError> {
        if self.width == 0 || self.height == 0 || self.width % 2 != 0 || self.height % 2 != 0
            || self.width > MAX_WIDTH || self.height > MAX_HEIGHT
            || u32::from(self.width) * u32::from(self.height) > MAX_PIXELS {
            return Err(VideoError("dimensions outside bounds"));
        }
        validate_annex_b(&self.payload, self.keyframe)?;
        Ok(())
    }

    pub fn encode(&self) -> Result<Bytes, VideoError> {
        self.validate()?;
        let mut bytes = BytesMut::with_capacity(HEADER_SIZE + self.payload.len());
        bytes.extend_from_slice(b"LMV2");
        bytes.put_u8(PROTOCOL_VERSION);
        bytes.put_u8(u8::from(self.keyframe));
        bytes.put_u16(0);
        bytes.put_u64(self.sequence);
        bytes.put_u64(self.presentation_time_us);
        bytes.put_u16(self.width);
        bytes.put_u16(self.height);
        bytes.put_u32(self.payload.len() as u32);
        bytes.extend_from_slice(&self.payload);
        Ok(bytes.freeze())
    }

    pub fn decode(bytes: Bytes) -> Result<Self, VideoError> {
        if bytes.len() < HEADER_SIZE || bytes.len() > MAX_PACKET_SIZE || &bytes[..4] != b"LMV2"
            || bytes[4] != PROTOCOL_VERSION || bytes[5] & !1 != 0 || bytes[6..8] != [0, 0] {
            return Err(VideoError("invalid header"));
        }
        let payload_len = u32::from_be_bytes(bytes[28..32].try_into().unwrap()) as usize;
        if payload_len != bytes.len() - HEADER_SIZE {
            return Err(VideoError("payload length mismatch"));
        }
        let packet = Self {
            sequence: u64::from_be_bytes(bytes[8..16].try_into().unwrap()),
            presentation_time_us: u64::from_be_bytes(bytes[16..24].try_into().unwrap()),
            width: u16::from_be_bytes(bytes[24..26].try_into().unwrap()),
            height: u16::from_be_bytes(bytes[26..28].try_into().unwrap()),
            keyframe: bytes[5] == 1,
            payload: bytes.slice(HEADER_SIZE..),
        };
        packet.validate()?;
        Ok(packet)
    }
}

/// A decoder must reacquire an independently decodable GOP after any gap.
#[derive(Default, Debug)]
pub struct GopGate {
    last: Option<(u64, u64, u16, u16)>,
    waiting: bool,
}

impl GopGate {
    pub fn reset(&mut self) {
        self.last = None;
        self.waiting = true;
    }

    pub fn accept(&mut self, packet: &VideoPacket) -> bool {
        let continuous = self.last.is_some_and(|(seq, pts, width, height)| {
            seq.checked_add(1) == Some(packet.sequence)
                && packet.presentation_time_us > pts
                && (width, height) == (packet.width, packet.height)
        });
        let newer = self.last.is_none_or(|(seq, pts, _, _)| {
            packet.sequence > seq && packet.presentation_time_us > pts
        });
        if !continuous && !packet.keyframe {
            self.waiting = true;
        }
        if !newer || ((!continuous || self.waiting) && !packet.keyframe) {
            return false;
        }
        self.last = Some((packet.sequence, packet.presentation_time_us, packet.width, packet.height));
        self.waiting = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(sequence: u64, keyframe: bool) -> VideoPacket {
        VideoPacket { sequence, presentation_time_us: sequence * 16_667, width: 1920, height: 1080,
            keyframe, payload: Bytes::from_static(if keyframe {
                &[0,0,0,1,0x67,0x42,0,0,0,1,0x68,0xce,0,0,0,1,0x65,0x88]
            } else { &[0,0,1,0x41,0x88] }) }
    }

    #[test]
    fn wire_roundtrip_preserves_timing_and_payload() {
        let input = packet(7, true);
        let wire = input.encode().unwrap();
        assert_eq!(&wire[..8], &[b'L',b'M',b'V',b'2',2,1,0,0]);
        let output = VideoPacket::decode(wire).unwrap();
        assert_eq!(output.sequence, input.sequence);
        assert_eq!(output.presentation_time_us, input.presentation_time_us);
        assert_eq!((output.width, output.height), (1920,1080));
        assert_eq!(output.payload, input.payload);
    }

    #[test]
    fn malformed_headers_and_access_units_are_rejected() {
        let wire = packet(0, true).encode().unwrap();
        for index in [0,4,5,6,7,28,31] {
            let mut corrupt = wire.to_vec();
            corrupt[index] ^= 0x80;
            assert!(VideoPacket::decode(corrupt.into()).is_err());
        }
        assert!(VideoPacket::decode(wire.slice(..31)).is_err());
        for payload in [&[0,0,1,0x65,1][..], &[0,0,1,0x67,1,0,0,1,0x68,1][..], &[0,0,1][..], &[0,0,1,0xe5,1][..]] {
            assert!(validate_annex_b(payload, true).is_err());
        }
        let mut invalid = packet(0, true);
        invalid.width = 1919;
        assert!(invalid.encode().is_err());
        invalid.width = 1922;
        assert!(invalid.encode().is_err());
        invalid.width = 1920;
        invalid.payload = Bytes::from(vec![0; MAX_PAYLOAD_SIZE + 1]);
        assert!(invalid.encode().is_err());
    }

    #[test]
    fn loss_discards_dependants_until_new_self_contained_keyframe() {
        let mut gate = GopGate::default();
        assert!(!gate.accept(&packet(0, false)));
        assert!(gate.accept(&packet(1, true)));
        assert!(gate.accept(&packet(2, false)));
        assert!(!gate.accept(&packet(4, false)));
        assert!(!gate.accept(&packet(5, false)));
        assert!(gate.accept(&packet(6, true)));
        assert!(!gate.accept(&packet(6, true)));
        gate.reset();
        assert!(!gate.accept(&packet(0, false)));
        assert!(gate.accept(&packet(0, true)));
    }
}
