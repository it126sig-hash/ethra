use ethra_core::events::{EventSink, ShellEvent};
use ethra_core::wifi::{WifiNetwork, WifiNetworkList};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::NetworkManagement::WiFi::{
    dot11_BSS_type_infrastructure, wlan_connection_mode_profile,
    wlan_intf_opcode_current_connection, wlan_notification_acm_connection_attempt_fail,
    wlan_notification_acm_connection_complete, wlan_notification_acm_disconnected,
    wlan_notification_acm_interface_arrival, wlan_notification_acm_interface_removal,
    wlan_notification_acm_profile_change, wlan_notification_acm_scan_complete,
    wlan_notification_acm_scan_fail, wlan_notification_acm_scan_list_refresh, WlanCloseHandle,
    WlanConnect, WlanDeleteProfile, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory,
    WlanGetAvailableNetworkList, WlanGetProfile, WlanOpenHandle, WlanQueryInterface,
    WlanRegisterNotification, WlanScan, WlanSetProfile, DOT11_CIPHER_ALGO_TKIP, DOT11_SSID,
    L2_NOTIFICATION_DATA, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_ATTRIBUTES,
    WLAN_CONNECTION_NOTIFICATION_DATA, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    WLAN_NOTIFICATION_SOURCE_ACM, WLAN_NOTIFICATION_SOURCE_NONE, WLAN_REASON_CODE_MSMSEC_BASE,
    WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(25);

/// Starts one WLAN notification registration. The callback publishes
/// `ShellEvent::WifiChanged` through the injected host event sink.
pub struct WifiNotificationWatcher {
    context: Arc<CallbackContext>,
    lifecycle: Mutex<WatcherLifecycle>,
    stop_complete: Condvar,
}

struct WatcherResources {
    client: Client,
    context_id: usize,
}

#[derive(Default)]
struct WatcherLifecycle {
    resources: Option<WatcherResources>,
    stopping: bool,
    stop_complete: bool,
}

struct CallbackContext {
    active: AtomicBool,
    sink: Arc<dyn EventSink>,
    pending_connect: Mutex<Option<PendingConnect>>,
    connect_lock: Mutex<()>,
    in_flight: Mutex<usize>,
    callbacks_drained: Condvar,
}

struct PendingConnect {
    ssid: Vec<u8>,
    sender: Sender<u32>,
}

struct CallbackGuard(Arc<CallbackContext>);

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        let mut in_flight = lock(&self.0.in_flight);
        *in_flight = in_flight.saturating_sub(1);
        if *in_flight == 0 {
            self.0.callbacks_drained.notify_all();
        }
    }
}

static NEXT_CALLBACK_ID: AtomicUsize = AtomicUsize::new(1);
static CALLBACK_CONTEXTS: OnceLock<Mutex<HashMap<usize, Arc<CallbackContext>>>> = OnceLock::new();

fn callback_contexts() -> &'static Mutex<HashMap<usize, Arc<CallbackContext>>> {
    CALLBACK_CONTEXTS.get_or_init(|| Mutex::new(HashMap::new()))
}

impl WifiNotificationWatcher {
    pub fn start(sink: Arc<dyn EventSink>) -> Result<Self, String> {
        let client = Client::open()?;
        let context = Arc::new(CallbackContext {
            active: AtomicBool::new(true),
            sink,
            pending_connect: Mutex::new(None),
            connect_lock: Mutex::new(()),
            in_flight: Mutex::new(0),
            callbacks_drained: Condvar::new(),
        });
        let context_id = register_callback_context(Arc::clone(&context))?;
        let rc = unsafe {
            WlanRegisterNotification(
                client.raw_handle(),
                WLAN_NOTIFICATION_SOURCE_ACM,
                true,
                Some(on_notification),
                Some(context_id as *const std::ffi::c_void),
                None,
                None,
            )
        };
        if rc != 0 {
            remove_callback_context(context_id);
            return Err(format!("Couldn't register Wi-Fi notifications ({rc})"));
        }

        Ok(Self {
            context,
            lifecycle: Mutex::new(WatcherLifecycle {
                resources: Some(WatcherResources { client, context_id }),
                stopping: false,
                stop_complete: false,
            }),
            stop_complete: Condvar::new(),
        })
    }

    /// Unregisters notifications and waits for callbacks already admitted to
    /// the context before closing the WLAN client handle. Repeated calls wait
    /// for the first stop and then return successfully.
    pub fn stop(&self) -> Result<(), String> {
        // Wait for any in-flight connect attempt to finish before unregistering
        // its completion callback. Keep this gate through teardown so queued
        // connect callers observe `active = false` before they can start.
        let _connect_gate = acquire_stop_gate(&self.context);
        let resources = {
            let mut lifecycle = lock(&self.lifecycle);
            if lifecycle.stopping {
                while !lifecycle.stop_complete {
                    lifecycle = self
                        .stop_complete
                        .wait(lifecycle)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                return Ok(());
            }
            lifecycle.stopping = true;
            self.context.active.store(false, Ordering::Release);
            lifecycle.resources.take()
        };

        let unregister_result = if let Some(resources) = resources.as_ref() {
            let rc = unsafe {
                WlanRegisterNotification(
                    resources.client.raw_handle(),
                    WLAN_NOTIFICATION_SOURCE_NONE,
                    true,
                    None,
                    None,
                    None,
                    None,
                )
            };
            remove_callback_context(resources.context_id);
            wait_for_callbacks(&self.context);
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("Couldn't unregister Wi-Fi notifications ({rc})"))
            }
        } else {
            Ok(())
        };
        drop(resources);

