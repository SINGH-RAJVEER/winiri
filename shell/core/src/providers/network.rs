//! Network provider: connectivity (internet, local only, captive portal),
//! whether a wired connection is up, and the Wi-Fi radio, connection and
//! scanned networks.
//!
//! APIs:
//!
//! - Native Wifi (`wlanapi`): `WlanEnumInterfaces`, `WlanQueryInterface` (the
//!   current connection), `WlanGetAvailableNetworkList` (the last scan),
//!   `WlanGetProfileList` and `WlanGetProfile` (saved networks), `WlanScan`,
//!   `WlanConnect` (profile mode), `WlanDisconnect`.
//! - `Windows.Networking.Connectivity.NetworkInformation`: the internet
//!   profile's connectivity level, and the connected profiles' adapter types
//!   (IANA 6 is Ethernet).
//! - `Windows.Devices.Radios`: the Wi-Fi radio's on/off state, and turning it
//!   on or off.
//! - `Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager`:
//!   the Mobile hotspot (sharing the internet connection over Wi-Fi), its
//!   state and network name, and turning it on or off.
//!
//! Wake sources: WLAN notifications (ACM and MSM: connection, disconnection,
//! scan complete/fail, signal quality, radio state, interface arrival and
//! removal, profile changes), `NetworkStatusChanged`, the radio's
//! `StateChanged`, and commands. WLAN events come in bursts (a connection
//! sends several), so they are debounced by a short one-shot timer. A scan is
//! started only by [`NetworkCommand::Scan`] (the panel opening), never on a
//! timer; `scanning` is cleared by the scan's completion or failure, or by a
//! 10 s one-shot timer in case neither arrives. The hotspot has no change
//! event: it is re-read on network status changes (turning it on or off adds
//! or removes a connection), on [`NetworkCommand::Scan`] (the panel opening)
//! and after each command.
//!
//! Idle cost: nothing runs between events. While connected, Windows reports
//! signal quality changes every few seconds at most, and each costs a few
//! local RPCs to the WLAN service.
//!
//! No Wi-Fi adapter (or the WLAN service not running) is not an error: the
//! state has `wifi: None` and still reports connectivity and Ethernet. A
//! network status change retries opening the WLAN service, so an adapter that
//! appears later is picked up.
//!
//! Location consent: since Windows 11 24H2, Native Wifi denies anything that
//! reveals SSIDs (the network list, the connection's attributes, `WlanScan`,
//! MSM notifications) to desktop apps unless "Let desktop apps access your
//! location" is on, and no API lists nearby networks without it. Without it
//! this provider still reports the radio, the connected network (SSID from its
//! WinRT connection profile, signal from the RSSI, which are not gated) and
//! connectivity, and `networks` lists the saved networks instead (profiles are
//! not gated either), so they can still be joined. Scans fail, and signal
//! changes are only picked up on other events.

use std::ffi::c_void;
use std::time::Duration;

use anyhow::Context as _;
use windows::core::GUID;
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Foundation::TypedEventHandler;
use windows::Networking::Connectivity::{
    NetworkAuthenticationType, NetworkConnectivityLevel, NetworkInformation,
    NetworkStatusChangedEventHandler,
};
use windows::Networking::NetworkOperators::{
    NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationStatus,
    TetheringOperationalState,
};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_STATE, ERROR_SUCCESS, HANDLE, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::WiFi::{
    dot11_BSS_type_infrastructure, dot11_radio_state_on, wlan_connection_mode_profile,
    wlan_interface_state_connected, wlan_intf_opcode_current_connection,
    wlan_intf_opcode_radio_state, wlan_intf_opcode_rssi, wlan_notification_acm_connection_complete,
    wlan_notification_acm_disconnected, wlan_notification_acm_interface_arrival,
    wlan_notification_acm_interface_removal, wlan_notification_acm_profile_change,
    wlan_notification_acm_scan_complete, wlan_notification_acm_scan_fail,
    wlan_notification_msm_connected, wlan_notification_msm_disconnected,
    wlan_notification_msm_radio_state_change, wlan_notification_msm_signal_quality_change,
    WlanCloseHandle, WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory,
    WlanGetAvailableNetworkList, WlanGetProfile, WlanGetProfileList, WlanOpenHandle,
    WlanQueryInterface, WlanRegisterNotification, WlanScan, DOT11_SSID, L2_NOTIFICATION_DATA,
    WLAN_API_VERSION_2_0, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_ATTRIBUTES,
    WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST,
    WLAN_NOTIFICATION_SOURCES, WLAN_NOTIFICATION_SOURCE_ACM, WLAN_NOTIFICATION_SOURCE_MSM,
    WLAN_NOTIFICATION_SOURCE_NONE, WLAN_PROFILE_INFO, WLAN_PROFILE_INFO_LIST, WLAN_RADIO_STATE,
};

use super::{Context, Service, Waker};

/// Overall connectivity, from the internet connection profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Connectivity {
    /// No connection.
    #[default]
    None,
    /// Connected to a network without internet access.
    LocalOnly,
    /// Internet access is limited, usually by a captive portal.
    ConstrainedInternet,
    /// Full internet access.
    Internet,
}

/// One Wi-Fi network.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WifiNetwork {
    /// The SSID: UTF-8 when it is valid UTF-8, otherwise each byte as Latin-1.
    pub ssid: String,
    /// Signal quality, 0..=100.
    pub signal: u8,
    /// The network needs a password or other credentials.
    pub secured: bool,
    /// Windows has a profile for it, so [`NetworkCommand::Connect`] works.
    pub known: bool,
    /// The adapter is connected to it.
    pub connected: bool,
}

/// The Wi-Fi adapter's state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WifiState {
    /// The Wi-Fi radio is on.
    pub enabled: bool,
    /// The network the adapter is connected to.
    pub connected: Option<WifiNetwork>,
    /// Networks from the last scan: one entry per SSID (the strongest),
    /// connected first, then known, then by signal. Hidden networks (empty
    /// SSID) are left out.
    pub networks: Vec<WifiNetwork>,
    /// A scan this provider started is running.
    pub scanning: bool,
    /// Windows denied the network names (the list or a scan): since 24H2 it
    /// does unless "Let desktop apps access your location" is on. `networks`
    /// then lists the saved networks rather than the scan: in range or not,
    /// with no signal (0). The panel says so and links to the location
    /// settings.
    pub names_hidden: bool,
}

