//! Observe presence of USB interfaces and connected Bluetooth endpoints only.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use windows::core::{Interface, GUID, HSTRING};
use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
};
use windows::Foundation::{IReference, TypedEventHandler};
use windows_collections::IIterable;

const USB: &str = r#"System.Devices.InterfaceClassGuid:="{A5DCBF10-6530-11D2-901F-00C04FB951ED}" AND System.Devices.InterfaceEnabled:=System.StructuredQueryType.Boolean#True"#;

#[derive(Default)]
struct Devices {
    ready: [bool; 3],
    // A single physical device can expose multiple interfaces or Bluetooth transports.
    entries: HashMap<(usize, String), (String, String)>,
}

impl Devices {
    fn add(&mut self, stream: usize, id: String, group: String, name: String) -> Option<String> {
        let existing = self.entries.values().any(|(key, _)| *key == group);
        self.entries.insert((stream, id), (group, name.clone()));
        (self.ready[stream] && !existing).then_some(name)
    }

    fn remove(&mut self, stream: usize, id: String) -> Option<String> {
        let (group, name) = self.entries.remove(&(stream, id))?;
        (self.ready[stream] && !self.entries.values().any(|(key, _)| *key == group)).then_some(name)
    }
}

type Notify = Arc<dyn Fn(&str, &str, bool) + Send + Sync>;

pub struct DeviceMonitors(Vec<DeviceWatcher>);

impl DeviceMonitors {
    pub fn start(notify: impl Fn(&str, &str, bool) + Send + Sync + 'static) -> Self {
        let notify: Notify = Arc::new(notify);
        let devices = Arc::new(Mutex::new(Devices::default()));
        let connected = BluetoothConnectionStatus::Connected;
        let selectors = [
            Ok(HSTRING::from(USB)),
            BluetoothDevice::GetDeviceSelectorFromConnectionStatus(connected),
            BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(connected),
        ];
        let mut watchers = Vec::new();
        for (index, selector) in selectors.into_iter().enumerate() {
            match selector.and_then(|s| watch(index, &s, devices.clone(), notify.clone())) {
                Ok(watcher) => watchers.push(watcher),
                Err(err) => eprintln!("Notch device watcher {index} unavailable: {err}"),
            }
        }
        Self(watchers)
    }
}

impl Drop for DeviceMonitors {
    fn drop(&mut self) {
        for watcher in &self.0 {
            let _ = watcher.Stop();
        }
    }
}

fn watch(
    index: usize,
    selector: &HSTRING,
    devices: Arc<Mutex<Devices>>,
    notify: Notify,
) -> windows::core::Result<DeviceWatcher> {
    let (kind, source, key) = if index == 0 {
        (
            DeviceInformationKind::DeviceInterface,
            "USB",
            "System.Devices.ContainerId",
        )
    } else {
        (
            DeviceInformationKind::AssociationEndpoint,
            "Bluetooth",
            "System.Devices.Aep.ContainerId",
        )
    };
    let props: IIterable<HSTRING> = vec![HSTRING::from(key)].into();
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        selector, &props, kind,
    )?;
    let added = devices.clone();
    let connected = notify.clone();
    watcher.Added(&TypedEventHandler::new(
        move |_, info: windows::core::Ref<DeviceInformation>| {
            if let Some(info) = info.as_ref() {
                let id = info.Id()?.to_string();
                let name = info.Name().unwrap_or_default().to_string();
                let group = info
                    .Properties()
                    .and_then(|props| props.Lookup(&HSTRING::from(key)))
                    .and_then(|item| item.cast::<IReference<GUID>>())
                    .and_then(|value| value.Value())
                    .ok()
                    .filter(|guid| *guid != GUID::zeroed())
                    .map(|guid| format!("{source}:{guid:?}"))
                    .unwrap_or_else(|| id.clone());
                let change = added
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add(index, id, group, name);
                if let Some(name) = change {
                    connected(source, &name, true);
                }
            }
            Ok(())
        },
    ))?;
    let removed = devices.clone();
    watcher.Removed(&TypedEventHandler::new(
        move |_, info: windows::core::Ref<DeviceInformationUpdate>| {
            if let Some(info) = info.as_ref() {
                let change = removed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(index, info.Id()?.to_string());
                if let Some(name) = change {
                    notify(source, &name, false);
                }
            }
            Ok(())
        },
    ))?;
    watcher.Updated(&TypedEventHandler::new(|_, _| Ok(())))?;
    watcher.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
        devices.lock().unwrap_or_else(|e| e.into_inner()).ready[index] = true;
        Ok(())
    }))?;
    watcher.Start()?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_baseline_then_one_event_per_physical_device() {
        let mut devices = Devices::default();
        assert!(devices
            .add(0, "a".into(), "usb".into(), "Drive".into())
            .is_none());
        devices.ready = [true; 3];
        assert_eq!(devices.remove(0, "a".into()).as_deref(), Some("Drive"));
        assert!(devices.remove(0, "a".into()).is_none());
        assert!(devices
            .add(1, "b".into(), "bt".into(), "Headset".into())
            .is_some());
        assert!(devices
            .add(2, "c".into(), "bt".into(), "Headset".into())
            .is_none());
        assert!(devices.remove(1, "b".into()).is_none());
        assert_eq!(devices.remove(2, "c".into()).as_deref(), Some("Headset"));
    }
}
