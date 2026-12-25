//! Runs blocking Windows system controls off the Dock UI thread.

use crate::audio::{try_get_master_volume, try_set_master_volume};
use crate::bluetooth::{BluetoothService, BtDevice};
use crate::brightness::{try_get_brightness, try_set_brightness};
use crate::power_plans::{list_power_plans, set_active_power_plan, PowerPlan};
use crate::radio::{get_radio_state_sync, set_radio_state_sync};
use crate::system_metrics::{read_battery_status, BatteryMetrics};
use crate::wifi::{self, WifiNotificationWatcher};
use ethra_core::events::{EventSink, EventSinkError, ShellEvent};
use ethra_core::wifi::WifiNetworkList;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Devices::Radios::RadioKind;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickTab {
    Bluetooth,
    Wifi,
    Battery,
    Control,
    Calendar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAction {
    Connect,
    Disconnect,
    Forget,
}

impl DeviceAction {
    fn applicable(self, connected: bool) -> bool {
        match self {
            Self::Connect => !connected,
            Self::Disconnect => connected,
            Self::Forget => true,
        }
    }
}

pub enum QuickCommand {
    SetTab(Option<QuickTab>),
    WifiToggle,
    WifiScan,
    WifiAction(String, DeviceAction),
    BluetoothToggle,
    BluetoothAction(String, DeviceAction),
    SetPowerPlan(String),
    SetVolume(i32),
    SetBrightness(i32),
}

#[derive(Default)]
pub struct QuickSnapshot {
    pub tab: Option<QuickTab>,
    pub battery: BatteryMetrics,
    pub wifi_enabled: bool,
    pub bluetooth_enabled: bool,
    pub wifi_name: Option<String>,
    pub wifi_networks: Option<Result<WifiNetworkList, String>>,
    pub bluetooth_devices: Option<Result<Vec<BtDevice>, String>>,
    pub power_plans: Option<Result<Vec<PowerPlan>, String>>,
    pub volume: Option<i32>,
    pub brightness: Option<i32>,
}

#[derive(Default)]
struct TabRequest {
    tab: Option<QuickTab>,
    generation: u64,
    snapshot: Option<QuickSnapshot>,
}

impl TabRequest {
    fn select(&mut self, tab: Option<QuickTab>) {
        self.tab = tab;
        self.generation = self.generation.wrapping_add(1);
        self.snapshot = None;
    }

    fn publish(&mut self, generation: u64, snapshot: QuickSnapshot) {
        // A close and reopen can target the same tab while Windows is still scanning.
        if generation == self.generation {
            self.snapshot = Some(snapshot);
        }
    }
}

#[derive(Default)]
struct WorkerState {
    request: Mutex<TabRequest>,
    tab_wakeup_queued: AtomicBool,
    error: Mutex<Option<String>>,
    busy: AtomicBool,
    shutting_down: AtomicBool,
}

pub struct DockQuickSystem {
    commands: Option<SyncSender<QuickCommand>>,
    state: Arc<WorkerState>,
    worker: Option<JoinHandle<()>>,
}

impl DockQuickSystem {
    pub fn start() -> io::Result<Self> {
        let (commands, receiver) = mpsc::sync_channel(16);
        let state = Arc::new(WorkerState::default());
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("dock-quick-system".into())
            .spawn(move || run(receiver, &worker_state))?;
        Ok(Self {
            commands: Some(commands),
            state,
            worker: Some(worker),
        })
    }

    pub fn send(&self, command: QuickCommand) -> Result<(), String> {
        let commands = self
            .commands
            .as_ref()
            .ok_or("Windows controls are closed")?;
        if let QuickCommand::SetTab(tab) = command {
            self.state
                .request
                .lock()
                .map_err(|_| "Windows controls are unavailable")?
                .select(tab);
            if self.state.tab_wakeup_queued.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            return match commands.try_send(command) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.state.tab_wakeup_queued.store(false, Ordering::Release);
                    // A full queue already wakes the worker, which samples the latest tab.
                    match error {
                        mpsc::TrySendError::Full(_) => Ok(()),
                        mpsc::TrySendError::Disconnected(_) => {
                            Err("Windows controls are unavailable".into())
                        }
                    }
                }
            };
        }
        commands.try_send(command).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "Windows controls are busy".into(),
            mpsc::TrySendError::Disconnected(_) => "Windows controls are unavailable".into(),
        })
    }

    pub fn take_snapshot(&self) -> Option<QuickSnapshot> {
        self.state.request.lock().ok()?.snapshot.take()
    }

    pub fn take_error(&self) -> Option<String> {
        self.state.error.lock().ok()?.take()
    }

    pub fn is_busy(&self) -> bool {
        self.state.busy.load(Ordering::Acquire)
    }
}

