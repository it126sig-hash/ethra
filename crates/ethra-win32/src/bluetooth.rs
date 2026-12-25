//! Native Bluetooth device management and notifications.

use ethra_core::events::{
    BluetoothNearbyDevicePayload, BluetoothPairingKind, BluetoothPairingRequestPayload, EventSink,
    ShellEvent,
};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use windows::core::{Interface, GUID, HSTRING};
use windows::Devices::Bluetooth::{BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DevicePairingKinds,
    DevicePairingRequestedEventArgs, DevicePairingResultStatus, DeviceUnpairingResultStatus,
    DeviceWatcher,
};
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_ContainerId;
use windows::Win32::Media::Audio::{
    eAll, IDeviceTopology, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE,
    DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, KSPROPSETID_BtAudio, KSIDENTIFIER, KSIDENTIFIER_0, KSIDENTIFIER_0_0,
    KSPROPERTY_ONESHOT_DISCONNECT, KSPROPERTY_ONESHOT_RECONNECT, KSPROPERTY_TYPE_GET,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToGUID;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows_collections::IIterable;

const PROP_CONNECTED: &str = "System.Devices.Aep.IsConnected";
const PROP_CONTAINER: &str = "System.Devices.Aep.ContainerId";
const PROP_BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
const PAIRING_ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BtDevice {
    pub id: String,
    pub name: String,
    /// "audio", "phone", "computer", "keyboard", "mouse", "gamepad",
    /// "wearable" or "other".
    pub kind: &'static str,
    pub connected: bool,
    pub battery: Option<u8>,
    pub can_connect: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BtNearbyDevice {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BtPairingRequest {
    pub id: String,
    pub kind: &'static str,
    pub pin: Option<String>,
}

/// Owns paired-device and discovery watchers and routes Bluetooth events to a
/// host through the shared event sink.
pub struct BluetoothService {
    shared: Arc<SharedState>,
    paired_start_lock: Mutex<()>,
    pairing_lock: Mutex<()>,
}

struct SharedState {
    sink: Arc<dyn EventSink>,
    state: Mutex<ServiceState>,
    changed: Condvar,
}

#[derive(Default)]
struct ServiceState {
    stopping: bool,
    stop_complete: bool,
    stop_error: Option<String>,
    active_operations: usize,
    active_callbacks: usize,
    paired_watchers: Vec<DeviceWatcher>,
    discovery_watchers: Vec<DeviceWatcher>,
    nearby: Option<HashMap<String, BtNearbyDevice>>,
    containers: HashMap<String, GUID>,
    pending_pairing: Option<Sender<Option<String>>>,
}

struct OperationGuard(Arc<SharedState>);

struct CallbackGuard {
    shared: Arc<SharedState>,
    allowed: bool,
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.active_operations = state.active_operations.saturating_sub(1);
        if state.active_operations == 0 {
            self.0.changed.notify_all();
        }
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        state.active_callbacks = state.active_callbacks.saturating_sub(1);
        if state.active_callbacks == 0 {
            self.shared.changed.notify_all();
        }
    }
}

impl BluetoothService {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            shared: Arc::new(SharedState {
                sink,
                state: Mutex::new(ServiceState::default()),
                changed: Condvar::new(),
            }),
            paired_start_lock: Mutex::new(()),
            pairing_lock: Mutex::new(()),
        }
    }

    /// Starts paired-device change watchers. Individual watcher creation
    /// failures are ignored, matching the previous best-effort startup.
    pub fn start(&self) -> Result<(), String> {
        let _operation = begin_operation(&self.shared)?;
        let _start = lock(&self.paired_start_lock);
        if !lock(&self.shared.state).paired_watchers.is_empty() {
            return Ok(());
        }

        com_init();
        let mut watchers = Vec::new();
        for selector in selectors(true) {
            let added = Arc::clone(&self.shared);
            let updated = Arc::clone(&self.shared);
            let removed = Arc::clone(&self.shared);
            if let Ok(watcher) = watch(
                &selector,
                move |_| {
                    let callback = begin_callback(&added);
                    if !callback.allowed {
                        return;
                    }
                    emit_if_active(&added, ShellEvent::BluetoothChanged);
                },
                move |_| {
                    let callback = begin_callback(&updated);
                    if !callback.allowed {
                        return;
                    }
                    emit_if_active(&updated, ShellEvent::BluetoothChanged);
                },
                move |_| {
                    let callback = begin_callback(&removed);
                    if !callback.allowed {
                        return;
                    }
                    emit_if_active(&removed, ShellEvent::BluetoothChanged);
                },
            ) {
                watchers.push(watcher);
            }
        }

        let mut state = lock(&self.shared.state);
        if state.stopping {
            drop(state);
            stop_watchers(watchers);
            return Err(service_stopped());
        }
        state.paired_watchers = watchers;
        Ok(())
    }

    /// Stops both watcher groups and releases any pending pairing prompt.
    /// Calls are idempotent; concurrent callers wait for the first stop.
    pub fn stop(&self) -> Result<(), String> {
        let pending = {
            let mut state = lock(&self.shared.state);
            if state.stopping {
                while !state.stop_complete {
                    state = self
                        .shared
                        .changed
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                return state.stop_error.clone().map_or(Ok(()), Err);
            }
            state.stopping = true;
            state.pending_pairing.take()
        };
        if let Some(pending) = pending {
            let _ = pending.send(None);
        }

        let (paired, discovery) = {
            let mut state = lock(&self.shared.state);
            while state.active_operations != 0 {
                state = self
                    .shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            state.nearby = None;
            state.containers.clear();
            (
                std::mem::take(&mut state.paired_watchers),
                std::mem::take(&mut state.discovery_watchers),
            )
        };

        let stop_error = stop_watchers(paired.into_iter().chain(discovery));
        let mut state = lock(&self.shared.state);
        while state.active_callbacks != 0 {
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.stop_error = stop_error.clone();
        state.stop_complete = true;
        self.shared.changed.notify_all();
        stop_error.map_or(Ok(()), Err)
    }

    pub fn list_devices(&self) -> Result<Vec<BtDevice>, String> {
        let _operation = begin_operation(&self.shared)?;
        com_init();
        let audio = audio_filters();
        let mut records = Vec::new();
        for selector in selectors(true) {
            for info in find_all(
                &selector,
                &[PROP_CONNECTED, PROP_CONTAINER],
                DeviceInformationKind::AssociationEndpoint,
            ) {
                let Ok(id) = info.Id() else { continue };
                let name = info.Name().map(|name| name.to_string()).unwrap_or_default();
                let connected = prop::<bool>(&info, PROP_CONNECTED).unwrap_or(false);
                let container = prop::<GUID>(&info, PROP_CONTAINER);
                records.push((
                    BtDevice {
                        id: id.to_string(),
                        name,
                        kind: device_kind(&id),
                        connected,
                        battery: None,
                        can_connect: container.is_some_and(|id| audio.contains_key(&id)),
                    },
                    container,
                ));
            }
        }

        let (devices, containers) = merge_and_sort_devices(records, battery_level);
        lock(&self.shared.state).containers = containers;
        Ok(devices)
    }

    /// Sends a one-shot audio reconnect/disconnect to the paired device's
    /// driver filters.
    pub fn set_connected(&self, id: &str, connected: bool) -> Result<(), String> {
        let _operation = begin_operation(&self.shared)?;
        com_init();
        let container = lock(&self.shared.state)
            .containers
            .get(id)
            .copied()
            .ok_or("not-found")?;
        let filters = audio_filters().remove(&container).ok_or("unsupported")?;
        let mut last_error = None;
        let mut any_ok = false;
        for filter in &filters {
            match send_oneshot(filter, connected) {
                Ok(()) => {
                    any_ok = true;
                    if connected {
                        break;
                    }
                }
                Err(error) => last_error = Some(error.message().to_string()),
            }
        }
        if any_ok {
            Ok(())
        } else {
            Err(connection_error(last_error))
        }
    }

    /// Starts or stops discovery. Nearby results are delivered as a sorted
    /// `bluetooth-nearby` raw array through the injected sink.
    pub fn discovery(&self, active: bool) -> Result<(), String> {
        let _operation = begin_operation(&self.shared)?;
        com_init();
        let old_watchers = {
            let mut state = lock(&self.shared.state);
            state.nearby = None;
            std::mem::take(&mut state.discovery_watchers)
        };
        let _ = stop_watchers(old_watchers);
        if !active {
            return Ok(());
        }
        {
            let mut state = lock(&self.shared.state);
            if state.stopping {
                return Err(service_stopped());
            }
            state.nearby = Some(HashMap::new());
        }
        emit_nearby(&self.shared);

        let mut started = Vec::new();
        for selector in selectors(false) {
            let added_shared = Arc::clone(&self.shared);
            let removed_shared = Arc::clone(&self.shared);
            match watch(
                &selector,
                move |info| {
                    let callback = begin_callback(&added_shared);
                    if !callback.allowed {
                        return;
                    }
                    let (Ok(id), Ok(name)) = (info.Id(), info.Name()) else {
                        return;
                    };
                    if name.is_empty() {
                        return;
                    }
                    let device = BtNearbyDevice {
                        id: id.to_string(),
                        name: name.to_string(),
                        kind: device_kind(&id),
                    };
                    let mut state = lock(&added_shared.state);
                    if !state.stopping {
                        if let Some(nearby) = state.nearby.as_mut() {
                            nearby.insert(device.id.clone(), device);
                            drop(state);
                            emit_nearby(&added_shared);
                        }
                    }
                },
                |_| {},
                move |update| {
                    let callback = begin_callback(&removed_shared);
                    if !callback.allowed {
                        return;
                    }
                    let Ok(id) = update.Id() else { return };
                    let mut state = lock(&removed_shared.state);
                    if !state.stopping {
                        if let Some(nearby) = state.nearby.as_mut() {
                            nearby.remove(&id.to_string());
                            drop(state);
                            emit_nearby(&removed_shared);
                        }
                    }
                },
            ) {
                Ok(watcher) => started.push(watcher),
                Err(error) => {
                    let _ = stop_watchers(started);
                    lock(&self.shared.state).nearby = None;
                    return Err(error.message().to_string());
                }
            }
        }

        let mut state = lock(&self.shared.state);
        if state.stopping {
            state.nearby = None;
            drop(state);
            let _ = stop_watchers(started);
            return Err(service_stopped());
        }
        state.discovery_watchers = started;
        Ok(())
    }

    pub fn pair(&self, id: &str) -> Result<(), String> {
        let _operation = begin_operation(&self.shared)?;
        let _pairing = lock(&self.pairing_lock);
        ensure_active(&self.shared)?;
        com_init();
        let info = DeviceInformation::CreateFromIdAsync(&HSTRING::from(id))
            .and_then(|operation| operation.join())
            .map_err(|error| error.message().to_string())?;
        let custom = info
            .Pairing()
            .and_then(|pairing| pairing.Custom())
            .map_err(|error| error.message().to_string())?;
        let request_id = id.to_string();
        let shared = Arc::clone(&self.shared);
        let token = custom
            .PairingRequested(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<DevicePairingRequestedEventArgs>| {
                    let callback = begin_callback(&shared);
                    if !callback.allowed {
                        return Ok(());
                    }
                    if let Some(args) = args.as_ref() {
                        answer_request(&shared, &request_id, args)?;
                    }
                    Ok(())
                },
            ))
            .map_err(|error| error.message().to_string())?;
        let kinds = DevicePairingKinds(
            DevicePairingKinds::ConfirmOnly.0
                | DevicePairingKinds::DisplayPin.0
                | DevicePairingKinds::ProvidePin.0
                | DevicePairingKinds::ConfirmPinMatch.0,
        );
        let result = custom
            .PairAsync(kinds)
            .and_then(|operation| operation.join());
        let _ = custom.RemovePairingRequested(token);
        lock(&self.shared.state).pending_pairing = None;
        let status = result
            .and_then(|result| result.Status())
            .map_err(|error| error.message().to_string())?;
        if status == DevicePairingResultStatus::Paired
            || status == DevicePairingResultStatus::AlreadyPaired
        {
            emit_if_active(&self.shared, ShellEvent::BluetoothChanged);
            Ok(())
        } else {
            Err(pairing_error(status))
        }
    }

    /// Answers the current PIN/confirmation request. `None` rejects it.
    pub fn respond_to_pairing(&self, accept: bool, pin: Option<String>) {
        let sender = lock(&self.shared.state).pending_pairing.take();
        if let Some(sender) = sender {
            let _ = sender.send(accept.then(|| pin.unwrap_or_default()));
        }
    }

    pub fn unpair(&self, id: &str) -> Result<(), String> {
        let _operation = begin_operation(&self.shared)?;
        com_init();
        let status = DeviceInformation::CreateFromIdAsync(&HSTRING::from(id))
            .and_then(|operation| operation.join())
            .and_then(|info| info.Pairing())
            .and_then(|pairing| pairing.UnpairAsync())
            .and_then(|operation| operation.join())
            .and_then(|result| result.Status())
            .map_err(|error| error.message().to_string())?;
        if status == DeviceUnpairingResultStatus::Unpaired
            || status == DeviceUnpairingResultStatus::AlreadyUnpaired
        {
            emit_if_active(&self.shared, ShellEvent::BluetoothChanged);
            Ok(())
        } else {
            Err(format!("Couldn't remove the device ({})", status.0))
        }
    }
}

impl Drop for BluetoothService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn begin_operation(shared: &Arc<SharedState>) -> Result<OperationGuard, String> {
    let mut state = lock(&shared.state);
    if state.stopping {
        return Err(service_stopped());
    }
    state.active_operations += 1;
    Ok(OperationGuard(Arc::clone(shared)))
}

fn begin_callback(shared: &Arc<SharedState>) -> CallbackGuard {
    let mut state = lock(&shared.state);
    state.active_callbacks += 1;
    CallbackGuard {
        shared: Arc::clone(shared),
        allowed: !state.stopping,
    }
}

fn service_stopped() -> String {
    "Bluetooth service is stopped".to_string()
}

fn ensure_active(shared: &SharedState) -> Result<(), String> {
    if lock(&shared.state).stopping {
        Err(service_stopped())
    } else {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn props(keys: &[&str]) -> IIterable<HSTRING> {
    keys.iter()
        .map(|key| HSTRING::from(*key))
        .collect::<Vec<_>>()
        .into()
}

fn prop<T: windows::core::RuntimeType + 'static>(info: &DeviceInformation, key: &str) -> Option<T> {
    info.Properties()
        .ok()?
        .Lookup(&HSTRING::from(key))
        .ok()?
        .cast::<IReference<T>>()
        .ok()?
        .Value()
        .ok()
}

fn find_all(aqs: &HSTRING, keys: &[&str], kind: DeviceInformationKind) -> Vec<DeviceInformation> {
    let Ok(found) = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        aqs,
        &props(keys),
        kind,
    )
    .and_then(|operation| operation.join()) else {
        return Vec::new();
    };
    (0..found.Size().unwrap_or(0))
        .filter_map(|index| found.GetAt(index).ok())
        .collect()
}

fn classic_kind(raw: u32) -> &'static str {
    let major = (raw >> 8) & 0x1F;
    let minor = (raw >> 2) & 0x3F;
    match major {
        1 => "computer",
        2 => "phone",
        4 => "audio",
        5 if minor & 0x10 != 0 => "keyboard",
        5 if minor & 0x20 != 0 => "mouse",
        5 if matches!(minor & 0x0F, 1 | 2) => "gamepad",
        7 => "wearable",
        _ => "other",
    }
}

fn le_kind(category: u16, subcategory: u16) -> &'static str {
    match category {
        0x01 => "phone",
        0x02 => "computer",
        0x03 | 0x31 => "wearable",
        0x0F => match subcategory {
            0x01 => "keyboard",
            0x02 => "mouse",
            0x03 | 0x04 => "gamepad",
            _ => "other",
        },
        0x21 | 0x22 | 0x25 | 0x29 => "audio",
        _ => "other",
    }
}