/// The Mobile hotspot: this PC sharing its internet connection over Wi-Fi.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HotspotState {
    /// The hotspot is on.
    pub enabled: bool,
    /// Turning it on or off is in progress (it takes a few seconds).
    pub busy: bool,
    /// The hotspot's network name, when known.
    pub ssid: Option<String>,
    /// Devices connected to it.
    pub clients: u32,
}

/// The network provider's snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkState {
    /// Overall connectivity.
    pub connectivity: Connectivity,
    /// A wired (Ethernet) connection is up.
    pub ethernet: bool,
    /// The Wi-Fi adapter; `None` when there is none.
    pub wifi: Option<WifiState>,
    /// The Mobile hotspot; `None` when it cannot be used (no internet
    /// connection to share, no capable adapter, or turned off by policy).
    pub hotspot: Option<HotspotState>,
}

/// What the UI can ask of the network provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkCommand {
    /// Scan for networks. The panel sends this when it opens; nothing scans
    /// on a timer.
    Scan,
    /// Connect to a known network (one with a profile). For an unknown one
    /// the UI opens `ms-settings:network-wifi` instead.
    Connect {
        /// The SSID, as in [`WifiNetwork::ssid`].
        ssid: String,
    },
    /// Disconnect from the current Wi-Fi network.
    Disconnect,
    /// Turn the Wi-Fi radio on or off.
    SetWifiEnabled(bool),
    /// Turn the Mobile hotspot on or off.
    SetHotspotEnabled(bool),
}

/// Wake tags.
mod tag {
    /// A WLAN or radio event: re-read Wi-Fi after the debounce.
    pub const WLAN: usize = 1;
    /// A scan completed or failed.
    pub const SCAN_DONE: usize = 2;
    /// `NetworkStatusChanged`.
    pub const STATUS: usize = 3;
    /// The debounce timer for [`WLAN`].
    pub const REFRESH: usize = 4;
    /// A scan neither completed nor failed in time.
    pub const SCAN_TIMEOUT: usize = 5;
}

/// Collapses a burst of WLAN events (a connection sends about five) into one
/// re-read.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// Windows scans finish in about 4 s; this only covers a lost notification.
const SCAN_TIMEOUT: Duration = Duration::from_secs(10);
/// `IANA_IFTYPE_ETHERNET_CSMACD`.
const IANA_ETHERNET: u32 = 6;

/// The network provider (see the module docs).
pub struct Network {
    waker: Waker,
    // Field order is drop order: unsubscribe the radio and close the WLAN
    // handle before anything they might wake is gone.
    radio: Option<WifiRadio>,
    wlan: Option<Wlan>,
    status_token: Option<i64>,
    connectivity: Connectivity,
    ethernet: bool,
    /// The last Wi-Fi read; `None` without an adapter.
    wifi: Option<WifiRead>,
    scanning: bool,
    hotspot: Option<HotspotState>,
    /// SSIDs were denied on the last read (warned once).
    location_denied: bool,
}

impl Service for Network {
    type State = NetworkState;
    type Command = NetworkCommand;
    const NAME: &'static str = "network";

    fn start(cx: &Context<NetworkState>) -> anyhow::Result<Self> {
        let waker = cx.waker();
        let status_token = NetworkInformation::NetworkStatusChanged(
            &NetworkStatusChangedEventHandler::new(move |_| {
                waker.wake(tag::STATUS);
                Ok(())
            }),
        )
        .context("NetworkInformation::NetworkStatusChanged")?;

        let mut this = Network {
            waker,
            radio: WifiRadio::open(waker),
            wlan: Wlan::open(waker),
            status_token: Some(status_token),
            connectivity: Connectivity::None,
            ethernet: false,
            wifi: None,
            scanning: false,
            hotspot: None,
            location_denied: false,
        };
        this.read_status();
        this.read_wifi();
        this.hotspot = read_hotspot();
        cx.publish(this.snapshot());
        Ok(this)
    }

    fn wake(&mut self, tag: usize, cx: &Context<NetworkState>) {
        match tag {
            tag::WLAN => {
                cx.set_timer(tag::REFRESH, DEBOUNCE, false);
                return;
            }
            tag::REFRESH => self.read_wifi(),
            tag::SCAN_DONE => {
                cx.cancel_timer(tag::SCAN_TIMEOUT);
                cx.cancel_timer(tag::REFRESH);
                self.scanning = false;
                self.read_wifi();
            }
            tag::SCAN_TIMEOUT => {
                tracing::debug!("Wi-Fi scan timed out");
                self.scanning = false;
                self.read_wifi();
            }
            tag::STATUS => {
                self.read_status();
                self.hotspot = read_hotspot();
                if self.wlan.is_none() {
                    // An adapter may have arrived (the WLAN service starts
                    // with the first one).
                    self.wlan = Wlan::open(self.waker);
                }
                // Also the only signal refresh when MSM events are denied.
                self.read_wifi();
            }
            _ => return,
        }
        cx.publish(self.snapshot());
    }

    fn command(&mut self, command: NetworkCommand, cx: &Context<NetworkState>) {
        let result = match command {
            NetworkCommand::Scan => self.scan(cx),
            NetworkCommand::Connect { ssid } => self.connect(&ssid),
            NetworkCommand::Disconnect => self.disconnect(),
            NetworkCommand::SetWifiEnabled(on) => self.set_enabled(on),
            NetworkCommand::SetHotspotEnabled(on) => self.set_hotspot(on, cx),
        };
        if let Err(e) = result {
            tracing::warn!("network command failed: {e:#}");
        }
        // The panel opening (Scan) also refreshes the hotspot, which has no
        // change event of its own.
        self.hotspot = read_hotspot();
        cx.publish(self.snapshot());
    }
}

impl Network {
    fn snapshot(&self) -> NetworkState {
        let wifi = self.wifi.as_ref().map(|read| {
            // The radio API knows about hardware switches and airplane mode;
            // WLAN's own radio state is the fallback.
            let enabled = self
                .radio
                .as_ref()
                .and_then(WifiRadio::is_on)
                .or(read.radio_on)
                .unwrap_or(read.connection.is_some());
            build_wifi(
                enabled,
                read.connection.as_ref(),
                &read.networks,
                self.scanning,
                self.location_denied,
            )
        });
        NetworkState {
            connectivity: self.connectivity,
            ethernet: self.ethernet,
            wifi,
            hotspot: self.hotspot.clone(),
        }
    }

    /// Re-read connectivity and Ethernet.
    fn read_status(&mut self) {
        self.connectivity = read_connectivity();
        self.ethernet = read_ethernet();
    }