impl Drop for DockQuickSystem {
    fn drop(&mut self) {
        self.state.shutting_down.store(true, Ordering::Release);
        drop(self.commands.take());
        // A native WLAN connection already in flight has a bounded timeout.
        // Drop this owner after restoring the native taskbar.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// The Dock samples state while a tab is open. The WLAN watcher still receives
// native completion callbacks for connect(), independently of this sink.
struct PollingSink;

impl EventSink for PollingSink {
    fn emit(&self, _: ShellEvent) -> Result<(), EventSinkError> {
        Ok(())
    }
}

struct WindowsControls {
    tab: Option<QuickTab>,
    bluetooth: BluetoothService,
    wifi_watcher: Option<WifiNotificationWatcher>,
}

fn run(commands: Receiver<QuickCommand>, state: &WorkerState) {
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        if let Ok(mut slot) = state.error.lock() {
            *slot = Some(format!("Couldn't initialize Windows controls: {error}"));
        }
        return;
    }
    {
        let mut controls = WindowsControls {
            tab: None,
            bluetooth: BluetoothService::new(Arc::new(PollingSink)),
            wifi_watcher: None,
        };
        while !state.shutting_down.load(Ordering::Acquire) {
            let generation = {
                let Ok(request) = state.request.lock() else {
                    break;
                };
                controls.tab = request.tab;
                request.generation
            };
            let snapshot = controls.snapshot();
            if let Ok(mut request) = state.request.lock() {
                request.publish(generation, snapshot);
            }
            let delay = match controls.tab {
                Some(QuickTab::Control) => Duration::from_secs(1),
                Some(QuickTab::Bluetooth | QuickTab::Wifi | QuickTab::Battery) => {
                    Duration::from_secs(3)
                }
                None | Some(QuickTab::Calendar) => Duration::from_secs(8),
            };
            let command = match commands.recv_timeout(delay) {
                Ok(command) if !state.shutting_down.load(Ordering::Acquire) => command,
                Err(RecvTimeoutError::Timeout) => continue,
                _ => break,
            };
            if matches!(command, QuickCommand::SetTab(_)) {
                state.tab_wakeup_queued.store(false, Ordering::Release);
                continue;
            }
            state.busy.store(true, Ordering::Release);
            let result = controls.apply(command);
            state.busy.store(false, Ordering::Release);
            if let Err(error) = result {
                if let Ok(mut slot) = state.error.lock() {
                    *slot = Some(error);
                }
            }
        }
    }
    unsafe { CoUninitialize() };
}

impl WindowsControls {
    fn snapshot(&self) -> QuickSnapshot {
        let wifi_enabled = radio_enabled(RadioKind::WiFi).unwrap_or(false);
        let bluetooth_enabled = radio_enabled(RadioKind::Bluetooth).unwrap_or(false);
        QuickSnapshot {
            tab: self.tab,
            battery: read_battery_status(),
            wifi_enabled,
            bluetooth_enabled,
            wifi_name: (wifi_enabled
                && matches!(self.tab, Some(QuickTab::Wifi | QuickTab::Control)))
            .then(wifi::connected_ssid)
            .flatten(),
            wifi_networks: (wifi_enabled && self.tab == Some(QuickTab::Wifi))
                .then(wifi::list_networks),
            bluetooth_devices: (bluetooth_enabled && self.tab == Some(QuickTab::Bluetooth))
                .then(|| balance_nested_com(|| self.bluetooth.list_devices())),
            power_plans: (self.tab == Some(QuickTab::Battery)).then(list_power_plans),
            volume: (self.tab == Some(QuickTab::Control)).then(|| {
                (try_get_master_volume()
                    .map(|(value, _)| (value.clamp(0.0, 1.0) * 100.0).round() as i32))
                .unwrap_or(-1)
            }),
            brightness: (self.tab == Some(QuickTab::Control))
                .then(|| try_get_brightness().map(|n| n.min(100) as i32))
                .flatten(),
        }
    }

    fn apply(&mut self, command: QuickCommand) -> Result<(), String> {
        match command {
            QuickCommand::SetTab(_) => (),
            QuickCommand::WifiToggle => toggle_radio(RadioKind::WiFi)?,
            QuickCommand::WifiScan => wifi::scan()?,
            QuickCommand::WifiAction(ssid, action) => self.select_wifi(&ssid, action)?,
            QuickCommand::BluetoothToggle => toggle_radio(RadioKind::Bluetooth)?,
            QuickCommand::BluetoothAction(id, action) => self.select_bluetooth(&id, action)?,
            QuickCommand::SetPowerPlan(id) => set_active_power_plan(&id)?,
            QuickCommand::SetVolume(level) => {
                try_set_master_volume(percent(level) as f32 / 100.0)
                    .ok_or("Windows could not adjust the audio output")?;
            }
            QuickCommand::SetBrightness(level) => {
                try_set_brightness(percent(level))
                    .ok_or("Windows could not adjust display brightness")?;
            }
        }
        Ok(())
    }