fn device_kind(id: &HSTRING) -> &'static str {
    if let Ok(device) = BluetoothDevice::FromIdAsync(id).and_then(|operation| operation.join()) {
        if let Ok(raw) = device.ClassOfDevice().and_then(|class| class.RawValue()) {
            return classic_kind(raw);
        }
    }
    if let Ok(device) = BluetoothLEDevice::FromIdAsync(id).and_then(|operation| operation.join()) {
        if let Ok(appearance) = device.Appearance() {
            return le_kind(
                appearance.Category().unwrap_or(0),
                appearance.SubCategory().unwrap_or(0),
            );
        }
    }
    "other"
}

fn battery_level(container: &GUID) -> Option<u8> {
    let aqs = HSTRING::from(format!("System.Devices.ContainerId:=\"{{{container:?}}}\""));
    find_all(&aqs, &[PROP_BATTERY], DeviceInformationKind::Device)
        .iter()
        .find_map(|info| prop::<u8>(info, PROP_BATTERY))
        .filter(|level| *level <= 100)
}

fn selectors(paired: bool) -> Vec<HSTRING> {
    [
        BluetoothDevice::GetDeviceSelectorFromPairingState(paired),
        BluetoothLEDevice::GetDeviceSelectorFromPairingState(paired),
    ]
    .into_iter()
    .filter_map(Result::ok)
    .collect()
}

