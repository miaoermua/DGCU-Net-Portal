//! Campus network environment detection.
//!
//! Combines a local IPv4 CIDR check with a short TCP reachability probe of the
//! Portal server to classify the current environment as `Campus`,
//! `OutOfNetwork` or `Unknown`. The detector debounces observations and keeps
//! an independent generation so a stale probe from a previous network cannot
//! overwrite the current state.
//!
//! This module deliberately does no HTTP and never mutates the controller. It
//! only answers "where are we" and "did the stable state change"; callers
//! decide what that means for polling and re-dialing.

use std::{net::Ipv4Addr, time::Duration};

/// Network-environment check interval while on campus or while unsure.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// Session collection interval after we are confident we are off campus.
pub const LOW_FREQUENCY_INTERVAL: Duration = Duration::from_secs(60);
/// Per-connection timeout for the Portal reachability probe. Two seconds
/// tolerates the 200-500ms jitter seen right after Wi-Fi association or DHCP
/// renewal; the measured Portal connect is ~0.03s on a healthy link.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Consecutive consistent observations required before switching state.
pub const DEBOUNCE_COUNT: u8 = 3;
/// Verified campus client subnets. The Portal address itself
/// (`172.18.100.65`) lives in a routed server VLAN that client devices are
/// never assigned addresses from, so the client segment measured on a real
/// campus Wi-Fi connection (`10.90.0.0/16`) is what belongs here. Extra
/// segments (wired LAN, other buildings) go into `campus_cidrs` in
/// settings.json as they are confirmed, never guessed.
pub const DEFAULT_CAMPUS_CIDRS: &[&str] = &["10.90.0.0/16"];

/// Stable, debounced environment classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkState {
    /// Confirmed on campus: known subnet match with a reachable Portal.
    Campus,
    /// Confirmed off campus: no known subnet match and Portal unreachable.
    OutOfNetwork,
    /// Evidence is insufficient or conflicting (e.g. in-subnet but Portal
    /// offline). A protective state: it cannot justify polling or re-dialing.
    Unknown,
}

impl NetworkState {
    /// Only a confirmed campus environment may auto-authenticate.
    pub fn allows_auto_redial(self) -> bool {
        matches!(self, Self::Campus)
    }

    /// Whether this is a settled (non-protective) decision.
    pub fn is_settled(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    /// Whether the most recent observation still supports this settled state.
    ///
    /// `Unknown` is deliberately not evidence for anything: while the newest
    /// probe disagrees with (or is missing from) a settled state, auto-redial
    /// must wait instead of acting on stale evidence.
    pub fn supports(self, observed: Option<NetworkState>) -> bool {
        match observed {
            Some(current) => self != NetworkState::Unknown && self == current,
            None => false,
        }
    }
}

/// A single probe result, before debouncing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkObservation {
    pub in_campus_subnet: bool,
    pub portal_reachable: bool,
}

impl NetworkObservation {
    pub fn new(in_campus_subnet: bool, portal_reachable: bool) -> Self {
        Self {
            in_campus_subnet,
            portal_reachable,
        }
    }

    /// Evidence matrix:
    ///
    /// | subnet | Portal reachable | result |
    /// | --- | --- | --- |
    /// | yes | yes | Campus |
    /// | yes | no | Unknown (Portal may be offline, not proof of leaving) |
    /// | no | yes | Unknown (a VPN or an unknown routed path can also reach the Portal; auto-auth needs physical campus evidence) |
    /// | no | no | OutOfNetwork |
    ///
    /// The third row is deliberately conservative: TCP reachability alone does
    /// not prove physical presence on campus, and auto-redial has real
    /// side effects. Treat uncertain evidence as Unknown rather than Campus.
    pub fn state(self) -> NetworkState {
        match (self.in_campus_subnet, self.portal_reachable) {
            (true, true) => NetworkState::Campus,
            (true, false) => NetworkState::Unknown,
            (false, true) => NetworkState::Unknown,
            (false, false) => NetworkState::OutOfNetwork,
        }
    }
}

/// A parsed IPv4 CIDR block. IPv4 only: every address we compare comes from
/// the interface enum, which is already IPv4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Cidr {
    network: u32,
    mask: u32,
}

