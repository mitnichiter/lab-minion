use chrono::{DateTime, Utc};
use minion_core::{
    AuditEvent, Capabilities, DiskMetric, NetworkMetric, ProcessMetric, TelemetrySample,
    SCHEMA_VERSION,
};
use serde_json::json;
use std::{
    collections::{hash_map::Entry, HashMap},
    time::Instant,
};
use sysinfo::{Disks, Networks, ProcessRefreshKind, ProcessesToUpdate, System};
use uuid::Uuid;

pub struct Collector {
    system: System,
    disks: Disks,
    networks: Networks,
    device_id: Uuid,
    boot_id: Uuid,
    sequence: u64,
    previous: Instant,
    baseline_ready: bool,
    network_totals: HashMap<String, (u64, u64)>,
    process_state: HashMap<(u32, u64), SeenProcess>,
    process_events: Vec<AuditEvent>,
}

struct SeenProcess {
    name: String,
    seen: bool,
}

/// Keeps the telemetry session across a service restart only when both clocks
/// support uninterrupted OS uptime. CPU/network baselines are never persisted.
pub fn resume_identity(
    device_id: Uuid,
    previous: Option<&TelemetrySample>,
    current_uptime_secs: u64,
    now: DateTime<Utc>,
) -> (Uuid, u64) {
    if let Some(previous) = previous.filter(|sample| {
        sample.device_id == device_id && sample.validate().is_ok() && sample.sequence < u64::MAX
    }) {
        if let Some(uptime_delta) = current_uptime_secs.checked_sub(previous.uptime_secs) {
            let wall_delta = now.signed_duration_since(previous.observed_at);
            // A backwards wall clock is not evidence of continuity. Avoid
            // unsigned casts that could turn it into an enormous positive gap.
            if wall_delta >= chrono::Duration::zero() {
                let drift = (i128::from(wall_delta.num_milliseconds())
                    - i128::from(uptime_delta) * 1000)
                    .abs();
                if drift <= 30_000 {
                    return (previous.boot_id, previous.sequence);
                }
            }
        }
    }
    (Uuid::new_v4(), 0)
}

impl Collector {
    pub fn new(device_id: Uuid) -> Self {
        let mut system = System::new();
        system.refresh_cpu_all();
        Self {
            system,
            disks: Disks::new_with_refreshed_list(),
            networks: Networks::new_with_refreshed_list(),
            device_id,
            boot_id: Uuid::new_v4(),
            sequence: 0,
            previous: Instant::now(),
            baseline_ready: false,
            network_totals: HashMap::new(),
            process_state: HashMap::new(),
            process_events: Vec::new(),
        }
    }

    pub fn resume(
        device_id: Uuid,
        previous: Option<&TelemetrySample>,
        current_uptime_secs: u64,
        now: DateTime<Utc>,
    ) -> Self {
        let (boot_id, sequence) = resume_identity(device_id, previous, current_uptime_secs, now);
        let mut collector = Self::new(device_id);
        collector.boot_id = boot_id;
        collector.sequence = sequence;
        collector
    }