    /// Re-read the Wi-Fi interface, connection and network list.
    fn read_wifi(&mut self) {
        let Some(wlan) = &self.wlan else {
            self.wifi = None;
            return;
        };
        let Some((iface, iface_connected)) = wlan.interface() else {
            self.wifi = None;
            self.scanning = false;
            return;
        };
        // Since Windows 11 24H2, SSIDs (the network list, the connection's
        // attributes) need the user's location consent for desktop apps.
        let mut denied = false;
        let mut networks = wlan.networks(&iface).unwrap_or_else(|e| {
            denied |= is_access_denied(&e);
            tracing::debug!("{e:#}");
            Vec::new()
        });
        if denied {
            // Saved networks are not gated: list them so they can be joined.
            networks = wlan.saved_networks(&iface).unwrap_or_else(|e| {
                tracing::debug!("{e:#}");
                Vec::new()
            });
        }
        let connection = match wlan.connection(&iface) {
            Ok(connection) => connection,
            Err(error) => {
                denied |= error == ERROR_ACCESS_DENIED;
                tracing::debug!("current connection: {error:?}");
                // WinRT still names the connected network.
                iface_connected
                    .then(|| connection_from_profile(&iface, wlan.rssi(&iface)))
                    .flatten()
            }
        };
        if denied && !self.location_denied {
            tracing::warn!(
                "Wi-Fi network names denied: turn on location access for desktop apps \
                 (Settings > Privacy & security > Location) to list networks"
            );
        }
        self.location_denied = denied;
        self.wifi = Some(WifiRead {
            radio_on: wlan.radio_on(&iface),
            connection,
            networks,
            iface,
        });
    }

    fn scan(&mut self, cx: &Context<NetworkState>) -> anyhow::Result<()> {
        let (wlan, iface) = self.interface()?;
        if let Err(e) = wlan.scan(&iface) {
            if is_access_denied(&e) {
                self.location_denied = true;
            }
            return Err(e);
        }
        self.scanning = true;
        cx.set_timer(tag::SCAN_TIMEOUT, SCAN_TIMEOUT, false);
        Ok(())
    }

    fn connect(&self, ssid: &str) -> anyhow::Result<()> {
        let (wlan, iface) = self.interface()?;
        let networks = self.wifi.as_ref().map_or(&[][..], |r| &r.networks);
        let network = networks
            .iter()
            .find(|n| !n.profile.is_empty() && decode_ssid(&n.ssid) == ssid)
            .with_context(|| format!("no known network {ssid:?} in the last scan"))?;
        wlan.connect(&iface, &network.profile, &network.ssid)
    }

    fn disconnect(&self) -> anyhow::Result<()> {
        let (wlan, iface) = self.interface()?;
        wlan.disconnect(&iface)
    }

    fn set_enabled(&self, on: bool) -> anyhow::Result<()> {
        self.radio
            .as_ref()
            .context("no Wi-Fi radio (or radio access denied)")?
            .set(on)
    }

    /// Turns the hotspot on or off. Blocks for the few seconds Windows takes;
    /// the panel shows it as busy meanwhile.
    fn set_hotspot(&mut self, on: bool, cx: &Context<NetworkState>) -> anyhow::Result<()> {
        let manager = tethering_manager()?.context("no internet connection to share")?;
        if let Some(hotspot) = &mut self.hotspot {
            hotspot.busy = true;
            cx.publish(self.snapshot());
        }
        let op = if on {
            manager.StartTetheringAsync()
        } else {
            manager.StopTetheringAsync()
        };
        let result = op
            .and_then(|op| op.get())
            .context("NetworkOperatorTetheringManager start/stop")?;
        let status = result.Status().context("tethering result")?;
        if status != TetheringOperationStatus::Success {
            let message = result.AdditionalErrorMessage().unwrap_or_default();
            anyhow::bail!(
                "turning the hotspot {}: {status:?} {message}",
                if on { "on" } else { "off" }
            );
        }
        Ok(())
    }

    fn interface(&self) -> anyhow::Result<(&Wlan, GUID)> {
        let wlan = self.wlan.as_ref().context("no WLAN service")?;
        let iface = self.wifi.as_ref().context("no Wi-Fi adapter")?.iface;
        Ok((wlan, iface))
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(token) = self.status_token.take() {
            let _ = NetworkInformation::RemoveNetworkStatusChanged(token);
        }
    }
}

// ---------------------------------------------------------------------------
// Pure logic.

/// A network from `WlanGetAvailableNetworkList`, as plain data.
#[derive(Debug, Clone, PartialEq, Default)]
struct RawNetwork {
    /// The SSID's bytes (at most 32).
    ssid: Vec<u8>,
    /// The profile name, without a NUL; empty when there is no profile.
    profile: Vec<u16>,
    /// 0..=100.
    signal: u32,
    secured: bool,
    connected: bool,
}

/// The current connection, from `WlanQueryInterface`, as plain data.
#[derive(Debug, Clone, PartialEq, Default)]
struct RawConnection {
    ssid: Vec<u8>,
    signal: u32,
    secured: bool,
}

/// One Wi-Fi read.
struct WifiRead {
    iface: GUID,
    /// WLAN's view of the radio (software and hardware switch both on).
    radio_on: Option<bool>,
    connection: Option<RawConnection>,
    networks: Vec<RawNetwork>,
}

/// What the panel needs from a saved profile's XML.
#[derive(Debug, Clone, PartialEq)]
struct SavedProfile {
    ssid: Vec<u8>,
    secured: bool,
}

/// The trimmed text of the first `<tag>…</tag>` in `xml`.
fn xml_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(xml[start..end].trim())
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || hex.len() > 64 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The SSID (from `SSIDConfig/SSID`: `hex`, else `name`) and whether it is
/// secured (anything but open authentication without encryption). `None` for
/// a profile that is not for an infrastructure (ESS) network, or has no SSID.
fn parse_profile(xml: &str) -> Option<SavedProfile> {
    if xml_text(xml, "connectionType").is_some_and(|t| t != "ESS") {
        return None;
    }
    let ssid_xml = xml_text(xml, "SSID")?;
    let ssid = xml_text(ssid_xml, "hex")
        .and_then(decode_hex)
        .or_else(|| xml_text(ssid_xml, "name").map(|n| unescape_xml(n).into_bytes()))?;
    if ssid.is_empty() {
        return None;
    }
    let open = xml_text(xml, "authentication") == Some("open")
        && xml_text(xml, "encryption") == Some("none");
    Some(SavedProfile {
        ssid,
        secured: !open,
    })
}