        let mut lifecycle = lock(&self.lifecycle);
        lifecycle.stop_complete = true;
        self.stop_complete.notify_all();
        unregister_result
    }

    /// Connects using this watcher's serialized completion notification slot.
    pub fn connect(&self, ssid: &str, password: Option<&str>) -> Result<(), String> {
        let _connect = acquire_connect_gate(&self.context)?;
        connect_sync(&self.context, ssid, password)
    }
}

impl Drop for WifiNotificationWatcher {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Lists scan results, preserving raw SSID merge behavior and connected/saved/
/// signal/name ordering.
pub fn list_networks() -> Result<WifiNetworkList, String> {
    let client = Client::open()?;
    let interface = client.interface()?;
    let (local_ip, vpn_name) = get_network_details();
    Ok(match visible_networks(&client, &interface)? {
        Some(networks) => WifiNetworkList {
            networks: networks.into_iter().map(|(network, _)| network).collect(),
            location_denied: false,
            local_ip,
            vpn_name,
        },
        None => WifiNetworkList {
            networks: Vec::new(),
            location_denied: true,
            local_ip,
            vpn_name,
        },
    })
}

pub fn scan() -> Result<(), String> {
    let client = Client::open()?;
    let interface = client.interface()?;
    let rc = unsafe { WlanScan(client.raw_handle(), &interface, None, None, None) };
    if rc != 0 {
        return Err(format!("Couldn't scan for networks ({rc})"));
    }
    Ok(())
}

pub fn disconnect() -> Result<(), String> {
    let client = Client::open()?;
    let interface = client.interface()?;
    let rc = unsafe { WlanDisconnect(client.raw_handle(), &interface, None) };
    if rc != 0 {
        return Err(format!("Couldn't disconnect ({rc})"));
    }
    Ok(())
}

pub fn forget(ssid: &str) -> Result<(), String> {
    let client = Client::open()?;
    let interface = client.interface()?;
    let candidate = find_candidate(&client, &interface, ssid)?;
    let profile = candidate.profile.ok_or("not-saved")?;
    let rc = unsafe {
        WlanDeleteProfile(
            client.raw_handle(),
            &interface,
            &HSTRING::from(profile.as_str()),
            None,
        )
    };
    if rc != 0 {
        return Err(format!("Couldn't forget the network ({rc})"));
    }
    Ok(())
}

/// Name of the network the adapter is associated with, if any.
pub fn connected_ssid() -> Option<String> {
    let client = Client::open().ok()?;
    let interface = client.interface().ok()?;
    let mut size = 0u32;
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    unsafe {
        let rc = WlanQueryInterface(
            client.raw_handle(),
            &interface,
            wlan_intf_opcode_current_connection,
            None,
            &mut size,
            &mut data,
            None,
        );
        let ssid = if rc == 0 {
            (data as *const WLAN_CONNECTION_ATTRIBUTES)
                .as_ref()
                .map(|attrs| {
                    String::from_utf8_lossy(ssid_bytes(&attrs.wlanAssociationAttributes.dot11Ssid))
                        .into_owned()
                })
        } else {
            None
        };
        if !data.is_null() {
            WlanFreeMemory(data);
        }
        ssid
    }
}

/// Queries the local Wi-Fi IPv4 address and the first active VPN adapter.
pub fn get_network_details() -> (Option<String>, Option<String>) {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::AF_INET;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buffer_length = 15000u32;
    let mut buffer = vec![0u8; buffer_length as usize];
    let mut rc = unsafe {
        GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buffer_length,
        )
    };
    if rc == 111 {
        buffer.resize(buffer_length as usize, 0);
        rc = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buffer_length,
            )
        };
    }
    if rc != 0 {
        return (None, None);
    }

    let mut wifi_ip = None;
    let mut fallback_ip = None;
    let mut vpn_name = None;
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !current.is_null() {
        let adapter = unsafe { &*current };
        let name = unsafe { adapter.FriendlyName.to_string().unwrap_or_default() };
        let description = unsafe { adapter.Description.to_string().unwrap_or_default() };
        let interface_type = adapter.IfType;

        if adapter.OperStatus.0 == 1 {
            let ip = adapter_ipv4(adapter.FirstUnicastAddress, AF_INET);
            let detected_vpn = vpn_name_for_adapter(&name, &description, interface_type);
            let is_vpn = detected_vpn.is_some();
            if vpn_name.is_none() {
                vpn_name = detected_vpn;
            }
            if interface_type == 71
                && !name.to_lowercase().contains("direct")
                && !description.to_lowercase().contains("direct")
                && !name.to_lowercase().contains("virtual")
                && !description.to_lowercase().contains("virtual")
            {
                if let Some(ip) = ip {
                    wifi_ip = Some(ip);
                }
            } else if !is_vpn && fallback_ip.is_none() && interface_type != 24 {
                if let Some(ip) = ip {
                    fallback_ip = Some(ip);
                }
            }
        }
        current = adapter.Next;
    }
    (wifi_ip.or(fallback_ip), vpn_name)
}

