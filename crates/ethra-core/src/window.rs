use serde::{Deserialize, Serialize};

use crate::types::ScreenRect;

/// Host-independent identifier for an app window.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WindowId(String);

impl WindowId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for WindowId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for WindowId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowControlError {
    NotFound(WindowId),
    Unsupported(&'static str),
    Failed(String),
}

impl std::fmt::Display for WindowControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(window) => {
                write!(formatter, "window '{}' was not found", window.as_str())
            }
            Self::Unsupported(operation) => {
                write!(formatter, "window operation '{operation}' is unsupported")
            }
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for WindowControlError {}

/// Host-independent window operations needed by migrated core domains.
pub trait WindowController: Send + Sync {
    fn get_rect(&self, window: &WindowId) -> Result<ScreenRect, WindowControlError>;
    fn set_rect(&self, window: &WindowId, rect: ScreenRect) -> Result<(), WindowControlError>;
    fn show(&self, window: &WindowId) -> Result<(), WindowControlError>;
    fn hide(&self, window: &WindowId) -> Result<(), WindowControlError>;
    fn set_click_through(&self, window: &WindowId, enabled: bool)
        -> Result<(), WindowControlError>;

    /// Returns the native HWND value when this host window has one.
    fn hwnd(&self, window: &WindowId) -> Result<Option<isize>, WindowControlError>;

    /// Returns the scale factor for the monitor containing this window.
    fn monitor_scale_factor(&self, window: &WindowId) -> Result<f64, WindowControlError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_id_round_trips_through_serde() {
        let id = WindowId::from("overlay");
        let encoded = serde_json::to_string(&id).unwrap();
        assert_eq!(encoded, "\"overlay\"");
        assert_eq!(serde_json::from_str::<WindowId>(&encoded).unwrap(), id);
    }

    #[test]
    fn window_controller_contract_is_implementable_and_explicit() {
        struct TestController;

        impl WindowController for TestController {
            fn get_rect(&self, _: &WindowId) -> Result<ScreenRect, WindowControlError> {
                Ok(ScreenRect::default())
            }
            fn set_rect(&self, _: &WindowId, _: ScreenRect) -> Result<(), WindowControlError> {
                Ok(())
            }
            fn show(&self, _: &WindowId) -> Result<(), WindowControlError> {
                Ok(())
            }
            fn hide(&self, _: &WindowId) -> Result<(), WindowControlError> {
                Ok(())
            }
            fn set_click_through(&self, _: &WindowId, _: bool) -> Result<(), WindowControlError> {
                Ok(())
            }
            fn hwnd(&self, _: &WindowId) -> Result<Option<isize>, WindowControlError> {
                Ok(None)
            }
            fn monitor_scale_factor(&self, _: &WindowId) -> Result<f64, WindowControlError> {
                Ok(1.0)
            }
        }

        let controller: &dyn WindowController = &TestController;
        assert_eq!(controller.hwnd(&WindowId::from("overlay")), Ok(None));
        assert_eq!(
            controller.monitor_scale_factor(&WindowId::from("overlay")),
            Ok(1.0)
        );
    }
}