/// The five predefined XML entities (a `name` with `&` is stored escaped).
fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The SSID bytes of a `DOT11_SSID` (the length clamped to the buffer).
fn ssid_bytes(ssid: &DOT11_SSID) -> &[u8] {
    let len = (ssid.uSSIDLength as usize).min(ssid.ucSSID.len());
    &ssid.ucSSID[..len]
}

/// An SSID for display. SSIDs are bytes: UTF-8 when valid, otherwise Latin-1,
/// which keeps distinct SSIDs distinct (a lossy UTF-8 decode would not).
/// Trailing NULs (padding some access points send) are dropped.
fn decode_ssid(bytes: &[u8]) -> String {
    let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let bytes = &bytes[..end];
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

/// A hidden network broadcasts an empty (or all-NUL) SSID.
fn is_hidden(ssid: &[u8]) -> bool {
    ssid.iter().all(|&b| b == 0)
}

fn signal(quality: u32) -> u8 {
    quality.min(100) as u8
}

/// The scan list for the UI: hidden networks dropped, one entry per SSID
/// (the strongest, known if any entry has a profile, connected if any is),
/// sorted connected, known, signal, then SSID.
fn dedup_networks(raw: &[RawNetwork]) -> Vec<WifiNetwork> {
    let mut out: Vec<WifiNetwork> = Vec::new();
    for n in raw.iter().filter(|n| !is_hidden(&n.ssid)) {
        let entry = WifiNetwork {
            ssid: decode_ssid(&n.ssid),
            signal: signal(n.signal),
            secured: n.secured,
            known: !n.profile.is_empty(),
            connected: n.connected,
        };
        match out.iter_mut().find(|o| o.ssid == entry.ssid) {
            Some(o) => {
                if entry.signal > o.signal {
                    o.signal = entry.signal;
                    o.secured = entry.secured;
                }
                o.known |= entry.known;
                o.connected |= entry.connected;
            }
            None => out.push(entry),
        }
    }
    sort_networks(&mut out);
    out
}

fn sort_networks(networks: &mut [WifiNetwork]) {
    networks.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(b.known.cmp(&a.known))
            .then(b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
}

/// The Wi-Fi snapshot from one read. The current connection is the truth for
/// what is connected: it is fresher than the scan list, so its entry in the
/// list takes the connection's signal, and is added if the list lacks it.
fn build_wifi(
    enabled: bool,
    connection: Option<&RawConnection>,
    raw: &[RawNetwork],
    scanning: bool,
    names_hidden: bool,
) -> WifiState {
    let mut networks = dedup_networks(raw);
    let connected = connection
        .filter(|c| !is_hidden(&c.ssid))
        .map(|c| WifiNetwork {
            ssid: decode_ssid(&c.ssid),
            signal: signal(c.signal),
            secured: c.secured,
            // A connection is made through a profile.
            known: true,
            connected: true,
        });
    for n in &mut networks {
        n.connected = connected.as_ref().is_some_and(|c| c.ssid == n.ssid);
    }
    if let Some(c) = &connected {
        match networks.iter_mut().find(|n| n.ssid == c.ssid) {
            Some(n) => *n = c.clone(),
            None => networks.push(c.clone()),
        }
    }
    sort_networks(&mut networks);
    WifiState {
        enabled,
        connected,
        networks,
        scanning,
        names_hidden,
    }
}

/// `NetworkConnectivityLevel` → [`Connectivity`].
fn connectivity_from_level(level: NetworkConnectivityLevel) -> Connectivity {
    match level {
        NetworkConnectivityLevel::LocalAccess => Connectivity::LocalOnly,
        NetworkConnectivityLevel::ConstrainedInternetAccess => Connectivity::ConstrainedInternet,
        NetworkConnectivityLevel::InternetAccess => Connectivity::Internet,
        _ => Connectivity::None,
    }
}

/// Whether any profile (adapter IANA type, connectivity) is a connected
/// Ethernet adapter.
fn ethernet_up(profiles: &[(u32, Connectivity)]) -> bool {
    profiles
        .iter()
        .any(|&(iana, c)| iana == IANA_ETHERNET && c != Connectivity::None)
}

/// RSSI (dBm) -> signal quality, Windows' mapping: -100 dBm or less is 0,
/// -50 dBm or more is 100, linear between.
fn quality_from_rssi(rssi: i32) -> u32 {
    (2 * (rssi.clamp(-100, -50) + 100)) as u32
}

/// Whether joining needs credentials (open and OWE networks do not).
fn is_secured(auth: NetworkAuthenticationType) -> bool {
    !matches!(
        auth,
        NetworkAuthenticationType::None
            | NetworkAuthenticationType::Unknown
            | NetworkAuthenticationType::Open80211
            | NetworkAuthenticationType::Owe
    )
}

/// The wake tag for a WLAN notification, or `None` to ignore it.
fn wake_tag(source: WLAN_NOTIFICATION_SOURCES, code: u32) -> Option<usize> {
    let code = code as i32;
    if source == WLAN_NOTIFICATION_SOURCE_ACM {
        if code == wlan_notification_acm_scan_complete.0
            || code == wlan_notification_acm_scan_fail.0
        {
            return Some(tag::SCAN_DONE);
        }
        let wanted = [
            wlan_notification_acm_connection_complete,
            wlan_notification_acm_disconnected,
            wlan_notification_acm_interface_arrival,
            wlan_notification_acm_interface_removal,
            wlan_notification_acm_profile_change,
        ];
        return wanted.iter().any(|w| w.0 == code).then_some(tag::WLAN);
    }
    if source == WLAN_NOTIFICATION_SOURCE_MSM {
        let wanted = [
            wlan_notification_msm_connected,
            wlan_notification_msm_disconnected,
            wlan_notification_msm_signal_quality_change,
            wlan_notification_msm_radio_state_change,
        ];
        return wanted.iter().any(|w| w.0 == code).then_some(tag::WLAN);
    }
    None
}

fn is_access_denied(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<windows::core::Error>()
            .is_some_and(|w| w.code() == ERROR_ACCESS_DENIED.to_hresult())
    })
}

// ---------------------------------------------------------------------------
// WinRT: connectivity and the radio.