fn adapter_ipv4(
    mut address: *mut windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_UNICAST_ADDRESS_LH,
    ipv4_family: windows::Win32::Networking::WinSock::ADDRESS_FAMILY,
) -> Option<String> {
    use windows::Win32::Networking::WinSock::SOCKADDR_IN;

    while !address.is_null() {
        let unicast = unsafe { &*address };
        let socket_address = unicast.Address.lpSockaddr;
        if !socket_address.is_null() && unsafe { (*socket_address).sa_family } == ipv4_family {
            let sockaddr = socket_address as *const SOCKADDR_IN;
            let bytes = unsafe { (*sockaddr).sin_addr.S_un.S_addr }.to_ne_bytes();
            let ip = format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]);
            if !ip.starts_with("169.254.") && !ip.starts_with("127.") {
                return Some(ip);
            }
        }
        address = unicast.Next;
    }
    None
}

fn vpn_name_for_adapter(name: &str, description: &str, interface_type: u32) -> Option<String> {
    let name_lower = name.to_lowercase();
    let description_lower = description.to_lowercase();
    let contains = |value: &str| name_lower.contains(value) || description_lower.contains(value);
    if contains("cloudflare") || contains("warp") {
        Some("Cloudflare 1.1.1.1 (WARP)".to_string())
    } else if contains("wireguard") {
        Some("WireGuard".to_string())
    } else if contains("tailscale") {
        Some("Tailscale".to_string())
    } else if contains("proton") {
        Some("Proton VPN".to_string())
    } else if contains("nordvpn") {
        Some("NordVPN".to_string())
    } else if ["zerotier", "openvpn", "wintun", "tap-", "vpn"]
        .iter()
        .any(|value| contains(value))
        || interface_type == 23
        || interface_type == 131
    {
        Some(name.to_string())
    } else {
        None
    }
}

struct Candidate {
    ssid_bytes: Vec<u8>,
    profile: Option<String>,
    security: &'static str,
    tkip: bool,
}

/// A WLAN client handle, closed on drop.
/// An opaque WLAN session handle represented by its address so the owning
/// service can move between threads. WLAN handles are process-wide session
/// tokens, not thread-affine objects; this wrapper never dereferences the
/// address and passes it only back to WLAN API functions. The watcher keeps its
/// sole owning `Client` behind `WatcherLifecycle`'s mutex and closes it once.
struct Client(usize);

impl Client {
    fn raw_handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut std::ffi::c_void)
    }

    fn open() -> Result<Self, String> {
        let mut version = 0u32;
        let mut handle = HANDLE::default();
        let rc = unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) };
        if rc != 0 {
            return Err(format!("Couldn't reach the Wi-Fi service ({rc})"));
        }
        Ok(Self(handle.0 as usize))
    }

    fn interface(&self) -> Result<GUID, String> {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let rc = unsafe { WlanEnumInterfaces(self.raw_handle(), None, &mut list) };
        if rc != 0 {
            return Err(format!("Couldn't list Wi-Fi adapters ({rc})"));
        }
        let guid = unsafe {
            let guid = list
                .as_ref()
                .filter(|list| list.dwNumberOfItems > 0)
                .map(|list| list.InterfaceInfo[0].InterfaceGuid);
            WlanFreeMemory(list as *const _);
            guid
        };
        guid.ok_or_else(|| "no-adapter".to_string())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.raw_handle(), None);
        }
    }
}

fn register_callback_context(context: Arc<CallbackContext>) -> Result<usize, String> {
    let mut contexts = lock(callback_contexts());
    loop {
        let id = NEXT_CALLBACK_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 && !contexts.contains_key(&id) {
            contexts.insert(id, context);
            return Ok(id);
        }
    }
}

fn remove_callback_context(context_id: usize) {
    lock(callback_contexts()).remove(&context_id);
}

fn callback_context(context_id: usize) -> Option<CallbackGuard> {
    let contexts = lock(callback_contexts());
    let context = contexts.get(&context_id)?.clone();
    *lock(&context.in_flight) += 1;
    Some(CallbackGuard(context))
}

