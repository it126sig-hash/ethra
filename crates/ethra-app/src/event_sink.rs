use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use ethra_core::events::{EventSink, EventSinkError, ShellEvent};

type EventHandler = Arc<dyn Fn(serde_json::Value) + Send + Sync + 'static>;
type EventLoopCallback = Box<dyn FnOnce() + Send + 'static>;
type EventEnqueuer = Arc<dyn Fn(EventLoopCallback) -> Result<(), String> + Send + Sync + 'static>;

/// What the host does when an event arrives before its domain bridge is wired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnregisteredEventBehavior {
    Ignore,
    Log,
}

/// Registerable host-side router. Its dispatcher is called by `SlintEventSink`
/// from Slint's UI event loop; registered handlers receive the raw event payload.
#[derive(Clone)]
pub struct SlintEventRouter {
    handlers: Arc<RwLock<HashMap<String, EventHandler>>>,
    unregistered: UnregisteredEventBehavior,
}

impl SlintEventRouter {
    pub fn new(unregistered: UnregisteredEventBehavior) -> Self {
        Self {
            handlers: Arc::new(RwLock::new(HashMap::new())),
            unregistered,
        }
    }

    pub fn register(
        &self,
        event_name: impl Into<String>,
        handler: impl Fn(serde_json::Value) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let event_name = event_name.into();
        if event_name.trim().is_empty() {
            return Err("event name cannot be empty".into());
        }
        let mut handlers = self
            .handlers
            .write()
            .map_err(|_| "event router lock is poisoned".to_string())?;
        if handlers.contains_key(&event_name) {
            return Err(format!("event handler already registered: {event_name}"));
        }
        handlers.insert(event_name, Arc::new(handler));
        Ok(())
    }

    pub fn dispatch(&self, event_name: String, payload: serde_json::Value) {
        let handler = self
            .handlers
            .read()
            .ok()
            .and_then(|handlers| handlers.get(&event_name).cloned());
        if let Some(handler) = handler {
            handler(payload);
            return;
        }

        if self.unregistered == UnregisteredEventBehavior::Log {
            eprintln!("No Slint event handler registered for {event_name}: {payload}");
        }
    }
}

/// Publishes typed core events on Slint's UI event loop.
///
/// The injected dispatcher runs on the UI thread and can forward events to the
/// active Slint component or host-side domain bridge.
pub struct SlintEventSink {
    dispatcher: Arc<dyn Fn(String, serde_json::Value) + Send + Sync + 'static>,
    enqueue: EventEnqueuer,
}

impl SlintEventSink {
    pub fn new(dispatcher: impl Fn(String, serde_json::Value) + Send + Sync + 'static) -> Self {
        Self::with_enqueuer(dispatcher, |callback| {
            slint::invoke_from_event_loop(callback).map_err(|error| error.to_string())
        })
    }

    fn with_enqueuer(
        dispatcher: impl Fn(String, serde_json::Value) + Send + Sync + 'static,
        enqueue: impl Fn(EventLoopCallback) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
            enqueue: Arc::new(enqueue),
        }
    }
}

impl EventSink for SlintEventSink {
    fn emit(&self, event: ShellEvent) -> Result<(), EventSinkError> {
        let name = event.event_name().to_owned();
        let payload = event.payload();
        let dispatcher = Arc::clone(&self.dispatcher);
        let callback = Box::new(move || dispatcher(name, payload));

        (self.enqueue)(callback).map_err(EventSinkError::new)
    }
}

#[cfg(test)]
mod tests {
    use super::{SlintEventRouter, SlintEventSink, UnregisteredEventBehavior};
    use ethra_core::events::{EventSink, ShellEvent};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn sink_routes_event_name_and_raw_payload_to_registered_handler() {
        let router = SlintEventRouter::new(UnregisteredEventBehavior::Ignore);
        let (sender, receiver) = mpsc::channel();
        router
            .register("dock-overlap", move |payload| sender.send(payload).unwrap())
            .unwrap();
        let dispatch_router = router.clone();
        let sink = SlintEventSink::with_enqueuer(
            move |event_name, payload| dispatch_router.dispatch(event_name, payload),
            |callback| {
                callback();
                Ok(())
            },
        );

        sink.emit(ShellEvent::DockOverlap(false)).unwrap();

        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
            serde_json::json!(false)
        );
    }

    #[test]
    fn sink_dispatches_on_the_slint_event_loop_thread() {
        i_slint_backend_testing::init_integration_test_with_system_time();

        let router = SlintEventRouter::new(UnregisteredEventBehavior::Ignore);
        let (callback_sender, callback_receiver) = mpsc::channel();
        router
            .register("dock-overlap", move |payload| {
                callback_sender
                    .send((std::thread::current().id(), payload))
                    .unwrap();
                slint::quit_event_loop().unwrap();
            })
            .unwrap();

        let dispatch_router = router.clone();
        let sink = std::sync::Arc::new(SlintEventSink::new(move |event_name, payload| {
            dispatch_router.dispatch(event_name, payload)
        }));
        let ui_thread = std::thread::current().id();
        let (start_sender, start_receiver) = mpsc::channel();
        let (emit_sender, emit_receiver) = mpsc::channel();
        let worker_sink = std::sync::Arc::clone(&sink);
        let worker = std::thread::spawn(move || {
            start_receiver.recv().unwrap();
            let result = worker_sink
                .emit(ShellEvent::DockOverlap(false))
                .map_err(|error| error.message);
            if result.is_err() {
                slint::quit_event_loop().unwrap();
            }
            emit_sender.send(result).unwrap();
        });

        start_sender.send(()).unwrap();
        slint::run_event_loop().unwrap();
        worker.join().unwrap();

        assert_eq!(emit_receiver.recv().unwrap(), Ok(()));
        let (callback_thread, payload) = callback_receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(callback_thread, ui_thread);
        assert_eq!(payload, serde_json::json!(false));
    }

    #[test]
    fn sink_returns_event_loop_enqueue_errors() {
        let sink = SlintEventSink::with_enqueuer(
            |_, _| unreachable!("dispatcher must not run when enqueue fails"),
            |_| Err("event loop is stopped".to_string()),
        );

        let error = sink.emit(ShellEvent::DockOverlap(true)).unwrap_err();
        assert_eq!(error.message, "event loop is stopped");
    }

    #[test]
    fn router_rejects_duplicate_handlers() {
        let router = SlintEventRouter::new(UnregisteredEventBehavior::Log);
        router.register("windows-changed", |_| {}).unwrap();

        assert!(router.register("windows-changed", |_| {}).is_err());
    }
}
