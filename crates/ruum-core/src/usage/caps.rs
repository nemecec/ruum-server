//! The hard caps of a space's app usage in a month (card I-8; design 21.5; decision 0006-18).
//!
//! There are two caps per meter. At the cap of the previews every preview of the space stops and
//! no new one starts; the live apps go on. At the cap of the space the live apps are `suspended`
//! (reason `over_limit`) too. The previews' cap is never above the space's.
//!
//! **Every cap is off.** The design gives no numbers (the plans are placeholders until the cost
//! agent has real costs, 21.4), and no app may stop because of a guessed limit.

use super::Meter;
use super::store::Totals;
use crate::apps::store::Environment;
use crate::tenants::Plan;

/// The most a space may use of each meter in a month (UTC); `None` is no cap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MeterCaps {
    /// Live and preview instances together.
    pub instance_seconds: Option<i64>,
    pub requests: Option<i64>,
    pub egress_bytes: Option<i64>,
    pub telemetry_bytes: Option<i64>,
    pub build_seconds: Option<i64>,
}

impl MeterCaps {
    pub const OFF: MeterCaps = MeterCaps {
        instance_seconds: None,
        requests: None,
        egress_bytes: None,
        telemetry_bytes: None,
        build_seconds: None,
    };

    fn reached(&self, used: &Totals) -> bool {
        [
            (self.instance_seconds, used.instance_seconds()),
            (self.requests, used.get(Meter::Requests)),
            (self.egress_bytes, used.get(Meter::EgressBytes)),
            (self.telemetry_bytes, used.get(Meter::TelemetryBytes)),
            (self.build_seconds, used.get(Meter::BuildSeconds)),
        ]
        .into_iter()
        .any(|(cap, used)| cap.is_some_and(|c| used >= c))
    }
}

/// The caps of a space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageCaps {
    /// The previews stop here.
    pub previews: MeterCaps,
    /// The live apps are suspended here (and the previews stop, whatever their own cap is).
    pub space: MeterCaps,
}

/// How far the caps stop a space. In the order of severity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapLevel {
    #[default]
    Open,
    PreviewsStopped,
    Suspended,
}

impl CapLevel {
    /// Whether deployments of `env` may not run or serve.
    pub fn stops(self, env: Environment) -> bool {
        match env {
            Environment::Preview => self >= CapLevel::PreviewsStopped,
            Environment::Live => self == CapLevel::Suspended,
        }
    }
}

impl UsageCaps {
    pub const OFF: UsageCaps = UsageCaps {
        previews: MeterCaps::OFF,
        space: MeterCaps::OFF,
    };

    /// The provisional caps of a plan: none, until the person sets numbers (see the module docs).
    pub fn of(plan: Plan) -> Self {
        match plan {
            Plan::Free | Plan::Personal | Plan::Team => Self::OFF,
        }
    }

    /// What the caps say about a month's use. The space's cap stops the previews too, so an app
    /// is never suspended while previews of its space still run.
    pub fn level(&self, used: &Totals) -> CapLevel {
        if self.space.reached(used) {
            CapLevel::Suspended
        } else if self.previews.reached(used) {
            CapLevel::PreviewsStopped
        } else {
            CapLevel::Open
        }
    }
}