fn wait_for_callbacks(context: &CallbackContext) {
    let mut in_flight = lock(&context.in_flight);
    while *in_flight != 0 {
        in_flight = context
            .callbacks_drained
            .wait(in_flight)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

fn acquire_connect_gate(context: &CallbackContext) -> Result<MutexGuard<'_, ()>, String> {
    let guard = lock(&context.connect_lock);
    if !context.active.load(Ordering::Acquire) {
        return Err("Wi-Fi notification watcher is stopped".to_string());
    }
    Ok(guard)
}

fn acquire_stop_gate(context: &CallbackContext) -> MutexGuard<'_, ()> {
    let guard = lock(&context.connect_lock);
    context.active.store(false, Ordering::Release);
    guard
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe extern "system" fn on_notification(
    data: *mut L2_NOTIFICATION_DATA,
    callback_context_id: *mut std::ffi::c_void,
) {
    let Some(context) = callback_context(callback_context_id as usize) else {
        return;
    };
    if !context.0.active.load(Ordering::Acquire) {
        return;
    }
    let Some(data) = (unsafe { data.as_ref() }) else {
        return;
    };
    if data.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM {
        return;
    }
    let code = data.NotificationCode as i32;

    if code == wlan_notification_acm_connection_complete.0
        || code == wlan_notification_acm_connection_attempt_fail.0
    {
        let info = unsafe { (data.pData as *const WLAN_CONNECTION_NOTIFICATION_DATA).as_ref() };
        if let Some(info) = info {
            resolve_pending_connect(
                &context.0.pending_connect,
                ssid_bytes(&info.dot11Ssid),
                info.wlanReasonCode,
            );
        }
    }
    if is_refresh_notification_code(code) {
        emit_wifi_changed_best_effort(context.0.sink.as_ref());
    }
}

fn emit_wifi_changed_best_effort(sink: &dyn EventSink) {
    let _ = sink.emit(ShellEvent::WifiChanged);
}

fn is_refresh_notification_code(code: i32) -> bool {
    [
        wlan_notification_acm_scan_complete.0,
        wlan_notification_acm_scan_fail.0,
        wlan_notification_acm_scan_list_refresh.0,
        wlan_notification_acm_connection_complete.0,
        wlan_notification_acm_disconnected.0,
        wlan_notification_acm_interface_arrival.0,
        wlan_notification_acm_interface_removal.0,
        wlan_notification_acm_profile_change.0,
    ]
    .contains(&code)
}

fn register_pending_connect(
    pending: &Mutex<Option<PendingConnect>>,
    ssid: &[u8],
    sender: Sender<u32>,
) -> Result<(), String> {
    let mut slot = lock(pending);
    if slot.is_some() {
        return Err("a connection attempt is already in progress".to_string());
    }
    *slot = Some(PendingConnect {
        ssid: ssid.to_vec(),
        sender,
    });
    Ok(())
}

fn resolve_pending_connect(pending: &Mutex<Option<PendingConnect>>, ssid: &[u8], reason: u32) {
    let completed = {
        let mut slot = lock(pending);
        if slot.as_ref().is_some_and(|attempt| attempt.ssid == ssid) {
            slot.take()
        } else {
            None
        }
    };
    if let Some(completed) = completed {
        let _ = completed.sender.send(reason);
    }
}

fn clear_pending_connect(pending: &Mutex<Option<PendingConnect>>) {
    lock(pending).take();
}

fn ssid_bytes(ssid: &DOT11_SSID) -> &[u8] {
    &ssid.ucSSID[..(ssid.uSSIDLength as usize).min(ssid.ucSSID.len())]
}

fn wide_to_string(buffer: &[u16]) -> String {
    let len = buffer
        .iter()
        .position(|&character| character == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

fn security_label(auth: i32, secured: bool) -> &'static str {
    match auth {
        1 if !secured => "open",
        1 | 2 => "wep",
        4 => "wpa",
        7 => "wpa2",
        9 => "wpa3",
        10 => "owe",
        3 | 6 | 8 | 11 => "enterprise",
        _ => "other",
    }
}

fn visible_networks(
    client: &Client,
    interface: &GUID,
) -> Result<Option<Vec<(WifiNetwork, Candidate)>>, String> {
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    let rc =
        unsafe { WlanGetAvailableNetworkList(client.raw_handle(), interface, 0, None, &mut list) };
    if rc == ERROR_ACCESS_DENIED.0 {
        return Ok(None);
    }
    if rc != 0 {
        return Err(format!("Couldn't list Wi-Fi networks ({rc})"));
    }

    let mut records = Vec::new();
    unsafe {
        if let Some(header) = list.as_ref() {
            let count = header.dwNumberOfItems as usize;
            if count > 0 && count <= 1024 {
                let entries: &[WLAN_AVAILABLE_NETWORK] =
                    std::slice::from_raw_parts(header.Network.as_ptr(), count);
                for entry in entries {
                    let bytes = ssid_bytes(&entry.dot11Ssid);
                    if bytes.is_empty() || entry.dot11BssType != dot11_BSS_type_infrastructure {
                        continue;
                    }
                    let has_profile = entry.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0;
                    let profile = has_profile.then(|| wide_to_string(&entry.strProfileName));
                    let network = WifiNetwork {
                        ssid: String::from_utf8_lossy(bytes).into_owned(),
                        signal: entry.wlanSignalQuality.min(100),
                        security: security_label(
                            entry.dot11DefaultAuthAlgorithm.0,
                            entry.bSecurityEnabled.as_bool(),
                        ),
                        connected: entry.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
                        saved: has_profile,
                    };
                    let candidate = Candidate {
                        ssid_bytes: bytes.to_vec(),
                        profile,
                        security: network.security,
                        tkip: entry.dot11DefaultCipherAlgorithm == DOT11_CIPHER_ALGO_TKIP,
                    };
                    records.push((bytes.to_vec(), network, candidate));
                }
            }
        }
        WlanFreeMemory(list as *const _);
    }
    Ok(Some(merge_and_sort_networks(records)))
}

fn merge_and_sort_networks(
    records: impl IntoIterator<Item = (Vec<u8>, WifiNetwork, Candidate)>,
) -> Vec<(WifiNetwork, Candidate)> {
    let mut merged: HashMap<Vec<u8>, (WifiNetwork, Candidate)> = HashMap::new();
    for (raw_ssid, network, candidate) in records {
        match merged.get_mut(&raw_ssid) {
            Some((existing, existing_candidate)) => {
                existing.signal = existing.signal.max(network.signal);
                existing.connected |= network.connected;
                existing.saved |= network.saved;
                if existing_candidate.profile.is_none() {
                    existing_candidate.profile = candidate.profile;
                }
            }
            None => {
                merged.insert(raw_ssid, (network, candidate));
            }
        }
    }
    let mut networks = merged.into_values().collect::<Vec<_>>();
    networks.sort_by(|(left, _), (right, _)| {
        right
            .connected
            .cmp(&left.connected)
            .then(right.saved.cmp(&left.saved))
            .then(right.signal.cmp(&left.signal))
            .then(left.ssid.to_lowercase().cmp(&right.ssid.to_lowercase()))
    });
    networks
}

fn find_candidate(client: &Client, interface: &GUID, ssid: &str) -> Result<Candidate, String> {
    let networks = visible_networks(client, interface)?.ok_or("location-denied")?;
    networks
        .into_iter()
        .find(|(network, _)| network.ssid == ssid)
        .map(|(_, candidate)| candidate)
        .ok_or_else(|| "not-found".to_string())
}

fn escape_xml(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ => output.push(character),
        }
    }
    output
}

