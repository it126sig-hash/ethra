use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AudioSessionInfo {
    pub pid: u32,
    pub name: String,
    pub process_path: Option<String>,
    pub volume: f32,
    pub is_muted: bool,
}

#[cfg(test)]
mod tests {
    use super::AudioSessionInfo;

    #[test]
    fn audio_session_info_serializes_with_the_existing_field_shape() {
        let session = AudioSessionInfo {
            pid: 42,
            name: "Example Player".into(),
            process_path: Some("C:\\Apps\\player.exe".into()),
            volume: 0.75,
            is_muted: false,
        };

        assert_eq!(
            serde_json::to_value(session).unwrap(),
            serde_json::json!({
                "pid": 42,
                "name": "Example Player",
                "process_path": "C:\\Apps\\player.exe",
                "volume": 0.75,
                "is_muted": false
            })
        );
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OverlayHudEvent {
    VolumeChanged { volume: f32, is_muted: bool },
    BrightnessChanged { brightness: u32 },
}
