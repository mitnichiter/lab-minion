use anyhow::{bail, ensure, Result};
use minion_core::screen::VideoPacket;
use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, RwLock,
};
use tokio::sync::mpsc;

#[cfg(windows)]
#[path = "video_bench.rs"]
mod bench;
#[cfg(windows)]
#[path = "video_windows.rs"]
mod platform;

const MAX_ACCESS_UNIT: usize = 2 * 1024 * 1024;
const FRAME_QUEUE: usize = 3;

#[derive(Clone, Copy, Debug)]
pub struct VideoConfig {
    pub max_width: u32,
    pub max_height: u32,
    pub target_fps: u32,
    pub bitrate_bps: u32,
}
impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            max_width: 1920,
            max_height: 1080,
            target_fps: 60,
            bitrate_bps: 6_000_000,
        }
    }
}
impl VideoConfig {
    fn validate(self) -> Result<()> {
        ensure!(
            (2..=1920).contains(&self.max_width) && self.max_width % 2 == 0,
            "Video width must be even and within 2..1920"
        );
        ensure!(
            (2..=1080).contains(&self.max_height) && self.max_height % 2 == 0,
            "Video height must be even and within 2..1080"
        );
        ensure!(
            (1..=60).contains(&self.target_fps),
            "Video target FPS must be within 1..60"
        );
        ensure!(
            (64_000..=20_000_000).contains(&self.bitrate_bps),
            "Video bitrate must be within 64000..20000000"
        );
        Ok(())
    }
    fn dimensions(self, width: u32, height: u32) -> Result<(u32, u32)> {
        ensure!(
            width >= 2 && height >= 2,
            "Capture source has no usable pixels"
        );
        let scale = (self.max_width as f64 / width as f64)
            .min(self.max_height as f64 / height as f64)
            .min(1.0);
        Ok((
            ((width as f64 * scale) as u32 & !1).max(2),
            ((height as f64 * scale) as u32 & !1).max(2),
        ))
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct VideoInfo {
    pub encoder_mode: String,
    pub capture_backend: String,
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
}

struct Shared {
    stop: AtomicBool,
    keyframe: AtomicBool,
    info: RwLock<VideoInfo>,
    shutdown: Mutex<Option<Box<dyn FnOnce() -> Result<()> + Send>>>,
    origin: std::time::Instant,
}
#[derive(Clone)]
pub struct VideoCaptureControl {
    shared: Arc<Shared>,
}
impl VideoCaptureControl {
    pub fn request_keyframe(&self) {
        self.shared.keyframe.store(true, Ordering::Release);
    }
    pub fn stop(&self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Release);
        // Serialize concurrent stop calls, including Drop, until both threads are joined.
        let mut shutdown = self
            .shared
            .shutdown
            .lock()
            .map_err(|_| anyhow::anyhow!("Video shutdown lock poisoned"))?;
        if let Some(stop) = shutdown.take() {
            stop()?;
        }
        Ok(())
    }
}

pub struct VideoCapture {
    pub frames: mpsc::Receiver<Result<VideoPacket>>,
    pub control: VideoCaptureControl,
}
impl VideoCapture {
    pub fn start(config: VideoConfig) -> Result<Self> {
        config.validate()?;
        #[cfg(windows)]
        {
            platform::start(config, None)
        }
        #[cfg(not(windows))]
        {
            bail!("H.264 screen capture requires an interactive Windows 10/11 desktop, D3D11, DXGI duplication or Windows Graphics Capture, and Media Foundation")
        }
    }
    pub fn info(&self) -> VideoInfo {
        self.control
            .shared
            .info
            .read()
            .map(|i| i.clone())
            .unwrap_or_default()
    }
}
impl Drop for VideoCapture {
    fn drop(&mut self) {
        let _ = self.control.stop();
    }
}

#[derive(Debug, Serialize)]
pub struct VideoBenchmark {
    pub source: &'static str,
    pub encoder_mode: String,
    pub capture_backend: String,
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub measurement_ms: u64,
    pub encoded_frames: u64,
    pub actual_fps: f64,
    pub average_capture_to_encode_ms: f64,
    pub max_capture_to_encode_ms: f64,
    pub encoded_bytes: u64,
}

pub async fn benchmark() -> Result<VideoBenchmark> {
    #[cfg(windows)]
    {
        bench::run().await
    }
    #[cfg(not(windows))]
    {
        bail!("The generated-window video benchmark requires Windows")
    }
}

// The encoder may expose Annex B or ISO/IEC 14496-15 length-prefixed NALs.
// Cache configuration across samples, but never label a non-IDR picture as random access.
#[derive(Default)]
struct AvcFramer {
    length_size: Option<usize>,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}
impl AvcFramer {
    fn configuration(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes[0] != 1 {
            for nal in annex_b_units(bytes)? {
                self.remember(nal)?;
            }
            return Ok(());
        }
        ensure!(bytes.len() >= 7, "Truncated AVC decoder configuration");
        self.length_size = Some((bytes[4] as usize & 3) + 1);
        ensure!(self.length_size != Some(3), "Reserved AVC NAL length size");
        let mut cursor = 6;
        for _ in 0..(bytes[5] & 31) {
            self.remember(config_nal(bytes, &mut cursor)?)?;
        }
        ensure!(cursor < bytes.len(), "Missing AVC PPS count");
        let count = bytes[cursor];
        cursor += 1;
        for _ in 0..count {
            self.remember(config_nal(bytes, &mut cursor)?)?;
        }
        Ok(())
    }
    fn remember(&mut self, nal: &[u8]) -> Result<()> {
        ensure!(
            !nal.is_empty() && nal[0] & 0x80 == 0,
            "Invalid AVC NAL header"
        );
        let set = match nal[0] & 31 {
            7 => &mut self.sps,
            8 => &mut self.pps,
            _ => return Ok(()),
        };
        ensure!(nal.len() <= 64 * 1024, "Oversized AVC parameter set");
        if !set.iter().any(|old| old == nal) {
            // A format change restarts capture; an encoder may still repeat/update a small set.
            ensure!(set.len() < 32, "Too many AVC parameter sets");
            set.push(nal.to_vec());
        }
        Ok(())
    }
    fn access_unit(&mut self, bytes: &[u8]) -> Result<(bytes::Bytes, bool)> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_ACCESS_UNIT,
            "Invalid encoded access-unit size"
        );
        let units = if start_code(bytes, 0).is_some() {
            annex_b_units(bytes)?
        } else {
            let n = self.length_size.unwrap_or(4);
            let mut units = Vec::new();
            let mut cursor = 0;
            while cursor < bytes.len() {
                ensure!(bytes.len() - cursor >= n, "Truncated AVC NAL length");
                let mut length = 0usize;
                for b in &bytes[cursor..cursor + n] {
                    length = (length << 8) | *b as usize;
                }
                cursor += n;
                ensure!(
                    length > 0 && length <= bytes.len() - cursor,
                    "Invalid AVC NAL length"
                );
                units.push(&bytes[cursor..cursor + length]);
                cursor += length;
            }
            units
        };
        let mut idr = false;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_picture = false;
        for nal in &units {
            self.remember(nal)?;
            has_picture |= matches!(nal[0] & 31, 1..=5);
            match nal[0] & 31 {
                5 => idr = true,
                7 => has_sps = true,
                8 => has_pps = true,
                _ => {}
            }
        }
        ensure!(has_picture, "H.264 access unit contains no coded picture");
        if idr {
            ensure!(
                !self.sps.is_empty() && !self.pps.is_empty(),
                "IDR has no SPS/PPS configuration"
            );
        }
        let prefix_size = if idr {
            self.sps
                .iter()
                .filter(|_| !has_sps)
                .chain(self.pps.iter().filter(|_| !has_pps))
                .map(|n| n.len() + 4)
                .sum()
        } else {
            0
        };
        let size = units.iter().map(|n| n.len() + 4).sum::<usize>() + prefix_size;
        ensure!(size <= MAX_ACCESS_UNIT, "Annex-B access unit exceeds 2MiB");
        let mut output = Vec::with_capacity(size);
        if idr {
            if !has_sps {
                for nal in &self.sps {
                    append_nal(&mut output, nal);
                }
            }
            if !has_pps {
                for nal in &self.pps {
                    append_nal(&mut output, nal);
                }
            }
        }
        for nal in units {
            append_nal(&mut output, nal);
        }
        Ok((output.into(), idr))
    }
}
fn config_nal<'a>(bytes: &'a [u8], cursor: &mut usize) -> Result<&'a [u8]> {
    ensure!(
        bytes.len().saturating_sub(*cursor) >= 2,
        "Truncated AVC parameter-set length"
    );
    let size = u16::from_be_bytes([bytes[*cursor], bytes[*cursor + 1]]) as usize;
    *cursor += 2;
    ensure!(
        size > 0 && size <= bytes.len() - *cursor,
        "Truncated AVC parameter set"
    );
    let nal = &bytes[*cursor..*cursor + size];
    *cursor += size;
    Ok(nal)
}
fn append_nal(output: &mut Vec<u8>, nal: &[u8]) {
    output.extend_from_slice(&[0, 0, 0, 1]);
    output.extend_from_slice(nal);
}
fn start_code(bytes: &[u8], at: usize) -> Option<usize> {
    if bytes.get(at..at + 4) == Some(&[0, 0, 0, 1]) {
        Some(4)
    } else if bytes.get(at..at + 3) == Some(&[0, 0, 1]) {
        Some(3)
    } else {
        None
    }
}
fn annex_b_units(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    let mut cursor = 0;
    let mut units = Vec::new();
    while cursor < bytes.len() {
        let prefix = start_code(bytes, cursor)
            .ok_or_else(|| anyhow::anyhow!("Invalid Annex-B start code"))?;
        let begin = cursor + prefix;
        cursor = begin;
        while cursor < bytes.len() && start_code(bytes, cursor).is_none() {
            cursor += 1;
        }
        let mut end = cursor;
        // Annex B trailing_zero_8bits are not part of the NAL unit.
        while end > begin && bytes[end - 1] == 0 {
            end -= 1;
        }
        ensure!(end > begin, "Empty Annex-B NAL unit");
        units.push(&bytes[begin..end]);
    }
    ensure!(!units.is_empty(), "Empty Annex-B access unit");
    Ok(units)
}