fn profile_xml(name: &str, ssid: &[u8], security: &str, tkip: bool, key: Option<&str>) -> String {
    let hex: String = ssid.iter().map(|byte| format!("{byte:02X}")).collect();
    let (auth, encryption) = match security {
        "wpa" => ("WPAPSK", if tkip { "TKIP" } else { "AES" }),
        "wpa2" => ("WPA2PSK", if tkip { "TKIP" } else { "AES" }),
        "wpa3" => ("WPA3SAE", "AES"),
        _ => ("open", "none"),
    };
    let transition = if auth == "WPA3SAE" {
        r#"<transitionMode xmlns="http://www.microsoft.com/networking/WLAN/profile/v4">true</transitionMode>"#
    } else {
        ""
    };
    let shared_key = match key {
        Some(key) => format!(
            "<sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            escape_xml(key)
        ),
        None => String::new(),
    };
    format!(
        r#"<?xml version="1.0"?><WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1"><name>{name}</name><SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>auto</connectionMode><MSM><security><authEncryption><authentication>{auth}</authentication><encryption>{encryption}</encryption><useOneX>false</useOneX>{transition}</authEncryption>{shared_key}</security></MSM></WLANProfile>"#,
        name = escape_xml(name),
    )
}

fn valid_passphrase(key: &str) -> bool {
    let length = key.chars().count();
    (8..=63).contains(&length)
        || (length == 64 && key.chars().all(|character| character.is_ascii_hexdigit()))
}

fn validate_connection_request(
    security: &str,
    saved_profile: bool,
    password: Option<&str>,
) -> Result<(), String> {
    let personal = matches!(security, "wpa" | "wpa2" | "wpa3");
    match (password, saved_profile) {
        (None, true) => Ok(()),
        (None, false) if security == "open" => Ok(()),
        (None, false) if personal => Err("password-required".to_string()),
        (None, false) => Err("unsupported".to_string()),
        (Some(_), _) if !personal => Err("unsupported".to_string()),
        (Some(key), _) if !valid_passphrase(key) => Err("password-length".to_string()),
        (Some(_), _) => Ok(()),
    }
}

fn reason_text(code: u32) -> String {
    let mut buffer = [0u16; 512];
    let rc = unsafe {
        wlan_reason_code_to_string(
            code,
            buffer.len() as u32,
            buffer.as_mut_ptr(),
            std::ptr::null(),
        )
    };
    let text = if rc == 0 {
        wide_to_string(&buffer)
    } else {
        String::new()
    };
    if text.is_empty() {
        format!("Couldn't connect ({code})")
    } else {
        text
    }
}

#[link(name = "wlanapi", kind = "raw-dylib")]
extern "system" {
    #[link_name = "WlanReasonCodeToString"]
    fn wlan_reason_code_to_string(
        reason: u32,
        size: u32,
        buffer: *mut u16,
        reserved: *const std::ffi::c_void,
    ) -> u32;
}

fn get_profile_xml(client: &Client, interface: &GUID, name: &str) -> Option<String> {
    let mut xml = PWSTR::null();
    let rc = unsafe {
        WlanGetProfile(
            client.raw_handle(),
            interface,
            &HSTRING::from(name),
            None,
            &mut xml,
            None,
            None,
        )
    };
    if rc != 0 || xml.is_null() {
        return None;
    }
    unsafe {
        let text = xml.to_string().ok();
        WlanFreeMemory(xml.0 as *const _);
        text
    }
}

