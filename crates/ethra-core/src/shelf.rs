use serde::Serialize;

/// Preview data shown for a shelf file or folder.
#[derive(Clone, Serialize)]
pub struct ShelfPreview {
    /// A PNG preview as a data URI.
    pub thumb: Option<String>,
    /// The opening text of a document or text file, when there is no picture.
    pub text: Option<String>,
    /// The item is a folder and should use its placeholder icon.
    pub folder: bool,
}

#[cfg(test)]
mod tests {
    use super::ShelfPreview;

    #[test]
    fn shelf_preview_keeps_all_serialized_fields_and_null_optionals() {
        let populated = ShelfPreview {
            thumb: Some("data:image/png;base64,AA==".into()),
            text: Some("Preview text".into()),
            folder: true,
        };
        assert_eq!(
            serde_json::to_value(populated).unwrap(),
            serde_json::json!({
                "thumb": "data:image/png;base64,AA==",
                "text": "Preview text",
                "folder": true
            })
        );

        let absent = ShelfPreview {
            thumb: None,
            text: None,
            folder: false,
        };
        assert_eq!(
            serde_json::to_value(absent).unwrap(),
            serde_json::json!({
                "thumb": null,
                "text": null,
                "folder": false
            })
        );
    }
}