impl Ipv4Cidr {
    /// Parse `a.b.c.d/prefix`. Rejects prefixes above 32 and malformed input.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let (address, prefix) = value.split_once('/')?;
        let address: Ipv4Addr = address.parse().ok()?;
        let prefix: u8 = prefix.trim().parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Some(Self {
            network: u32::from(address) & mask,
            mask,
        })
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.network
    }
}

/// Parse a configured CIDR list, skipping invalid entries instead of failing
/// the whole environment check.
pub fn parse_cidrs(values: &[String]) -> Vec<Ipv4Cidr> {
    values
        .iter()
        .filter_map(|value| Ipv4Cidr::parse(value))
        .collect()
}

/// Whether the chosen interface address belongs to any configured block.
pub fn in_campus_subnet(cidrs: &[Ipv4Cidr], ip: Option<Ipv4Addr>) -> bool {
    ip.is_some_and(|ip| cidrs.iter().any(|cidr| cidr.contains(ip)))
}

/// Short TCP reachability probe against the Portal host. Uses the existing
/// async runtime; a connection is enough, no HTTP exchange is performed.
pub async fn probe_portal(host: &str, port: u16) -> bool {
    let target = format!("{host}:{port}");
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(target)).await,
        Ok(Ok(_))
    )
}

/// Turns raw observations into a stable [`NetworkState`].
///
/// Three consecutive identical observations are required to switch. `Unknown`
/// resets the streak without changing the stable state, so a brief Portal
/// outage cannot be mistaken for leaving campus. A generation change (new
/// interface or IPv4) drops the stable state to `Unknown` and discards all
/// in-flight evidence.
#[derive(Clone, Debug)]
pub struct CampusNetworkDetector {
    state: NetworkState,
    candidate: Option<NetworkState>,
    streak: u8,
    generation: u64,
    /// Classification of the most recent observation, before debouncing.
    /// `None` until the first observation arrives.
    latest: Option<NetworkState>,
}

impl Default for CampusNetworkDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl CampusNetworkDetector {
    pub fn new() -> Self {
        Self {
            state: NetworkState::Unknown,
            candidate: None,
            streak: 0,
            generation: 0,
            latest: None,
        }
    }

    pub fn state(&self) -> NetworkState {
        self.state
    }

    /// Classification of the newest observation, or `None` before any probe.
    ///
    /// Auto-redial consults this instead of only the stable state: a stale
    /// `Campus` must not authorize redial once fresh evidence is `Unknown`.
    pub fn latest_observation(&self) -> Option<NetworkState> {
        self.latest
    }