fn set_profile_xml(client: &Client, interface: &GUID, xml: &str) -> Result<(), String> {
    let mut reason = 0u32;
    let rc = unsafe {
        WlanSetProfile(
            client.raw_handle(),
            interface,
            0,
            &HSTRING::from(xml),
            PCWSTR::null(),
            true,
            None,
            &mut reason,
        )
    };
    if rc != 0 {
        return Err(if reason != 0 {
            reason_text(reason)
        } else {
            format!("Couldn't save the network ({rc})")
        });
    }
    Ok(())
}

fn connect_result(
    result: Result<u32, RecvTimeoutError>,
    password_supplied: bool,
    reason_to_text: impl FnOnce(u32) -> String,
) -> Result<(), String> {
    match result {
        Ok(0) => Ok(()),
        Ok(reason) if password_supplied && is_key_mismatch(reason) => {
            Err("wrong-password".to_string())
        }
        Ok(reason) => Err(reason_to_text(reason)),
        Err(RecvTimeoutError::Timeout) => Err("timeout".to_string()),
        Err(RecvTimeoutError::Disconnected) => Err("timeout".to_string()),
    }
}

fn connect_sync(
    context: &CallbackContext,
    ssid: &str,
    password: Option<&str>,
) -> Result<(), String> {
    let client = Client::open()?;
    let interface = client.interface()?;
    let candidate = find_candidate(&client, &interface, ssid)?;
    validate_connection_request(candidate.security, candidate.profile.is_some(), password)?;
    let mut created: Option<(String, Option<String>)> = None;
    let profile = match (password, &candidate.profile) {
        (None, Some(existing)) => existing.clone(),
        (None, None) if candidate.security == "open" => {
            set_profile_xml(
                &client,
                &interface,
                &profile_xml(ssid, &candidate.ssid_bytes, "open", false, None),
            )?;
            created = Some((ssid.to_string(), None));
            ssid.to_string()
        }
        (None, None) => return Err("unsupported".to_string()),
        (Some(key), existing) => {
            let name = existing.clone().unwrap_or_else(|| ssid.to_string());
            let backup = get_profile_xml(&client, &interface, &name);
            set_profile_xml(
                &client,
                &interface,
                &profile_xml(
                    &name,
                    &candidate.ssid_bytes,
                    candidate.security,
                    candidate.tkip,
                    Some(key),
                ),
            )?;
            created = Some((name.clone(), backup));
            name
        }
    };

    let (sender, receiver) = channel();
    register_pending_connect(&context.pending_connect, &candidate.ssid_bytes, sender)?;
    let profile_name = HSTRING::from(profile.as_str());
    let parameters = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(profile_name.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure,
        dwFlags: 0,
    };
    let rc = unsafe { WlanConnect(client.raw_handle(), &interface, &parameters, None) };
    let outcome = if rc != 0 {
        Err(format!("Couldn't connect ({rc})"))
    } else {
        connect_result(
            receiver.recv_timeout(CONNECT_TIMEOUT),
            password.is_some(),
            reason_text,
        )
    };
    clear_pending_connect(&context.pending_connect);

    if outcome.is_err() {
        if let Some((name, backup)) = created {
            match backup {
                Some(xml) => {
                    let _ = set_profile_xml(&client, &interface, &xml);
                }
                None => unsafe {
                    WlanDeleteProfile(
                        client.raw_handle(),
                        &interface,
                        &HSTRING::from(name.as_str()),
                        None,
                    );
                },
            }
        }
    }
    outcome
}

fn is_key_mismatch(reason: u32) -> bool {
    reason == WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED
        || (WLAN_REASON_CODE_MSMSEC_BASE..WLAN_REASON_CODE_MSMSEC_BASE + 0x10000).contains(&reason)
}