fn read_connectivity() -> Connectivity {
    // No internet profile is an error from WinRT, and means no connection.
    NetworkInformation::GetInternetConnectionProfile()
        .and_then(|p| p.GetNetworkConnectivityLevel())
        .map_or(Connectivity::None, connectivity_from_level)
}

fn read_ethernet() -> bool {
    let profiles = match NetworkInformation::GetConnectionProfiles() {
        Ok(profiles) => profiles,
        Err(e) => {
            tracing::debug!("GetConnectionProfiles: {e}");
            return false;
        }
    };
    let profiles: Vec<(u32, Connectivity)> = profiles
        .into_iter()
        .filter_map(|p| {
            // Some profiles (VPNs, say) have no adapter.
            let iana = p
                .NetworkAdapter()
                .and_then(|a| a.IanaInterfaceType())
                .ok()?;
            let level = p.GetNetworkConnectivityLevel().ok()?;
            Some((iana, connectivity_from_level(level)))
        })
        .collect();
    ethernet_up(&profiles)
}

/// The connected network from its WinRT connection profile, for when WLAN
/// denies the connection's attributes (no location access): the SSID from
/// `GetConnectedSsid`, the signal from the RSSI (or the signal bars), security
/// from the authentication type. Prefers the profile on `iface`.
fn connection_from_profile(iface: &GUID, rssi: Option<i32>) -> Option<RawConnection> {
    let profiles = NetworkInformation::GetConnectionProfiles().ok()?;
    let mut other = None;
    for p in profiles {
        if !p.IsWlanConnectionProfile().unwrap_or(false)
            || p.GetNetworkConnectivityLevel()
                .map_or(true, |l| l == NetworkConnectivityLevel::None)
        {
            continue;
        }
        let Ok(ssid) = p
            .WlanConnectionProfileDetails()
            .and_then(|d| d.GetConnectedSsid())
        else {
            continue;
        };
        if ssid.is_empty() {
            continue;
        }
        let bars = p.GetSignalBars().and_then(|b| b.Value()).ok();
        let auth = p
            .NetworkSecuritySettings()
            .and_then(|s| s.NetworkAuthenticationType())
            .ok();
        let connection = RawConnection {
            ssid: ssid.to_string().into_bytes(),
            signal: rssi.map_or(bars.map_or(0, |b| u32::from(b) * 20), quality_from_rssi),
            secured: auth.is_none_or(is_secured),
        };
        let on_iface = p
            .NetworkAdapter()
            .and_then(|a| a.NetworkAdapterId())
            .is_ok_and(|id| id == *iface);
        if on_iface {
            return Some(connection);
        }
        other.get_or_insert(connection);
    }
    other
}

/// The tethering manager for the internet connection; `None` when there is no
/// internet connection, or Windows cannot share it (no capable adapter,
/// policy, SKU).
fn tethering_manager() -> anyhow::Result<Option<NetworkOperatorTetheringManager>> {
    let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() else {
        return Ok(None);
    };
    let capability =
        NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile)
            .context("GetTetheringCapabilityFromConnectionProfile")?;
    if capability != TetheringCapability::Enabled {
        tracing::debug!("Mobile hotspot unavailable: {capability:?}");
        return Ok(None);
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile)
        .map(Some)
        .context("NetworkOperatorTetheringManager::CreateFromConnectionProfile")
}

/// The hotspot's state; `None` when it cannot be used.
fn read_hotspot() -> Option<HotspotState> {
    let manager = tethering_manager()
        .inspect_err(|e| tracing::debug!("{e:#}"))
        .ok()??;
    let state = manager.TetheringOperationalState().ok()?;
    let ssid = manager
        .GetCurrentAccessPointConfiguration()
        .and_then(|c| c.Ssid())
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    Some(HotspotState {
        enabled: state == TetheringOperationalState::On,
        busy: state == TetheringOperationalState::InTransition,
        ssid,
        clients: manager.ClientCount().unwrap_or(0),
    })
}

/// The Wi-Fi radio, subscribed to its state changes.
struct WifiRadio {
    radio: Radio,
    token: i64,
}

impl WifiRadio {
    /// The first Wi-Fi radio, or `None` (no radio, or access denied; the
    /// WLAN radio state is then the fallback and the radio cannot be set).
    fn open(waker: Waker) -> Option<Self> {
        match Self::try_open(waker) {
            Ok(radio) => radio,
            Err(e) => {
                tracing::warn!("Wi-Fi radio unavailable: {e:#}");
                None
            }
        }
    }

    fn try_open(waker: Waker) -> anyhow::Result<Option<Self>> {
        // Blocking on these is fine: this is the provider's own thread, and
        // they answer in milliseconds.
        let access = Radio::RequestAccessAsync()
            .and_then(|op| op.get())
            .context("Radio::RequestAccessAsync")?;
        if access != RadioAccessStatus::Allowed {
            anyhow::bail!("radio access {access:?}");
        }
        let radios = Radio::GetRadiosAsync()
            .and_then(|op| op.get())
            .context("Radio::GetRadiosAsync")?;
        let Some(radio) = radios
            .into_iter()
            .find(|r| r.Kind().is_ok_and(|k| k == RadioKind::WiFi))
        else {
            return Ok(None);
        };
        let token = radio
            .StateChanged(&TypedEventHandler::new(move |_, _| {
                waker.wake(tag::WLAN);
                Ok(())
            }))
            .context("Radio::StateChanged")?;
        Ok(Some(Self { radio, token }))
    }

    fn is_on(&self) -> Option<bool> {
        self.radio.State().ok().map(|s| s == RadioState::On)
    }

    fn set(&self, on: bool) -> anyhow::Result<()> {
        let state = if on { RadioState::On } else { RadioState::Off };
        // Blocks for well under a second; `StateChanged` reports the result.
        let access = self
            .radio
            .SetStateAsync(state)
            .and_then(|op| op.get())
            .context("Radio::SetStateAsync")?;
        if access != RadioAccessStatus::Allowed {
            anyhow::bail!("setting the Wi-Fi radio: {access:?}");
        }
        Ok(())
    }
}

impl Drop for WifiRadio {
    fn drop(&mut self) {
        let _ = self.radio.RemoveStateChanged(self.token);
    }
}

// ---------------------------------------------------------------------------
// Native Wifi.

/// A WLAN client handle registered for notifications.
struct Wlan {
    handle: HANDLE,
    /// The callback's context; freed after the handle is closed, which waits
    /// for a running callback.
    waker: *mut Waker,
}

/// Memory `wlanapi` allocated, freed on drop.
struct WlanMemory(*mut c_void);