    /// Feed one observation tagged with the current network generation.
    pub fn observe(&mut self, observation: NetworkObservation, generation: u64) -> NetworkState {
        if generation != self.generation {
            self.generation = generation;
            self.state = NetworkState::Unknown;
            self.candidate = None;
            self.streak = 0;
            self.latest = None;
        }
        let observed = observation.state();
        self.latest = Some(observed);
        if observed == NetworkState::Unknown {
            self.candidate = None;
            self.streak = 0;
            return self.state;
        }
        if self.candidate == Some(observed) {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.candidate = Some(observed);
            self.streak = 1;
        }
        if self.streak >= DEBOUNCE_COUNT {
            self.state = observed;
            self.candidate = None;
            self.streak = 0;
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_parses_and_matches() {
        let cidr = Ipv4Cidr::parse("172.18.0.0/16").unwrap();
        assert!(cidr.contains("172.18.100.65".parse().unwrap()));
        assert!(cidr.contains("172.18.0.1".parse().unwrap()));
        assert!(!cidr.contains("172.19.0.1".parse().unwrap()));
        assert!(!cidr.contains("10.0.0.1".parse().unwrap()));
    }

    #[test]
    fn cidr_rejects_invalid_input() {
        assert!(Ipv4Cidr::parse("172.18.0.0/33").is_none());
        assert!(Ipv4Cidr::parse("172.18.0.0/-1").is_none());
        assert!(Ipv4Cidr::parse("not-an-ip/16").is_none());
        assert!(Ipv4Cidr::parse("172.18.0.0").is_none());
    }

    #[test]
    fn zero_prefix_matches_everything() {
        let cidr = Ipv4Cidr::parse("0.0.0.0/0").unwrap();
        assert!(cidr.contains("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn parse_cidrs_skips_invalid_entries() {
        let values = vec!["172.18.0.0/16".into(), "bad".into(), "10.0.0.0/8".into()];
        let parsed = parse_cidrs(&values);
        assert_eq!(parsed.len(), 2);
        assert!(in_campus_subnet(&parsed, Some("10.1.2.3".parse().unwrap())));
        assert!(!in_campus_subnet(
            &parsed,
            Some("192.168.1.1".parse().unwrap())
        ));
        assert!(!in_campus_subnet(&parsed, None));
    }

    #[test]
    fn evidence_matrix() {
        assert_eq!(
            NetworkObservation::new(true, true).state(),
            NetworkState::Campus
        );
        assert_eq!(
            NetworkObservation::new(true, false).state(),
            NetworkState::Unknown
        );
        // Reachable from an unknown subnet must not grant campus trust: a VPN
        // or some other routed path could be providing the reachability.
        assert_eq!(
            NetworkObservation::new(false, true).state(),
            NetworkState::Unknown
        );
        assert_eq!(
            NetworkObservation::new(false, false).state(),
            NetworkState::OutOfNetwork
        );
    }

    #[test]
    fn debounce_requires_three_consistent_observations() {
        let mut detector = CampusNetworkDetector::new();
        for _ in 0..3 {
            detector.observe(NetworkObservation::new(true, true), 0);
        }
        assert_eq!(detector.state(), NetworkState::Campus);
        detector.observe(NetworkObservation::new(false, false), 0);
        assert_eq!(detector.state(), NetworkState::Campus);
        detector.observe(NetworkObservation::new(false, false), 0);
        assert_eq!(detector.state(), NetworkState::Campus);
        detector.observe(NetworkObservation::new(false, false), 0);
        assert_eq!(detector.state(), NetworkState::OutOfNetwork);
    }

    #[test]
    fn unknown_does_not_count_towards_leaving_campus() {
        let mut detector = CampusNetworkDetector::new();
        for _ in 0..3 {
            detector.observe(NetworkObservation::new(true, true), 0);
        }
        assert_eq!(detector.state(), NetworkState::Campus);
        for _ in 0..10 {
            detector.observe(NetworkObservation::new(true, false), 0);
        }
        assert_eq!(detector.state(), NetworkState::Campus);
        detector.observe(NetworkObservation::new(false, false), 0);
        assert_eq!(detector.state(), NetworkState::Campus);
    }

    #[test]
    fn generation_change_drops_stale_evidence() {
        let mut detector = CampusNetworkDetector::new();
        for _ in 0..3 {
            detector.observe(NetworkObservation::new(true, true), 1);
        }
        assert_eq!(detector.state(), NetworkState::Campus);
        detector.observe(NetworkObservation::new(false, false), 2);
        assert_eq!(detector.state(), NetworkState::Unknown);
    }

    #[test]
    fn stable_campus_not_supported_by_unknown_evidence() {
        let mut detector = CampusNetworkDetector::new();
        for _ in 0..3 {
            detector.observe(NetworkObservation::new(true, true), 0);
        }
        assert!(detector.state().supports(detector.latest_observation()));
        detector.observe(NetworkObservation::new(true, false), 0);
        assert_eq!(detector.state(), NetworkState::Campus);
        assert_eq!(detector.latest_observation(), Some(NetworkState::Unknown));
        assert!(!detector.state().supports(detector.latest_observation()));
        detector.observe(NetworkObservation::new(true, true), 0);
        assert!(detector.state().supports(detector.latest_observation()));
    }

    #[test]
    fn no_observation_supports_nothing() {
        let detector = CampusNetworkDetector::new();
        assert!(detector.latest_observation().is_none());
        assert!(!NetworkState::Campus.supports(None));
        assert!(!NetworkState::Unknown.supports(None));
        assert!(NetworkState::Campus.supports(Some(NetworkState::Campus)));
    }

    #[test]
    fn private_subnet_conflict_alone_does_not_confirm_campus() {
        let observation = NetworkObservation::new(true, false);
        assert_eq!(observation.state(), NetworkState::Unknown);
    }

    #[test]
    fn redial_only_allowed_on_campus() {
        assert!(NetworkState::Campus.allows_auto_redial());
        assert!(!NetworkState::OutOfNetwork.allows_auto_redial());
        assert!(!NetworkState::Unknown.allows_auto_redial());
        assert!(NetworkState::Campus.is_settled());
        assert!(!NetworkState::Unknown.is_settled());
    }
}