#[cfg(test)]
mod tests {
    use super::{
        acquire_connect_gate, acquire_stop_gate, callback_context, connect_result,
        emit_wifi_changed_best_effort, escape_xml, is_key_mismatch, is_refresh_notification_code,
        merge_and_sort_networks, profile_xml, register_callback_context, register_pending_connect,
        remove_callback_context, resolve_pending_connect, security_label, valid_passphrase,
        validate_connection_request, vpn_name_for_adapter, wait_for_callbacks, CallbackContext,
        Candidate, WLAN_REASON_CODE_MSMSEC_BASE, WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED,
    };
    use ethra_core::events::{EventSink, EventSinkError, ShellEvent};
    use ethra_core::wifi::WifiNetwork;
    use std::sync::mpsc::{channel, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::Win32::NetworkManagement::WiFi::{
        wlan_notification_acm_connection_complete, wlan_notification_acm_disconnected,
        wlan_notification_acm_scan_complete,
    };

    #[test]
    fn wifi_notification_watcher_is_send_and_sync_for_host_ownership() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<super::WifiNotificationWatcher>();
    }

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<ShellEvent>>);

    impl EventSink for RecordingSink {
        fn emit(&self, event: ShellEvent) -> Result<(), EventSinkError> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }

    fn test_callback_context() -> CallbackContext {
        CallbackContext {
            active: std::sync::atomic::AtomicBool::new(true),
            sink: Arc::new(RecordingSink::default()),
            pending_connect: Mutex::new(None),
            connect_lock: Mutex::new(()),
            in_flight: Mutex::new(0),
            callbacks_drained: std::sync::Condvar::new(),
        }
    }

    fn record(
        raw_ssid: &[u8],
        ssid: &str,
        signal: u32,
        connected: bool,
        saved: bool,
    ) -> (Vec<u8>, WifiNetwork, Candidate) {
        let network = WifiNetwork {
            ssid: ssid.to_string(),
            signal,
            security: "wpa2",
            connected,
            saved,
        };
        let candidate = Candidate {
            ssid_bytes: raw_ssid.to_vec(),
            profile: saved.then(|| "profile".to_string()),
            security: "wpa2",
            tkip: false,
        };
        (raw_ssid.to_vec(), network, candidate)
    }

    #[test]
    fn security_and_password_helpers_keep_legacy_decisions() {
        assert_eq!(security_label(1, false), "open");
        assert_eq!(security_label(1, true), "wep");
        assert_eq!(security_label(7, true), "wpa2");
        assert_eq!(security_label(9, true), "wpa3");
        assert_eq!(security_label(6, true), "enterprise");
        assert!(valid_passphrase("eight ch"));
        assert!(valid_passphrase(&"ab".repeat(32)));
        assert!(!valid_passphrase("short"));
        assert_eq!(
            validate_connection_request("wpa2", false, None),
            Err("password-required".into())
        );
        assert_eq!(
            validate_connection_request("enterprise", false, None),
            Err("unsupported".into())
        );
        assert_eq!(
            validate_connection_request("open", false, Some("password1")),
            Err("unsupported".into())
        );
        assert_eq!(
            validate_connection_request("wpa2", false, Some("short")),
            Err("password-length".into())
        );
        assert!(validate_connection_request("wpa2", true, None).is_ok());
        assert!(validate_connection_request("open", false, None).is_ok());
    }

    #[test]
    fn profile_helpers_escape_input_and_keep_wpa3_transition_mode() {
        assert_eq!(escape_xml("&<>\"'"), "&amp;&lt;&gt;&quot;&apos;");
        let xml = profile_xml("Home & Café", b"Home", "wpa3", false, Some("password1"));
        assert!(xml.contains("<name>Home &amp; Café</name>"));
        assert!(xml.contains("<hex>486F6D65</hex>"));
        assert!(xml.contains("WPA3SAE") && xml.contains("transitionMode"));
    }

    #[test]
    fn merge_uses_raw_ssid_bytes_and_keeps_connected_saved_signal_order() {
        let networks = merge_and_sort_networks(vec![
            record(b"a", "Same", 30, false, false),
            record(b"a", "Same", 80, true, true),
            record(b"b", "Same", 99, false, true),
            record(b"c", "Zeta", 10, false, false),
            record(b"d", "alpha", 10, false, false),
        ]);
        assert_eq!(networks.len(), 4);
        assert!(networks[0].0.connected && networks[0].0.saved);
        assert_eq!(networks[0].0.signal, 80);
        assert_eq!(networks[1].0.ssid, "Same");
        assert_eq!(networks[1].0.signal, 99);
        assert_eq!(networks[2].0.ssid, "alpha");
        assert_eq!(networks[3].0.ssid, "Zeta");
        assert_ne!(networks[0].1.ssid_bytes, networks[1].1.ssid_bytes);
    }

    #[test]
    fn reason_mapping_preserves_wrong_password_timeout_and_windows_errors() {
        assert_eq!(connect_result(Ok(0), true, |_| "unused".into()), Ok(()));
        assert_eq!(
            connect_result(Err(RecvTimeoutError::Timeout), true, |_| "unused".into()),
            Err("timeout".into())
        );
        assert_eq!(
            connect_result(Err(RecvTimeoutError::Disconnected), false, |_| "unused"
                .into()),
            Err("timeout".into())
        );
        assert_eq!(
            connect_result(
                Ok(WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED),
                true,
                |_| "unused".into()
            ),
            Err("wrong-password".into())
        );
        assert_eq!(
            connect_result(Ok(123), false, |reason| format!("Windows {reason}")),
            Err("Windows 123".into())
        );
    }

    #[test]
    fn vpn_adapter_labels_match_existing_precedence_and_fallbacks() {
        assert_eq!(
            vpn_name_for_adapter("WARP", "Cloudflare", 6).as_deref(),
            Some("Cloudflare 1.1.1.1 (WARP)")
        );
        assert_eq!(
            vpn_name_for_adapter("WireGuard Tunnel", "", 6).as_deref(),
            Some("WireGuard")
        );
        assert_eq!(
            vpn_name_for_adapter("VPN Adapter", "", 6).as_deref(),
            Some("VPN Adapter")
        );
        assert_eq!(
            vpn_name_for_adapter("Tunnel", "", 131).as_deref(),
            Some("Tunnel")
        );
        assert_eq!(vpn_name_for_adapter("Ethernet", "Intel", 6), None);
    }

    #[test]
    fn refresh_notification_events_are_typed_with_null_payload() {
        for code in [
            wlan_notification_acm_scan_complete.0,
            wlan_notification_acm_disconnected.0,
            wlan_notification_acm_connection_complete.0,
        ] {
            assert!(is_refresh_notification_code(code));
        }
        assert!(!is_refresh_notification_code(-1));

        let sink = RecordingSink::default();
        emit_wifi_changed_best_effort(&sink);
        let events = sink.0.lock().unwrap();
        assert_eq!(events[0].event_name(), "wifi-changed");
        assert_eq!(format!("{:?}", events[0].payload()), "Null");
    }

    #[test]
    fn key_mismatch_reason_classification_preserves_native_range() {
        assert!(is_key_mismatch(
            WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED
        ));
        assert!(is_key_mismatch(WLAN_REASON_CODE_MSMSEC_BASE + 1));
        assert!(!is_key_mismatch(WLAN_REASON_CODE_MSMSEC_BASE - 1));
        assert!(!is_key_mismatch(WLAN_REASON_CODE_MSMSEC_BASE + 0x10000));
    }

    #[test]
    fn pending_connect_does_not_overwrite_and_only_matching_ssid_resolves() {
        let pending = Mutex::new(None);
        let (first_tx, first_rx) = channel();
        register_pending_connect(&pending, b"first", first_tx).unwrap();
        let (second_tx, second_rx) = channel();
        assert!(register_pending_connect(&pending, b"second", second_tx).is_err());
        resolve_pending_connect(&pending, b"second", 22);
        assert!(matches!(
            first_rx.recv_timeout(Duration::from_millis(5)),
            Err(RecvTimeoutError::Timeout)
        ));
        resolve_pending_connect(&pending, b"first", 0);
        assert_eq!(first_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 0);
        assert!(matches!(
            second_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        assert!(pending.lock().unwrap().is_none());
    }

    #[test]
    fn concurrent_pending_connect_registration_admits_only_one_waiter() {
        let pending = Arc::new(Mutex::new(None));
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for ssid in [b"one".as_slice(), b"two".as_slice()] {
            let pending = Arc::clone(&pending);
            let barrier = Arc::clone(&barrier);
            let ssid = ssid.to_vec();
            workers.push(std::thread::spawn(move || {
                let (sender, receiver) = channel();
                barrier.wait();
                let result = register_pending_connect(&pending, &ssid, sender);
                (result.is_ok(), receiver)
            }));
        }
        barrier.wait();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|(accepted, _)| *accepted).count(), 1);
    }

    #[test]
    fn callback_context_removal_waits_for_admitted_callbacks_to_drain() {
        let context = Arc::new(CallbackContext {
            active: std::sync::atomic::AtomicBool::new(true),
            sink: Arc::new(RecordingSink::default()),
            pending_connect: Mutex::new(None),
            connect_lock: Mutex::new(()),
            in_flight: Mutex::new(0),
            callbacks_drained: std::sync::Condvar::new(),
        });
        let id = register_callback_context(Arc::clone(&context)).unwrap();
        let admitted_callback = callback_context(id).unwrap();
        remove_callback_context(id);
        assert!(callback_context(id).is_none());

        let (done_tx, done_rx) = channel();
        let waiting_context = Arc::clone(&context);
        let waiter = std::thread::spawn(move || {
            wait_for_callbacks(&waiting_context);
            done_tx.send(()).unwrap();
        });
        assert!(matches!(
            done_rx.recv_timeout(Duration::from_millis(10)),
            Err(RecvTimeoutError::Timeout)
        ));
        drop(admitted_callback);
        done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn queued_connect_is_rejected_after_stop_gate_deactivates_watcher() {
        let context = Arc::new(test_callback_context());
        let stop_gate = acquire_stop_gate(&context);
        let queued_context = Arc::clone(&context);
        let (started_tx, started_rx) = channel();
        let queued_connect = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            acquire_connect_gate(&queued_context).map(|_guard| ())
        });

        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(stop_gate);
        assert_eq!(
            queued_connect.join().unwrap(),
            Err("Wi-Fi notification watcher is stopped".to_string())
        );
    }

    #[test]
    fn stop_gate_waits_for_active_connect_before_deactivation() {
        let context = Arc::new(test_callback_context());
        let connect_gate = acquire_connect_gate(&context).unwrap();
        let stopping_context = Arc::clone(&context);
        let (started_tx, started_rx) = channel();
        let (stopped_tx, stopped_rx) = channel();
        let stopping = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let _stop_gate = acquire_stop_gate(&stopping_context);
            stopped_tx
                .send(
                    stopping_context
                        .active
                        .load(std::sync::atomic::Ordering::Acquire),
                )
                .unwrap();
        });

        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            stopped_rx.recv_timeout(Duration::from_millis(10)),
            Err(RecvTimeoutError::Timeout)
        ));
        drop(connect_gate);
        assert!(!stopped_rx.recv_timeout(Duration::from_secs(1)).unwrap());
        stopping.join().unwrap();
    }
}