struct GopQueue {
    sender: mpsc::Sender<Result<VideoPacket>>,
    awaiting_idr: bool,
    shared: Arc<Shared>,
}
impl GopQueue {
    fn send(&mut self, packet: VideoPacket) -> Result<()> {
        ensure!(!self.sender.is_closed(), "Video receiver disconnected");
        if self.awaiting_idr && !packet.keyframe {
            return Ok(());
        }
        // Leave one slot for a fatal error so failure is observable even under backpressure.
        if self.sender.capacity() <= 1 {
            self.awaiting_idr = true;
            self.shared.keyframe.store(true, Ordering::Release);
            return Ok(());
        }
        let keyframe = packet.keyframe;
        match self.sender.try_send(Ok(packet)) {
            Ok(()) => {
                if keyframe {
                    self.awaiting_idr = false;
                }
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => bail!("Video receiver disconnected"),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.awaiting_idr = true;
                self.shared.keyframe.store(true, Ordering::Release);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avcc_configuration_makes_each_idr_self_contained() {
        let mut framer = AvcFramer::default();
        framer
            .configuration(&[
                1, 66, 0, 31, 255, 225, 0, 2, 0x67, 0x42, 1, 0, 2, 0x68, 0xce,
            ])
            .unwrap();
        let (payload, keyframe) = framer.access_unit(&[0, 0, 0, 2, 0x65, 0x88]).unwrap();
        assert!(keyframe);
        assert_eq!(
            &payload[..],
            &[0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88]
        );
        let (_, keyframe) = framer.access_unit(&[0, 0, 0, 2, 0x41, 0x99]).unwrap();
        assert!(!keyframe);
    }
    #[test]
    fn malformed_lengths_and_unconfigured_idr_are_rejected() {
        let mut framer = AvcFramer::default();
        assert!(framer.access_unit(&[0, 0, 0, 9, 0x41]).is_err());
        assert!(framer.access_unit(&[0, 0, 1, 0x65, 1]).is_err());
        assert!(framer
            .configuration(&[1, 66, 0, 31, 255, 225, 0, 8, 0x67])
            .is_err());
    }
    #[test]
    fn annex_b_accepts_mixed_start_codes_without_duplicate_parameter_sets() {
        let mut framer = AvcFramer::default();
        let (payload, keyframe) = framer
            .access_unit(&[0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3])
            .unwrap();
        assert!(keyframe);
        assert_eq!(annex_b_units(&payload).unwrap().len(), 3);
    }
    #[test]
    fn parameter_sets_alone_are_not_video_frames() {
        let mut framer = AvcFramer::default();
        assert!(framer
            .access_unit(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2])
            .is_err());
    }
    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            stop: AtomicBool::new(false),
            keyframe: AtomicBool::new(false),
            info: RwLock::new(VideoInfo::default()),
            shutdown: Mutex::new(None),
            origin: std::time::Instant::now(),
        })
    }
    fn packet(sequence: u64, keyframe: bool) -> VideoPacket {
        VideoPacket {
            sequence,
            presentation_time_us: sequence,
            width: 2,
            height: 2,
            keyframe,
            payload: bytes::Bytes::new(),
        }
    }
    #[test]
    fn overflow_discards_dependants_until_a_delivered_idr() {
        let (sender, mut receiver) = mpsc::channel(FRAME_QUEUE);
        let shared = shared();
        let mut queue = GopQueue {
            sender,
            awaiting_idr: true,
            shared: shared.clone(),
        };
        queue.send(packet(0, true)).unwrap();
        queue.send(packet(1, false)).unwrap();
        queue.send(packet(2, false)).unwrap();
        assert!(shared.keyframe.load(Ordering::Acquire));
        assert_eq!(receiver.try_recv().unwrap().unwrap().sequence, 0);
        assert_eq!(receiver.try_recv().unwrap().unwrap().sequence, 1);
        queue.send(packet(3, false)).unwrap();
        assert!(receiver.try_recv().is_err());
        queue.send(packet(4, true)).unwrap();
        queue.send(packet(5, false)).unwrap();
        assert_eq!(receiver.try_recv().unwrap().unwrap().sequence, 4);
        assert_eq!(receiver.try_recv().unwrap().unwrap().sequence, 5);
    }
    #[test]
    fn disconnected_video_consumer_stops_the_producer() {
        let (sender, receiver) = mpsc::channel(FRAME_QUEUE);
        let mut queue = GopQueue {
            sender,
            awaiting_idr: false,
            shared: shared(),
        };
        drop(receiver);
        assert!(queue.send(packet(0, true)).is_err());
    }
    #[test]
    fn scaling_respects_even_protocol_bounds_and_aspect() {
        assert_eq!(
            VideoConfig::default().dimensions(3840, 2160).unwrap(),
            (1920, 1080)
        );
        assert_eq!(
            VideoConfig::default().dimensions(1080, 1920).unwrap(),
            (606, 1080)
        );
    }
}