impl Drop for WlanMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WlanFreeMemory(self.0) };
        }
    }
}

fn win32(code: u32, what: &'static str) -> anyhow::Result<()> {
    WIN32_ERROR(code).ok().context(what)
}

/// Runs on a WLAN service thread: only wake the worker.
unsafe extern "system" fn on_wlan_notification(
    data: *mut L2_NOTIFICATION_DATA,
    context: *mut c_void,
) {
    if data.is_null() || context.is_null() {
        return;
    }
    let (data, waker) = unsafe { (&*data, &*(context as *const Waker)) };
    if let Some(tag) = wake_tag(data.NotificationSource, data.NotificationCode) {
        waker.wake(tag);
    }
}

impl Wlan {
    /// `None` when the WLAN service is not running (no Wi-Fi adapter).
    fn open(waker: Waker) -> Option<Self> {
        match Self::try_open(waker) {
            Ok(wlan) => Some(wlan),
            Err(e) => {
                tracing::debug!("no WLAN service: {e:#}");
                None
            }
        }
    }

    fn try_open(waker: Waker) -> anyhow::Result<Self> {
        let mut version = 0;
        let mut handle = HANDLE::default();
        win32(
            unsafe { WlanOpenHandle(WLAN_API_VERSION_2_0, None, &mut version, &mut handle) },
            "WlanOpenHandle",
        )?;
        let wlan = Self {
            handle,
            waker: Box::into_raw(Box::new(waker)),
        };
        let register = |sources| unsafe {
            WlanRegisterNotification(
                wlan.handle,
                sources,
                true,
                Some(on_wlan_notification),
                Some(wlan.waker as *const c_void),
                None,
                None,
            )
        };
        let mut code = register(WLAN_NOTIFICATION_SOURCE_ACM | WLAN_NOTIFICATION_SOURCE_MSM);
        if WIN32_ERROR(code) == ERROR_ACCESS_DENIED {
            // MSM notifications carry SSIDs, so they need location access.
            // ACM still reports connections, disconnections and scans; the
            // radio API reports the radio. Signal changes go unseen.
            tracing::debug!("MSM notifications denied (no location access); ACM only");
            code = register(WLAN_NOTIFICATION_SOURCE_ACM);
        }
        win32(code, "WlanRegisterNotification")?;
        Ok(wlan)
    }

    /// The interface to show (the connected one, else the first), and
    /// whether it is connected.
    fn interface(&self) -> Option<(GUID, bool)> {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let code = unsafe { WlanEnumInterfaces(self.handle, None, &mut list) };
        let _memory = WlanMemory(list.cast());
        if let Err(e) = win32(code, "WlanEnumInterfaces") {
            tracing::debug!("{e:#}");
            return None;
        }
        let interfaces = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!((*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(),
                (*list).dwNumberOfItems as usize,
            )
        };
        interfaces
            .iter()
            .find(|i| i.isState == wlan_interface_state_connected)
            .or(interfaces.first())
            .map(|i| (i.InterfaceGuid, i.isState == wlan_interface_state_connected))
    }

    /// The current connection; `None` when not connected. Denied without
    /// location access.
    fn connection(&self, iface: &GUID) -> Result<Option<RawConnection>, WIN32_ERROR> {
        let mut size = 0;
        let mut data: *mut c_void = std::ptr::null_mut();
        let code = unsafe {
            WlanQueryInterface(
                self.handle,
                iface,
                wlan_intf_opcode_current_connection,
                None,
                &mut size,
                &mut data,
                None,
            )
        };
        let _memory = WlanMemory(data);
        match WIN32_ERROR(code) {
            ERROR_SUCCESS if !data.is_null() => {}
            // Not connected.
            ERROR_SUCCESS | ERROR_INVALID_STATE => return Ok(None),
            error => return Err(error),
        }
        let attrs = unsafe { &*(data as *const WLAN_CONNECTION_ATTRIBUTES) };
        if attrs.isState != wlan_interface_state_connected {
            return Ok(None);
        }
        let assoc = &attrs.wlanAssociationAttributes;
        Ok(Some(RawConnection {
            ssid: ssid_bytes(&assoc.dot11Ssid).to_vec(),
            signal: assoc.wlanSignalQuality,
            secured: attrs.wlanSecurityAttributes.bSecurityEnabled.as_bool(),
        }))
    }

    /// The connection's RSSI in dBm. Not gated by location access.
    fn rssi(&self, iface: &GUID) -> Option<i32> {
        let mut size = 0;
        let mut data: *mut c_void = std::ptr::null_mut();
        let code = unsafe {
            WlanQueryInterface(
                self.handle,
                iface,
                wlan_intf_opcode_rssi,
                None,
                &mut size,
                &mut data,
                None,
            )
        };
        let _memory = WlanMemory(data);
        (code == 0 && !data.is_null() && size as usize >= size_of::<i32>())
            .then(|| unsafe { *(data as *const i32) })
    }