    fn select_wifi(&mut self, ssid: &str, action: DeviceAction) -> Result<(), String> {
        let networks = wifi::list_networks()?;
        let network = networks
            .networks
            .iter()
            .find(|network| network.ssid == ssid);
        let Some(network) = network else {
            return Err("Wi-Fi network is no longer available".into());
        };
        if !action.applicable(network.connected) {
            return Ok(());
        }
        if action == DeviceAction::Forget {
            return wifi::forget(ssid);
        }
        if network.connected {
            return wifi::disconnect();
        }
        if !network.saved {
            return Err("Set up this network in Windows Wi-Fi settings first".into());
        }
        if self.wifi_watcher.is_none() {
            self.wifi_watcher = Some(WifiNotificationWatcher::start(Arc::new(PollingSink))?);
        }
        if let Some(watcher) = &self.wifi_watcher {
            watcher.connect(ssid, None)?;
        }
        Ok(())
    }

    fn select_bluetooth(&self, id: &str, action: DeviceAction) -> Result<(), String> {
        let devices = balance_nested_com(|| self.bluetooth.list_devices())?;
        let device = devices
            .iter()
            .find(|device| device.id == id)
            .ok_or("Bluetooth device is no longer available")?;
        if !action.applicable(device.connected) {
            return Ok(());
        }
        if action == DeviceAction::Forget {
            return balance_nested_com(|| self.bluetooth.unpair(id));
        }
        if !device.can_connect {
            return Err("This Bluetooth device cannot be connected from the Dock".into());
        }
        balance_nested_com(|| self.bluetooth.set_connected(id, !device.connected))
    }
}

#[test]
fn stale_actions_never_reverse_the_requested_state() {
    assert!(!DeviceAction::Connect.applicable(true));
    assert!(DeviceAction::Connect.applicable(false));
    assert!(!DeviceAction::Disconnect.applicable(false));
    assert!(DeviceAction::Disconnect.applicable(true));
    assert!(DeviceAction::Forget.applicable(true));
    assert!(DeviceAction::Forget.applicable(false));
}

fn percent(level: i32) -> u32 {
    level.clamp(0, 100) as u32
}

#[test]
fn control_percent_is_bounded_before_unsigned_conversion() {
    assert_eq!(percent(-1), 0);
    assert_eq!(percent(42), 42);
    assert_eq!(percent(105), 100);
}

fn radio_enabled(kind: RadioKind) -> Result<bool, String> {
    balance_nested_com(|| get_radio_state_sync(kind))
}

fn toggle_radio(kind: RadioKind) -> Result<(), String> {
    let enabled = !radio_enabled(kind)?;
    balance_nested_com(|| set_radio_state_sync(kind, enabled))?;
    if radio_enabled(kind)? != enabled {
        return Err("Windows did not change the radio state".into());
    }
    Ok(())
}

fn balance_nested_com<T>(call: impl FnOnce() -> T) -> T {
    let result = call();
    // These legacy helpers each initialize MTA once without releasing it.
    // Here the worker already owns an MTA reference, so that call succeeds
    // with S_FALSE and must still be balanced.
    unsafe { CoUninitialize() };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopened_tab_rejects_queued_and_in_flight_results() {
        let mut request = TabRequest::default();
        request.select(Some(QuickTab::Wifi));
        let old = request.generation;
        request.publish(old, QuickSnapshot::default());
        request.select(None);
        request.select(Some(QuickTab::Wifi));
        assert!(request.snapshot.is_none());
        request.publish(old, QuickSnapshot::default());
        assert!(request.snapshot.is_none());
        request.publish(request.generation, QuickSnapshot::default());
        assert!(request.snapshot.is_some());
    }

    #[test]
    fn newest_tab_is_kept_while_worker_is_busy() {
        let (commands, receiver) = mpsc::sync_channel(1);
        let system = DockQuickSystem {
            commands: Some(commands),
            state: Arc::new(WorkerState::default()),
            worker: None,
        };

        system
            .send(QuickCommand::SetTab(Some(QuickTab::Wifi)))
            .unwrap();
        system
            .send(QuickCommand::SetTab(Some(QuickTab::Battery)))
            .unwrap();
        assert!(matches!(receiver.try_recv(), Ok(QuickCommand::SetTab(_))));
        assert_eq!(
            system.state.request.lock().unwrap().tab,
            Some(QuickTab::Battery)
        );
        system
            .state
            .tab_wakeup_queued
            .store(false, Ordering::Release);

        system.send(QuickCommand::SetVolume(42)).unwrap();
        system.send(QuickCommand::SetTab(None)).unwrap();
        assert!(matches!(
            receiver.try_recv(),
            Ok(QuickCommand::SetVolume(42))
        ));
        assert_eq!(system.state.request.lock().unwrap().tab, None);
    }
}