fn audio_filters() -> HashMap<GUID, Vec<String>> {
    let mut filters: HashMap<GUID, Vec<String>> = HashMap::new();
    unsafe {
        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return filters;
        };
        let Ok(endpoints) = enumerator.EnumAudioEndpoints(
            eAll,
            DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0),
        ) else {
            return filters;
        };
        for index in 0..endpoints.GetCount().unwrap_or(0) {
            let Ok(endpoint) = endpoints.Item(index) else {
                continue;
            };
            let container = endpoint
                .OpenPropertyStore(STGM_READ)
                .and_then(|store| store.GetValue(&PKEY_Device_ContainerId))
                .and_then(|value| PropVariantToGUID(&value));
            let Ok(container) = container else {
                continue;
            };
            let filter_id = endpoint
                .Activate::<IDeviceTopology>(CLSCTX_ALL, None)
                .and_then(|topology| topology.GetConnector(0))
                .and_then(|connector| connector.GetDeviceIdConnectedTo());
            let Ok(filter_id) = filter_id else {
                continue;
            };
            let id = filter_id.to_string().unwrap_or_default();
            CoTaskMemFree(Some(filter_id.0 as *const _));
            let entry = filters.entry(container).or_default();
            if !id.is_empty() && !entry.contains(&id) {
                entry.push(id);
            }
        }
    }
    filters
}