    /// The networks from the last scan.
    fn networks(&self, iface: &GUID) -> anyhow::Result<Vec<RawNetwork>> {
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        let code = unsafe { WlanGetAvailableNetworkList(self.handle, iface, 0, None, &mut list) };
        let _memory = WlanMemory(list.cast());
        win32(code, "WlanGetAvailableNetworkList")?;
        let networks = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!((*list).Network).cast::<WLAN_AVAILABLE_NETWORK>(),
                (*list).dwNumberOfItems as usize,
            )
        };
        Ok(networks
            .iter()
            .filter(|n| n.dot11BssType == dot11_BSS_type_infrastructure)
            .map(|n| {
                let profile = if n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0 {
                    let len = n.strProfileName.iter().position(|&c| c == 0).unwrap_or(0);
                    n.strProfileName[..len].to_vec()
                } else {
                    Vec::new()
                };
                RawNetwork {
                    ssid: ssid_bytes(&n.dot11Ssid).to_vec(),
                    profile,
                    signal: n.wlanSignalQuality,
                    secured: n.bSecurityEnabled.as_bool(),
                    connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
                }
            })
            .collect())
    }

    /// WLAN's radio state: on when every PHY's software and hardware switch
    /// is on.
    fn radio_on(&self, iface: &GUID) -> Option<bool> {
        let mut size = 0;
        let mut data: *mut c_void = std::ptr::null_mut();
        let code = unsafe {
            WlanQueryInterface(
                self.handle,
                iface,
                wlan_intf_opcode_radio_state,
                None,
                &mut size,
                &mut data,
                None,
            )
        };
        let _memory = WlanMemory(data);
        if code != 0 || data.is_null() {
            return None;
        }
        let state = unsafe { &*(data as *const WLAN_RADIO_STATE) };
        let count = (state.dwNumberOfPhys as usize).min(state.PhyRadioState.len());
        let phys = &state.PhyRadioState[..count];
        (!phys.is_empty()).then(|| {
            phys.iter().all(|p| {
                p.dot11SoftwareRadioState == dot11_radio_state_on
                    && p.dot11HardwareRadioState == dot11_radio_state_on
            })
        })
    }

    /// The saved networks (profiles) on `iface`, as networks with no signal.
    /// Not gated by location access. Profiles that are not for an
    /// infrastructure network are left out.
    fn saved_networks(&self, iface: &GUID) -> anyhow::Result<Vec<RawNetwork>> {
        let mut list: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
        let code = unsafe { WlanGetProfileList(self.handle, iface, None, &mut list) };
        let _memory = WlanMemory(list.cast());
        win32(code, "WlanGetProfileList")?;
        let profiles = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!((*list).ProfileInfo).cast::<WLAN_PROFILE_INFO>(),
                (*list).dwNumberOfItems as usize,
            )
        };
        Ok(profiles
            .iter()
            .filter_map(|p| {
                let len = p.strProfileName.iter().position(|&c| c == 0).unwrap_or(0);
                let name = &p.strProfileName[..len];
                if name.is_empty() {
                    return None;
                }
                let saved = match self.profile_xml(iface, name) {
                    Ok(xml) => parse_profile(&xml)?,
                    Err(e) => {
                        // The name is usually the SSID; assume it is secured.
                        tracing::debug!("{e:#}");
                        SavedProfile {
                            ssid: String::from_utf16_lossy(name).into_bytes(),
                            secured: true,
                        }
                    }
                };
                Some(RawNetwork {
                    ssid: saved.ssid,
                    profile: name.to_vec(),
                    signal: 0,
                    secured: saved.secured,
                    connected: false,
                })
            })
            .collect())
    }

    /// A profile's XML (without its key: no `WLAN_PROFILE_GET_PLAINTEXT_KEY`).
    fn profile_xml(&self, iface: &GUID, name: &[u16]) -> anyhow::Result<String> {
        let name: Vec<u16> = name.iter().copied().chain([0]).collect();
        let mut xml = windows::core::PWSTR::null();
        let code = unsafe {
            WlanGetProfile(
                self.handle,
                iface,
                windows::core::PCWSTR(name.as_ptr()),
                None,
                &mut xml,
                None,
                None,
            )
        };
        let _memory = WlanMemory(xml.0.cast());
        win32(code, "WlanGetProfile")?;
        Ok(unsafe { xml.to_string() }.unwrap_or_default())
    }

    fn scan(&self, iface: &GUID) -> anyhow::Result<()> {
        win32(
            unsafe { WlanScan(self.handle, iface, None, None, None) },
            "WlanScan",
        )
    }

    fn connect(&self, iface: &GUID, profile: &[u16], ssid: &[u8]) -> anyhow::Result<()> {
        let profile: Vec<u16> = profile.iter().copied().chain([0]).collect();
        let mut dot11 = DOT11_SSID::default();
        let len = ssid.len().min(dot11.ucSSID.len());
        dot11.ucSSID[..len].copy_from_slice(&ssid[..len]);
        dot11.uSSIDLength = len as u32;
        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: windows::core::PCWSTR(profile.as_ptr()),
            // A profile can list several SSIDs; ask for this one.
            pDot11Ssid: &mut dot11,
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: 0,
        };
        win32(
            unsafe { WlanConnect(self.handle, iface, &params, None) },
            "WlanConnect",
        )
    }

    fn disconnect(&self, iface: &GUID) -> anyhow::Result<()> {
        win32(
            unsafe { WlanDisconnect(self.handle, iface, None) },
            "WlanDisconnect",
        )
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            let _ = WlanRegisterNotification(
                self.handle,
                WLAN_NOTIFICATION_SOURCE_NONE,
                true,
                None,
                None,
                None,
                None,
            );
            // Waits for a callback in progress, so the context can go after.
            let _ = WlanCloseHandle(self.handle, None);
            drop(Box::from_raw(self.waker));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(ssid: &str, signal: u32, known: bool) -> RawNetwork {
        RawNetwork {
            ssid: ssid.as_bytes().to_vec(),
            profile: if known {
                ssid.encode_utf16().collect()
            } else {
                Vec::new()
            },
            signal,
            secured: true,
            connected: false,
        }
    }

    fn ssids(networks: &[WifiNetwork]) -> Vec<&str> {
        networks.iter().map(|n| n.ssid.as_str()).collect()
    }

    #[test]
    fn ssid_decoding() {
        let mut d = DOT11_SSID::default();
        d.ucSSID[..4].copy_from_slice(b"home");
        d.uSSIDLength = 4;
        assert_eq!(decode_ssid(ssid_bytes(&d)), "home");

        // A bad length is clamped to the buffer.
        d.uSSIDLength = 99;
        assert_eq!(ssid_bytes(&d).len(), 32);
        // ... and the NUL padding dropped.
        assert_eq!(decode_ssid(ssid_bytes(&d)), "home");

        // UTF-8.
        assert_eq!(decode_ssid("café ☕".as_bytes()), "café ☕");
        // Not UTF-8: Latin-1, so distinct byte strings stay distinct.
        assert_eq!(decode_ssid(&[b'c', b'a', b'f', 0xE9]), "café");
        assert_ne!(decode_ssid(&[0xFF, 0xFE]), decode_ssid(&[0xFE, 0xFF]));

        assert!(is_hidden(&[]));
        assert!(is_hidden(&[0, 0, 0]));
        assert!(!is_hidden(b"x"));
    }

    #[test]
    fn dedup_and_sort() {
        let mut list = vec![
            raw("weak", 20, false),
            raw("strong", 90, false),
            raw("home", 40, true),
            // The same SSID again, stronger and without a profile: one entry,
            // the stronger signal, still known.
            raw("home", 70, false),
            raw("", 99, false),
            RawNetwork {
                ssid: vec![0; 8],
                ..raw("", 99, false)
            },
            raw("cafe", 50, false),
        ];
        list[6].secured = false;
        list[6].connected = true;
        let out = dedup_networks(&list);
        assert_eq!(ssids(&out), ["cafe", "home", "strong", "weak"]);
        assert!(out[0].connected && !out[0].secured);
        assert_eq!((out[1].signal, out[1].known), (70, true));
        assert!(!out[2].known);
        // Signal is clamped to 100.
        assert_eq!(dedup_networks(&[raw("x", 250, false)])[0].signal, 100);
    }

    #[test]
    fn snapshot_from_plain_data() {
        let list = vec![
            raw("open", 95, false),
            raw("home", 60, true),
            raw("office", 80, true),
        ];
        let conn = RawConnection {
            ssid: b"home".to_vec(),
            signal: 66,
            secured: true,
        };
        let wifi = build_wifi(true, Some(&conn), &list, true, false);
        let expected = WifiNetwork {
            ssid: "home".into(),
            signal: 66,
            secured: true,
            known: true,
            connected: true,
        };
        assert_eq!(wifi.connected.as_ref(), Some(&expected));
        assert_eq!(ssids(&wifi.networks), ["home", "office", "open"]);
        assert_eq!(wifi.networks[0], expected);
        assert!(wifi.enabled && wifi.scanning && !wifi.names_hidden);
        assert_eq!(wifi.networks.iter().filter(|n| n.connected).count(), 1);

        // Connected to a network the list does not have yet: added first.
        let conn = RawConnection {
            ssid: b"new".to_vec(),
            signal: 30,
            secured: false,
        };
        let wifi = build_wifi(true, Some(&conn), &list, false, false);
        assert_eq!(ssids(&wifi.networks), ["new", "office", "home", "open"]);

        // A stale CONNECTED flag in the list loses to the connection query.
        let mut stale = list.clone();
        stale[2].connected = true;
        let wifi = build_wifi(true, None, &stale, false, false);
        assert_eq!(wifi.connected, None);
        assert!(wifi.networks.iter().all(|n| !n.connected));

        // Radio off, nothing scanned.
        assert_eq!(
            build_wifi(false, None, &[], false, false),
            WifiState::default()
        );

        // Names denied (no location consent): the connection, named through
        // WinRT, is still there; the list is empty and says why.
        let wifi = build_wifi(true, Some(&conn), &[], false, true);
        assert!(wifi.names_hidden);
        assert_eq!(ssids(&wifi.networks), ["new"]);
    }

    #[test]
    fn saved_profiles() {
        let home = r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
    <name>Home 2</name>
    <SSIDConfig>
        <SSID>
            <hex>486F6D65</hex>
            <name>Home</name>
        </SSID>
    </SSIDConfig>
    <connectionType>ESS</connectionType>
    <MSM><security><authEncryption>
        <authentication>WPA2PSK</authentication>
        <encryption>AES</encryption>
    </authEncryption></security></MSM>
</WLANProfile>"#;
        assert_eq!(
            parse_profile(home),
            Some(SavedProfile {
                ssid: b"Home".to_vec(),
                secured: true
            })
        );

        let open = r#"<WLANProfile><name>cafe</name><SSIDConfig><SSID>
            <name>Tom &amp; Jerry's</name></SSID></SSIDConfig>
            <connectionType>ESS</connectionType>
            <authentication>open</authentication><encryption>none</encryption>
            </WLANProfile>"#;
        assert_eq!(
            parse_profile(open),
            Some(SavedProfile {
                ssid: b"Tom & Jerry's".to_vec(),
                secured: false
            })
        );

        let adhoc = "<SSID><name>x</name></SSID><connectionType>IBSS</connectionType>";
        assert_eq!(parse_profile(adhoc), None);
        assert_eq!(parse_profile("<WLANProfile></WLANProfile>"), None);
        assert_eq!(decode_hex("4"), None);
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    fn connectivity_mapping() {
        use NetworkConnectivityLevel as L;
        assert_eq!(connectivity_from_level(L::None), Connectivity::None);
        assert_eq!(
            connectivity_from_level(L::LocalAccess),
            Connectivity::LocalOnly
        );
        assert_eq!(
            connectivity_from_level(L::ConstrainedInternetAccess),
            Connectivity::ConstrainedInternet
        );
        assert_eq!(
            connectivity_from_level(L::InternetAccess),
            Connectivity::Internet
        );
        assert_eq!(connectivity_from_level(L(42)), Connectivity::None);

        assert!(ethernet_up(&[
            (71, Connectivity::Internet),
            (6, Connectivity::LocalOnly)
        ]));
        assert!(!ethernet_up(&[
            (6, Connectivity::None),
            (71, Connectivity::Internet)
        ]));
        assert!(!ethernet_up(&[]));
    }

    #[test]
    fn rssi_and_security() {
        assert_eq!(quality_from_rssi(-120), 0);
        assert_eq!(quality_from_rssi(-100), 0);
        assert_eq!(quality_from_rssi(-75), 50);
        assert_eq!(quality_from_rssi(-50), 100);
        assert_eq!(quality_from_rssi(-20), 100);

        use NetworkAuthenticationType as A;
        assert!(!is_secured(A::Open80211));
        assert!(!is_secured(A::Owe));
        assert!(is_secured(A::RsnaPsk));
        assert!(is_secured(A::Wpa3Sae));
    }

    #[test]
    fn notification_filter() {
        let acm = WLAN_NOTIFICATION_SOURCE_ACM;
        let msm = WLAN_NOTIFICATION_SOURCE_MSM;
        let code = |c: i32| c as u32;
        assert_eq!(
            wake_tag(acm, code(wlan_notification_acm_scan_complete.0)),
            Some(tag::SCAN_DONE)
        );
        assert_eq!(
            wake_tag(acm, code(wlan_notification_acm_scan_fail.0)),
            Some(tag::SCAN_DONE)
        );
        assert_eq!(
            wake_tag(acm, code(wlan_notification_acm_disconnected.0)),
            Some(tag::WLAN)
        );
        assert_eq!(
            wake_tag(msm, code(wlan_notification_msm_signal_quality_change.0)),
            Some(tag::WLAN)
        );
        // MSM's codes overlap ACM's numbers (7 is MSM's radio state): the
        // source decides.
        assert_eq!(
            wake_tag(msm, code(wlan_notification_acm_scan_complete.0)),
            Some(tag::WLAN)
        );
        // Uninteresting: ACM connection start (9), other sources.
        assert_eq!(wake_tag(acm, 9), None);
        assert_eq!(wake_tag(WLAN_NOTIFICATION_SOURCE_NONE, 7), None);
    }
}