    pub fn sample(&mut self, session_ready: bool) -> TelemetrySample {
        let elapsed = self.previous.elapsed().as_secs_f64();
        self.previous = Instant::now();
        self.system.refresh_cpu_all();
        self.system.refresh_memory();
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        self.disks.refresh(true);
        self.networks.refresh(true);
        let rates_ready =
            self.baseline_ready && elapsed >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.as_secs_f64();
        self.track_processes();
        let mut ranked: Vec<_> = self.system.processes().iter().collect();
        let compare = |a: &(&sysinfo::Pid, &sysinfo::Process),
                       b: &(&sysinfo::Pid, &sysinfo::Process)| {
            b.1.cpu_usage()
                .total_cmp(&a.1.cpu_usage())
                .then(b.1.memory().cmp(&a.1.memory()))
        };
        if ranked.len() > 30 {
            ranked.select_nth_unstable_by(30, compare);
            ranked.truncate(30);
        }
        ranked.sort_unstable_by(compare);
        let processes = ranked
            .into_iter()
            .map(|(pid, process)| ProcessMetric {
                pid: pid.as_u32(),
                name: process.name().to_string_lossy().chars().take(256).collect(),
                cpu_percent: if rates_ready {
                    process.cpu_usage()
                } else {
                    0.0
                },
                memory_bytes: process.memory(),
            })
            .collect();
        self.network_totals
            .retain(|name, _| self.networks.iter().any(|(current, _)| current == name));
        let networks = self
            .networks
            .iter()
            .take(64)
            .map(|(name, network)| {
                let totals = (network.total_received(), network.total_transmitted());
                let previous = self.network_totals.insert(name.clone(), totals);
                let received = previous.and_then(|old| totals.0.checked_sub(old.0));
                let transmitted = previous.and_then(|old| totals.1.checked_sub(old.1));
                NetworkMetric {
                    interface: name.chars().take(64).collect(),
                    received_bytes_per_sec: if rates_ready {
                        received.map(|bytes| bytes as f64 / elapsed)
                    } else {
                        None
                    },
                    transmitted_bytes_per_sec: if rates_ready {
                        transmitted.map(|bytes| bytes as f64 / elapsed)
                    } else {
                        None
                    },
                }
            })
            .collect();
        self.sequence += 1;
        let sample = TelemetrySample {
            schema_version: SCHEMA_VERSION,
            device_id: self.device_id,
            boot_id: self.boot_id,
            sequence: self.sequence,
            observed_at: Utc::now(),
            uptime_secs: System::uptime(),
            cpu_percent: rates_ready.then(|| self.system.global_cpu_usage()),
            memory_used_bytes: self.system.used_memory(),
            memory_total_bytes: self.system.total_memory(),
            disks: self
                .disks
                .iter()
                .take(64)
                .map(|disk| DiskMetric {
                    mount: disk
                        .mount_point()
                        .to_string_lossy()
                        .chars()
                        .take(256)
                        .collect(),
                    total_bytes: disk.total_space(),
                    available_bytes: disk.available_space(),
                })
                .collect(),
            networks,
            processes,
            capabilities: Capabilities {
                screen_capture: cfg!(windows) && session_ready,
                input_lock: cfg!(windows) && session_ready,
                temperatures: false,
                website_policy: cfg!(windows),
            },
        };
        self.baseline_ready = true;
        sample
    }

    pub fn take_process_events(&mut self) -> Vec<AuditEvent> {
        std::mem::take(&mut self.process_events)
    }

    fn track_processes(&mut self) {
        for process in self.process_state.values_mut() {
            process.seen = false;
        }
        let device_id = self.device_id;
        let boot_id = self.boot_id;
        let sequence = self.sequence + 1;
        let now = Utc::now();
        let event = |action: &str, pid: u32, start_time: u64, name: &str| AuditEvent {
            event_id: Uuid::new_v4(),
            device_id,
            actor: "agent".into(),
            action: action.into(),
            occurred_at: now,
            command_id: None,
            outcome: "observed".into(),
            details: json!({"pid":pid,"name":name,"start_time":start_time,"boot_id":boot_id,"sequence":sequence}),
        };
        for (pid, process) in self.system.processes() {
            let key = (pid.as_u32(), process.start_time());
            match self.process_state.entry(key) {
                Entry::Occupied(mut previous) => previous.get_mut().seen = true,
                Entry::Vacant(slot) => {
                    let name: String = process.name().to_string_lossy().chars().take(256).collect();
                    if self.baseline_ready {
                        self.process_events
                            .push(event("process.started", key.0, key.1, &name));
                    }
                    slot.insert(SeenProcess { name, seen: true });
                }
            }
        }
        let events = &mut self.process_events;
        self.process_state.retain(|(pid, start), process| {
            if !process.seen && self.baseline_ready {
                events.push(event("process.exited", *pid, *start, &process.name));
            }
            process.seen
        });
        if !self.baseline_ready {
            self.process_events.push(AuditEvent {event_id:Uuid::new_v4(),device_id,actor:"agent".into(),action:"process.inventory".into(),occurred_at:now,command_id:None,outcome:"observed".into(),details:json!({"process_count":self.process_state.len(),"boot_id":boot_id,"sequence":sequence,"observation":"Periodic snapshots cannot observe processes that start and exit between samples"})});
        }
    }
}