fn send_oneshot(filter_id: &str, connect: bool) -> windows::core::Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let filter = enumerator.GetDevice(&HSTRING::from(filter_id))?;
        let control: IKsControl = filter.Activate(CLSCTX_ALL, None)?;
        let request = if connect {
            KSPROPERTY_ONESHOT_RECONNECT
        } else {
            KSPROPERTY_ONESHOT_DISCONNECT
        };
        let property = KSIDENTIFIER {
            Anonymous: KSIDENTIFIER_0 {
                Anonymous: KSIDENTIFIER_0_0 {
                    Set: KSPROPSETID_BtAudio,
                    Id: request.0 as u32,
                    Flags: KSPROPERTY_TYPE_GET,
                },
            },
        };
        let mut returned = 0u32;
        control.KsProperty(
            &property,
            std::mem::size_of::<KSIDENTIFIER>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
        )
    }
}

fn merge_and_sort_devices(
    records: impl IntoIterator<Item = (BtDevice, Option<GUID>)>,
    mut get_battery: impl FnMut(&GUID) -> Option<u8>,
) -> (Vec<BtDevice>, HashMap<String, GUID>) {
    let mut by_container: HashMap<GUID, BtDevice> = HashMap::new();
    let mut unknown_container = Vec::new();
    let mut containers = HashMap::new();
    for (device, container) in records {
        match container {
            Some(container) => {
                containers.insert(device.id.clone(), container);
                by_container
                    .entry(container)
                    .and_modify(|existing| {
                        existing.connected |= device.connected;
                        if existing.kind == "other" {
                            existing.kind = device.kind;
                        }
                    })
                    .or_insert(device);
            }
            None => unknown_container.push(device),
        }
    }

    let devices = by_container
        .into_iter()
        .map(|(container, mut device)| {
            device.battery = if device.connected {
                get_battery(&container)
            } else {
                None
            };
            device
        })
        .chain(unknown_container)
        .filter(|device| !device.name.is_empty())
        .collect::<Vec<_>>();
    let mut merged: Vec<BtDevice> = Vec::with_capacity(devices.len());
    for device in devices {
        match merged
            .iter_mut()
            .find(|existing| existing.name == device.name)
        {
            Some(existing) => {
                existing.connected |= device.connected;
                existing.can_connect |= device.can_connect;
                existing.battery = existing.battery.or(device.battery);
                if existing.kind == "other" && device.kind != "other" {
                    existing.id = device.id;
                    existing.kind = device.kind;
                }
            }
            None => merged.push(device),
        }
    }
    merged.sort_by(|left, right| {
        right
            .connected
            .cmp(&left.connected)
            .then(left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    (merged, containers)
}

fn connection_error(last_error: Option<String>) -> String {
    last_error.unwrap_or_else(|| "unsupported".into())
}

fn pairing_error(status: DevicePairingResultStatus) -> String {
    match status {
        DevicePairingResultStatus::AuthenticationTimeout => "timeout".into(),
        DevicePairingResultStatus::AuthenticationFailure
        | DevicePairingResultStatus::RejectedByHandler
        | DevicePairingResultStatus::PairingCanceled
        | DevicePairingResultStatus::OperationAlreadyInProgress => "cancelled".into(),
        DevicePairingResultStatus::ConnectionRejected
        | DevicePairingResultStatus::NoSupportedProfiles
        | DevicePairingResultStatus::Failed => "failed".into(),
        DevicePairingResultStatus::NotReadyToPair => "not-ready".into(),
        other => format!("Couldn't pair ({})", other.0),
    }
}

fn watch(
    selector: &HSTRING,
    on_added: impl Fn(&DeviceInformation) + Send + Sync + 'static,
    on_updated: impl Fn(&DeviceInformationUpdate) + Send + Sync + 'static,
    on_removed: impl Fn(&DeviceInformationUpdate) + Send + Sync + 'static,
) -> windows::core::Result<DeviceWatcher> {
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        selector,
        &props(&[PROP_CONNECTED, PROP_CONTAINER]),
        DeviceInformationKind::AssociationEndpoint,
    )?;
    watcher.Added(&TypedEventHandler::new(
        move |_, info: windows::core::Ref<DeviceInformation>| {
            if let Some(info) = info.as_ref() {
                on_added(info);
            }
            Ok(())
        },
    ))?;
    watcher.Updated(&TypedEventHandler::new(
        move |_, update: windows::core::Ref<DeviceInformationUpdate>| {
            if let Some(update) = update.as_ref() {
                on_updated(update);
            }
            Ok(())
        },
    ))?;
    watcher.Removed(&TypedEventHandler::new(
        move |_, update: windows::core::Ref<DeviceInformationUpdate>| {
            if let Some(update) = update.as_ref() {
                on_removed(update);
            }
            Ok(())
        },
    ))?;
    watcher.Start()?;
    Ok(watcher)
}

fn stop_watchers(watchers: impl IntoIterator<Item = DeviceWatcher>) -> Option<String> {
    let mut first_error = None;
    for watcher in watchers {
        if let Err(error) = watcher.Stop() {
            first_error.get_or_insert_with(|| error.message().to_string());
        }
    }
    first_error
}

fn emit_if_active(shared: &SharedState, event: ShellEvent) {
    let active = !lock(&shared.state).stopping;
    if active {
        let _ = shared.sink.emit(event);
    }
}

fn nearby_payload(shared: &SharedState) -> Vec<BluetoothNearbyDevicePayload> {
    let state = lock(&shared.state);
    let mut nearby = state
        .nearby
        .as_ref()
        .into_iter()
        .flat_map(|nearby| nearby.values())
        .map(|device| BluetoothNearbyDevicePayload {
            id: device.id.clone(),
            name: device.name.clone(),
            kind: device.kind.to_string(),
        })
        .collect::<Vec<_>>();
    nearby.sort_by_key(|device| device.name.to_lowercase());
    nearby
}

fn emit_nearby(shared: &SharedState) {
    let payload = nearby_payload(shared);
    emit_if_active(shared, ShellEvent::BluetoothNearby(payload));
}

fn emit_pairing_request(
    shared: &SharedState,
    id: &str,
    kind: BluetoothPairingKind,
    pin: Option<String>,
) {
    emit_if_active(
        shared,
        ShellEvent::BluetoothPairingRequest(BluetoothPairingRequestPayload {
            id: id.to_string(),
            kind,
            pin,
        }),
    );
}

fn answer_request(
    shared: &SharedState,
    id: &str,
    args: &DevicePairingRequestedEventArgs,
) -> windows::core::Result<()> {
    let kinds = args.PairingKind()?;
    let pin = args
        .Pin()
        .ok()
        .map(|pin| pin.to_string())
        .filter(|pin| !pin.is_empty());
    let (kind, payload_kind) = if kinds == DevicePairingKinds::ConfirmOnly {
        return args.Accept();
    } else if kinds == DevicePairingKinds::DisplayPin {
        ("display", BluetoothPairingKind::Display)
    } else if kinds == DevicePairingKinds::ConfirmPinMatch {
        ("confirm", BluetoothPairingKind::Confirm)
    } else if kinds == DevicePairingKinds::ProvidePin {
        ("provide", BluetoothPairingKind::Provide)
    } else {
        return Ok(());
    };

    let (sender, receiver) = channel();
    {
        let mut state = lock(&shared.state);
        if state.stopping || state.pending_pairing.is_some() {
            return Ok(());
        }
        state.pending_pairing = Some(sender);
    }
    emit_pairing_request(shared, id, payload_kind, pin.clone());
    if kind == "display" {
        clear_pending_pairing(shared);
        return args.Accept();
    }
    let answer = receiver.recv_timeout(PAIRING_ANSWER_TIMEOUT);
    clear_pending_pairing(shared);
    match answer {
        Ok(Some(pin)) if kind == "provide" => args.AcceptWithPin(&HSTRING::from(pin)),
        Ok(Some(_)) => args.Accept(),
        _ => Ok(()),
    }
}

fn clear_pending_pairing(shared: &SharedState) {
    lock(&shared.state).pending_pairing = None;
}

#[cfg(test)]
mod tests {
    use super::{
        classic_kind, connection_error, emit_if_active, emit_nearby, emit_pairing_request, le_kind,
        merge_and_sort_devices, pairing_error, BluetoothService, BtDevice, BtNearbyDevice,
        DevicePairingResultStatus, ServiceState, SharedState,
    };
    use ethra_core::events::{BluetoothPairingKind, EventSink, EventSinkError, ShellEvent};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use windows::core::GUID;

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<ShellEvent>>);

    impl EventSink for RecordingSink {
        fn emit(&self, event: ShellEvent) -> Result<(), EventSinkError> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }

    fn device(id: &str, name: &str, kind: &'static str, connected: bool) -> BtDevice {
        BtDevice {
            id: id.into(),
            name: name.into(),
            kind,
            connected,
            battery: None,
            can_connect: false,
        }
    }

    #[test]
    fn service_is_send_and_sync_for_host_ownership() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<BluetoothService>();
    }

    #[test]
    fn classic_and_le_kind_mapping_keep_device_categories() {
        assert_eq!(classic_kind((1 << 8) | (0x10 << 2)), "computer");
        assert_eq!(classic_kind(2 << 8), "phone");
        assert_eq!(classic_kind(4 << 8), "audio");
        assert_eq!(classic_kind((5 << 8) | (0x10 << 2)), "keyboard");
        assert_eq!(classic_kind((5 << 8) | (0x20 << 2)), "mouse");
        assert_eq!(classic_kind((5 << 8) | (0x01 << 2)), "gamepad");
        assert_eq!(classic_kind(7 << 8), "wearable");
        assert_eq!(classic_kind(0), "other");
        assert_eq!(le_kind(0x01, 0), "phone");
        assert_eq!(le_kind(0x02, 0), "computer");
        assert_eq!(le_kind(0x0F, 0x01), "keyboard");
        assert_eq!(le_kind(0x0F, 0x02), "mouse");
        assert_eq!(le_kind(0x0F, 0x03), "gamepad");
        assert_eq!(le_kind(0x21, 0), "audio");
        assert_eq!(le_kind(0xFF, 0), "other");
    }

    #[test]
    fn merge_deduplicates_containers_and_names_then_sorts_connected_first() {
        let container_a = GUID::from_u128(1);
        let container_b = GUID::from_u128(2);
        let records = vec![
            (
                device("a-le", "Headphones", "other", false),
                Some(container_a),
            ),
            (
                device("a-classic", "Headphones", "audio", true),
                Some(container_a),
            ),
            (device("phone", "Phone", "phone", false), Some(container_b)),
            (device("keyboard", "Keyboard", "keyboard", false), None),
            (
                device("nameless", "", "other", false),
                Some(GUID::from_u128(3)),
            ),
        ];
        let (devices, containers) = merge_and_sort_devices(records, |container| {
            (*container == container_a).then_some(85)
        });
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].name, "Headphones");
        assert_eq!(devices[0].id, "a-le");
        assert_eq!(devices[0].kind, "audio");
        assert!(devices[0].connected);
        assert_eq!(devices[0].battery, Some(85));
        assert_eq!(devices[1].name, "Keyboard");
        assert_eq!(devices[2].name, "Phone");
        assert_eq!(containers.get("a-le"), Some(&container_a));
        assert_eq!(containers.get("a-classic"), Some(&container_a));
        assert!(containers.contains_key("nameless"));
    }

    #[test]
    fn audio_connection_fallback_and_pairing_status_errors_are_stable() {
        assert_eq!(connection_error(None), "unsupported");
        assert_eq!(connection_error(Some("Audio error".into())), "Audio error");
        assert_eq!(
            pairing_error(DevicePairingResultStatus::AuthenticationTimeout),
            "timeout"
        );
        assert_eq!(
            pairing_error(DevicePairingResultStatus::AuthenticationFailure),
            "cancelled"
        );
        assert_eq!(
            pairing_error(DevicePairingResultStatus::ConnectionRejected),
            "failed"
        );
        assert_eq!(
            pairing_error(DevicePairingResultStatus::NotReadyToPair),
            "not-ready"
        );
    }

    #[test]
    fn event_sink_receives_sorted_nearby_and_pairing_raw_payloads() {
        let sink = Arc::new(RecordingSink::default());
        let shared = SharedState {
            sink: sink.clone(),
            state: Mutex::new(ServiceState {
                nearby: Some(HashMap::from([
                    (
                        "2".into(),
                        BtNearbyDevice {
                            id: "2".into(),
                            name: "zulu".into(),
                            kind: "audio",
                        },
                    ),
                    (
                        "1".into(),
                        BtNearbyDevice {
                            id: "1".into(),
                            name: "Alpha".into(),
                            kind: "phone",
                        },
                    ),
                ])),
                ..ServiceState::default()
            }),
            changed: std::sync::Condvar::new(),
        };
        emit_if_active(&shared, ShellEvent::BluetoothChanged);
        emit_nearby(&shared);
        emit_pairing_request(
            &shared,
            "device-id",
            BluetoothPairingKind::Provide,
            Some("1234".into()),
        );
        let events = sink.0.lock().unwrap();
        assert_eq!(events[0].event_name(), "bluetooth-changed");
        assert!(events[0].payload().is_null());
        assert_eq!(events[1].event_name(), "bluetooth-nearby");
        let nearby = events[1].payload();
        let nearby = nearby.as_array().unwrap();
        assert_eq!(nearby.len(), 2);
        assert_eq!(nearby[0]["id"].as_str(), Some("1"));
        assert_eq!(nearby[0]["name"].as_str(), Some("Alpha"));
        assert_eq!(nearby[0]["kind"].as_str(), Some("phone"));
        assert_eq!(nearby[1]["id"].as_str(), Some("2"));
        assert_eq!(nearby[1]["name"].as_str(), Some("zulu"));
        assert_eq!(nearby[1]["kind"].as_str(), Some("audio"));
        assert_eq!(events[2].event_name(), "bluetooth-pairing-request");
        let pairing = events[2].payload();
        assert_eq!(pairing["id"].as_str(), Some("device-id"));
        assert_eq!(pairing["kind"].as_str(), Some("provide"));
        assert_eq!(pairing["pin"].as_str(), Some("1234"));
    }

    #[test]
    fn stop_releases_pending_pair_and_waits_for_active_work() {
        let service = Arc::new(BluetoothService::new(Arc::new(RecordingSink::default())));
        let callback = super::begin_callback(&service.shared);
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        super::lock(&service.shared.state).pending_pairing = Some(answer_tx);

        let stopping_service = Arc::clone(&service);
        let (stop_started_tx, stop_started_rx) = std::sync::mpsc::channel();
        let (stop_done_tx, stop_done_rx) = std::sync::mpsc::channel();
        let stop = std::thread::spawn(move || {
            stop_started_tx.send(()).unwrap();
            let result = stopping_service.stop();
            stop_done_tx.send(result).unwrap();
        });
        stop_started_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            answer_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap(),
            None
        );
        assert!(stop_done_rx
            .recv_timeout(std::time::Duration::from_millis(25))
            .is_err());
        drop(callback);
        stop_done_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
            .unwrap();
        stop.join().unwrap();
        assert_eq!(
            service.list_devices().unwrap_err(),
            "Bluetooth service is stopped"
        );
        assert!(service.stop().is_ok());
    }

    #[test]
    fn queued_pairing_slot_rechecks_stop_after_lock_wait() {
        let service = Arc::new(BluetoothService::new(Arc::new(RecordingSink::default())));
        let pairing_lock = super::lock(&service.pairing_lock);
        let queued_service = Arc::clone(&service);
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let queued = std::thread::spawn(move || {
            let _operation = super::begin_operation(&queued_service.shared).unwrap();
            waiting_tx.send(()).unwrap();
            let _pairing = super::lock(&queued_service.pairing_lock);
            super::ensure_active(&queued_service.shared)
        });
        waiting_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        super::lock(&service.shared.state).stopping = true;
        drop(pairing_lock);
        assert_eq!(
            queued.join().unwrap().unwrap_err(),
            "Bluetooth service is stopped"
        );
        super::lock(&service.shared.state).stopping = false;
    }
}
