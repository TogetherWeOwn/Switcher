use crate::HostLoad;
use std::str::FromStr;
use switcher_domain::Timestamp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FleetLayout {
    #[default]
    Auto,
    Rings,
    Rows,
    Peak,
}

impl FromStr for FleetLayout {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "rings" => Ok(Self::Rings),
            "rows" => Ok(Self::Rows),
            "peak" => Ok(Self::Peak),
            _ => Err("unknown fleet layout"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PeerReport {
    pub load: HostLoad,
    /// Receipt time as measured by the local host.
    pub received_at: Timestamp,
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub last_report: Option<PeerReport>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MachineState {
    Reporting(HostLoad),
    AwaitingFirstReport,
    Disconnected { last_seen: Option<Timestamp> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub selected: bool,
    pub state: MachineState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeakReading {
    pub machine_id: String,
    pub percent: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FleetPeaks {
    pub cpu: Option<PeakReading>,
    pub memory: Option<PeakReading>,
    pub gpu: Option<PeakReading>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fleet {
    pub machines: Vec<Machine>,
    pub layout: FleetLayout,
    pub automatic_selection: bool,
    pub peaks: FleetPeaks,
}

impl Fleet {
    /// An empty selection uses the computer doing the work, or self when it is unknown.
    pub fn aggregate(
        local_name: &str,
        local: HostLoad,
        peers: &[Peer],
        layout: FleetLayout,
        selection: &[String],
        working_host: Option<&str>,
    ) -> Self {
        let automatic_selection = selection.is_empty();
        let fallback = working_host
            .filter(|id| peers.iter().any(|peer| peer.id == *id))
            .unwrap_or("self");
        let selected = |id: &str| {
            if automatic_selection {
                id == fallback
            } else {
                selection.iter().any(|name| name == id)
            }
        };
        let mut machines = vec![Machine {
            id: "self".to_owned(),
            name: local_name.to_owned(),
            local: true,
            selected: selected("self"),
            state: MachineState::Reporting(local),
        }];
        for peer in peers {
            if machines.iter().any(|machine| machine.id == peer.id) {
                continue;
            }
            let state = match (peer.connected, peer.last_report) {
                (true, Some(report)) => MachineState::Reporting(report.load),
                (true, None) => MachineState::AwaitingFirstReport,
                (false, last) => MachineState::Disconnected {
                    last_seen: last.map(|r| r.received_at),
                },
            };
            machines.push(Machine {
                id: peer.id.clone(),
                name: peer.name.clone(),
                local: false,
                selected: selected(&peer.id),
                state,
            });
        }
        let count = machines.iter().filter(|machine| machine.selected).count();
        let layout = match layout {
            FleetLayout::Auto if count > 1 => FleetLayout::Rows,
            FleetLayout::Auto => FleetLayout::Rings,
            layout => layout,
        };
        let mut peaks = FleetPeaks::default();
        for machine in machines.iter().filter(|machine| machine.selected) {
            if let MachineState::Reporting(load) = machine.state {
                set_peak(&mut peaks.cpu, &machine.id, load.cpu_percent.value());
                set_peak(
                    &mut peaks.memory,
                    &machine.id,
                    load.memory.value().and_then(|m| m.percent()),
                );
                set_peak(
                    &mut peaks.gpu,
                    &machine.id,
                    load.gpu_percent.value().map(|p| f64::from(p.get())),
                );
            }
        }
        Self {
            machines,
            layout,
            automatic_selection,
            peaks,
        }
    }
}

fn set_peak(peak: &mut Option<PeakReading>, id: &str, candidate: Option<f64>) {
    if let Some(percent) = candidate
        .filter(|p| p.is_finite())
        .map(|p| p.clamp(0.0, 100.0))
    {
        if peak.as_ref().is_none_or(|old| percent > old.percent) {
            *peak = Some(PeakReading {
                machine_id: id.to_owned(),
                percent,
            });
        }
    }
}
