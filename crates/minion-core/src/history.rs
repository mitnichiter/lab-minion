use crate::{HistoryBucket, TelemetrySample, SCHEMA_VERSION};
use chrono::{DateTime, Duration, Utc};
use std::collections::HashSet;
use uuid::Uuid;

struct OpenBucket {
    bucket: HistoryBucket,
    cpu_sum: f64,
    cpu_count: u32,
    memory_sum: u128,
    last_observed: DateTime<Utc>,
}

pub struct HistoryAccumulator {
    interval_secs: u64,
    current: Option<OpenBucket>,
    retired_sessions: HashSet<Uuid>,
    last_emitted: Option<(Uuid, u64)>,
}

impl HistoryAccumulator {
    pub fn new(interval_secs: u64) -> Self {
        Self {
            interval_secs: interval_secs.clamp(1, 3600),
            current: None,
            retired_sessions: HashSet::new(),
            last_emitted: None,
        }
    }

    pub fn push(&mut self, sample: &TelemetrySample) -> Option<HistoryBucket> {
        if sample.validate().is_err()
            || self.retired_sessions.contains(&sample.boot_id)
            || self
                .last_emitted
                .is_some_and(|(boot, seq)| boot == sample.boot_id && sample.sequence <= seq)
        {
            return None;
        }
        let timestamp = sample.observed_at.timestamp();
        let start_seconds =
            timestamp.div_euclid(self.interval_secs as i64) * self.interval_secs as i64;
        let start = DateTime::from_timestamp(start_seconds, 0)?;
        if let Some(current) = &self.current {
            if sample.device_id != current.bucket.device_id
                || sample.observed_at < current.last_observed
                || sample.boot_id == current.bucket.boot_id
                    && sample.sequence <= current.bucket.last_sequence
            {
                return None;
            }
        }
        let rollover = self.current.as_ref().is_some_and(|current| {
            current.bucket.boot_id != sample.boot_id || current.bucket.bucket_start != start
        });
        let completed = if rollover {
            if let Some(current) = &self.current {
                if current.bucket.boot_id != sample.boot_id {
                    self.retired_sessions.insert(current.bucket.boot_id);
                }
            }
            self.flush()
        } else {
            None
        };
        if self.current.is_none() {
            self.current = Some(OpenBucket {
                bucket: HistoryBucket {
                    schema_version: SCHEMA_VERSION,
                    device_id: sample.device_id,
                    boot_id: sample.boot_id,
                    bucket_start: start,
                    bucket_end: start + Duration::seconds(self.interval_secs as i64),
                    first_sequence: sample.sequence,
                    last_sequence: sample.sequence,
                    sample_count: 0,
                    cpu_avg_percent: None,
                    cpu_peak_percent: None,
                    memory_avg_bytes: 0,
                    memory_peak_bytes: 0,
                    memory_total_bytes: sample.memory_total_bytes,
                    min_disk_available_bytes: None,
                },
                cpu_sum: 0.0,
                cpu_count: 0,
                memory_sum: 0,
                last_observed: sample.observed_at,
            });
        }
        let current = self.current.as_mut().expect("bucket initialized");
        current.bucket.sample_count += 1;
        current.bucket.last_sequence = sample.sequence;
        current.last_observed = sample.observed_at;
        current.memory_sum += sample.memory_used_bytes as u128;
        current.bucket.memory_peak_bytes = current
            .bucket
            .memory_peak_bytes
            .max(sample.memory_used_bytes);
        current.bucket.memory_total_bytes = sample.memory_total_bytes;
        if let Some(cpu) = sample.cpu_percent {
            current.cpu_sum += cpu as f64;
            current.cpu_count += 1;
            current.bucket.cpu_peak_percent = Some(
                current
                    .bucket
                    .cpu_peak_percent
                    .map_or(cpu, |peak| peak.max(cpu)),
            );
        }
        if let Some(available) = sample.disks.iter().map(|disk| disk.available_bytes).min() {
            current.bucket.min_disk_available_bytes = Some(
                current
                    .bucket
                    .min_disk_available_bytes
                    .map_or(available, |previous| previous.min(available)),
            );
        }
        completed
    }

    pub fn flush(&mut self) -> Option<HistoryBucket> {
        self.current.take().map(|mut open| {
            open.bucket.cpu_avg_percent =
                (open.cpu_count > 0).then(|| (open.cpu_sum / open.cpu_count as f64) as f32);
            open.bucket.memory_avg_bytes =
                (open.memory_sum / open.bucket.sample_count as u128) as u64;
            self.last_emitted = Some((open.bucket.boot_id, open.bucket.last_sequence));
            open.bucket
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Capabilities;

    fn sample(boot: Uuid, sequence: u64, seconds: i64, cpu: Option<f32>) -> TelemetrySample {
        TelemetrySample {
            schema_version: 1,
            device_id: Uuid::from_u128(1),
            boot_id: boot,
            sequence,
            observed_at: DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap(),
            uptime_secs: 0,
            cpu_percent: cpu,
            memory_used_bytes: 200 + sequence,
            memory_total_bytes: 1000,
            disks: vec![],
            networks: vec![],
            processes: vec![],
            capabilities: Capabilities::default(),
        }
    }

    #[test]
    fn retains_peaks_and_ignores_duplicates_and_unavailable_cpu() {
        let boot = Uuid::new_v4();
        let mut history = HistoryAccumulator::new(60);
        history.push(&sample(boot, 0, 0, None));
        history.push(&sample(boot, 1, 2, Some(90.0)));
        history.push(&sample(boot, 1, 2, Some(0.0)));
        history.push(&sample(boot, 2, 4, Some(10.0)));
        let bucket = history.push(&sample(boot, 3, 60, Some(20.0))).unwrap();
        assert_eq!(bucket.sample_count, 3);
        assert_eq!(bucket.cpu_avg_percent, Some(50.0));
        assert_eq!(bucket.cpu_peak_percent, Some(90.0));
        assert_eq!(bucket.memory_avg_bytes, 201);
        assert_eq!(bucket.memory_peak_bytes, 202);
    }

    #[test]
    fn separates_boot_sessions_and_rejects_old_session_replay() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let mut history = HistoryAccumulator::new(60);
        history.push(&sample(first, 0, 0, Some(10.0)));
        let prior = history.push(&sample(second, 0, 2, Some(20.0))).unwrap();
        assert_eq!(prior.boot_id, first);
        history.push(&sample(first, 1, 4, Some(99.0)));
        let current = history.flush().unwrap();
        assert_eq!(current.boot_id, second);
        assert_eq!(current.sample_count, 1);
        assert_eq!(current.cpu_peak_percent, Some(20.0));
        history.push(&sample(second, 0, 2, Some(99.0)));
        assert!(history.flush().is_none());
    }
}
