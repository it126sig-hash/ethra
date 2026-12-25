use crate::{EthraTheme, SettingsEntry, SettingsWindow};
use ethra_core::settings::{
    RawSettings, SettingsDocument, default_settings_path, lock_settings_file,
    read_settings_document, write_settings_document,
};
use serde_json::Value;
use slint::winit_030::WinitWindowAccessor;
use slint::{
    CloseRequestResponse, Color, ComponentHandle, ModelRc, SharedString, Timer, TimerMode,
    VecModel, Weak,
};
use std::collections::HashSet;
use std::error::Error;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tray_icon::menu::MenuEvent;

const SETTINGS_REFERENCE: &str = include_str!("../../../SETTINGS.md");
const LIFECYCLE_KEYS: [&str; 2] = ["bloom-first-run", "bloom-app-version"];
const MAX_SETTINGS_IMPORT_BYTES: u64 = 1024 * 1024;
#[path = "settings_updates.rs"]
mod settings_updates;

#[derive(Clone, Debug, PartialEq)]
struct SettingDescriptor {
    key: String,
    category: String,
    default_value: String,
    label: String,
    description: String,
    kind: String,
    options: Vec<String>,
    decimals: usize,
    minimum: f32,
    maximum: f32,
    step: f32,
}

fn parse_setting_catalog(markdown: &str) -> Vec<SettingDescriptor> {
    let mut category_heading = String::new();
    let mut inside_keys = false;
    let mut descriptors = Vec::new();

    for line in markdown.lines().map(str::trim) {
        if let Some(heading) = line.strip_prefix("### ") {
            category_heading = heading.trim().to_string();
            continue;
        }
        if line.starts_with("## ") {
            inside_keys = line == "## Settings Keys";
            category_heading.clear();
            continue;
        }
        if !inside_keys || !line.starts_with('|') {
            continue;
        }

        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 4 || !cells[0].contains("bloom-") {
            continue;
        }
        let key = cells[0].trim_matches('`').trim().to_string();
        if !key.starts_with("bloom-") || key == "bloom-" {
            continue;
        }

        let type_description = cells[1];
        let default_cell = cells[2];
        let lower_type = type_description.to_ascii_lowercase();
        let lower_default = default_cell.to_ascii_lowercase();
        if lower_type.contains("deprecated")
            || lower_default.contains("deprecated")
            || category_heading.to_ascii_lowercase().contains("deprecated")
            || category_heading.to_ascii_lowercase().contains("internal")
        {
            continue;
        }

        let default_value = default_cell
            .trim_matches('`')
            .trim_matches('"')
            .trim()
            .to_string();
        let option_values = quoted_values(type_description);
        let is_boolean = matches!(default_value.as_str(), "true" | "false")
            || (lower_type.contains("true") && lower_type.contains("false"));
        let is_number = default_value.parse::<f32>().is_ok();
        let kind = if is_boolean {
            "toggle"
        } else if is_number {
            "number"
        } else if option_values.len() > 1 {
            "select"
        } else {
            "text"
        }
        .to_string();

        let numbers = number_tokens(type_description);
        let description_numbers = number_tokens(cells[3]);
        let range = if numbers.len() >= 2 {
            Some((numbers[0], numbers[1]))
        } else if description_numbers.len() >= 2 {
            Some((description_numbers[0], description_numbers[1]))
        } else {
            None
        };
        let (minimum, maximum) = range.unwrap_or_else(|| {
            if let Ok(value) = default_value.parse::<f32>() {
                if value < 0.0 {
                    (value.min(-100.0), 100.0)
                } else {
                    (0.0, value.max(100.0))
                }
            } else {
                (0.0, 100.0)
            }
        });
        let decimals = decimal_places(&default_value);
        let step = if cells[3].to_ascii_lowercase().contains("step 5") {
            5.0
        } else if decimals > 0 {
            10_f32.powi(-(decimals.min(4) as i32))
        } else {
            1.0
        };

        descriptors.push(SettingDescriptor {
            key: key.clone(),
            category: category_for(&category_heading, &key),
            default_value,
            label: humanize_key(&key),
            description: clean_markdown(cells[3]),
            kind,
            options: option_values,
            decimals,
            minimum,
            maximum: maximum.max(minimum + 1.0),
            step,
        });
    }

    descriptors
}

fn category_for(heading: &str, key: &str) -> String {
    if key == "bloom-auto-update" {
        return "about".to_string();
    }

    match heading.to_ascii_lowercase().as_str() {
        "dock" => "dock",
        "notch" | "weather" | "shelf" | "music & status (legacy / deprecated)" => "notch",
        "overlays" => "overlays",
        "appearance" => "appearance",
        "system" => "general",
        _ if key.starts_with("bloom-dock") => "dock",
        _ if key.starts_with("bloom-notch-")
            || key.starts_with("bloom-weather-")
            || key.starts_with("bloom-shelf-") =>
        {
            "notch"
        }
        _ if key.starts_with("bloom-overlay-")
            || key.starts_with("bloom-volume-")
            || key.starts_with("bloom-brightness-")
            || key.starts_with("bloom-alttab-") =>
        {
            "overlays"
        }
        _ if key.starts_with("bloom-theme-") || key.contains("shadow") => "appearance",
        _ => "general",
    }
    .to_string()
}

fn quoted_values(value: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut quoted = false;
    let mut current = String::new();
    for character in value.chars() {
        if character == '"' {
            if quoted {
                if !current.is_empty() && !values.contains(&current) {
                    values.push(current.clone());
                }
                current.clear();
            }
            quoted = !quoted;
        } else if quoted {
            current.push(character);
        }
    }
    values
}

fn number_tokens(value: &str) -> Vec<f32> {
    let mut numbers = Vec::new();
    let mut current = String::new();
    for character in value.chars().chain(std::iter::once(' ')) {
        if character.is_ascii_digit()
            || (character == '.' && !current.contains('.'))
            || (character == '-' && current.is_empty())
        {
            current.push(character);
        } else if !current.is_empty() {
            if let Ok(number) = current.parse() {
                numbers.push(number);
            }
            current.clear();
        }
    }
    numbers
}

fn decimal_places(value: &str) -> usize {
    value
        .split_once('.')
        .map(|(_, decimals)| decimals.len().min(4))
        .unwrap_or(0)
}

fn clean_markdown(value: &str) -> String {
    value
        .replace("**", "")
        .replace(['`', '*'], "")
        .trim()
        .to_string()
}

fn humanize_key(key: &str) -> String {
    let mut label = key.strip_prefix("bloom-").unwrap_or(key).replace('-', " ");
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label
}

fn settings_entries(
    descriptors: &[SettingDescriptor],
    raw_settings: &RawSettings,
) -> Vec<SettingsEntry> {
    let known_keys: HashSet<&str> = descriptors
        .iter()
        .map(|descriptor| descriptor.key.as_str())
        .collect();
    let mut entries: Vec<_> = descriptors
        .iter()
        .map(|descriptor| {
            let value = raw_settings
                .get(&descriptor.key)
                .unwrap_or(&descriptor.default_value);
            make_entry(descriptor, value)
        })
        .collect();

    for (key, value) in raw_settings {
        if known_keys.contains(key.as_str()) || LIFECYCLE_KEYS.contains(&key.as_str()) {
            continue;
        }
        let descriptor = SettingDescriptor {
            key: key.clone(),
            category: category_for("", key),
            default_value: String::new(),
            label: humanize_key(key),
            description: "Unlisted compatibility setting; preserved as a string value.".into(),
            kind: if matches!(value.as_str(), "true" | "false") {
                "toggle"
            } else if value.parse::<f32>().is_ok() {
                "number"
            } else {
                "text"
            }
            .into(),
            options: Vec::new(),
            decimals: decimal_places(value),
            minimum: 0.0,
            maximum: 100.0,
            step: 1.0,
        };
        entries.push(make_entry(&descriptor, value));
    }
    entries
}

fn display_settings(document: &SettingsDocument) -> RawSettings {
    document
        .iter()
        .filter(|(key, _)| key.starts_with("bloom-") && !LIFECYCLE_KEYS.contains(&key.as_str()))
        .filter_map(|(key, value)| {
            let value = match value {
                Value::String(value) => value.clone(),
                Value::Bool(value) => value.to_string(),
                Value::Number(value) => value.to_string(),
                Value::Null | Value::Array(_) | Value::Object(_) => return None,
            };
            Some((key.clone(), value))
        })
        .collect()
}

fn read_document(path: &Path) -> io::Result<SettingsDocument> {
    read_settings_document(path)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

fn parse_import_document(content: &str) -> io::Result<SettingsDocument> {
    serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn ensure_import_size(size: u64) -> io::Result<()> {
    if size > MAX_SETTINGS_IMPORT_BYTES {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Settings file exceeds the 1 MiB import limit",
        ))
    } else {
        Ok(())
    }
}

fn read_import_document(path: &Path) -> io::Result<SettingsDocument> {
    let file = std::fs::File::open(path)?;
    ensure_import_size(file.metadata()?.len())?;

    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SETTINGS_IMPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Settings file exceeds the 1 MiB import limit",
        ));
    }

    let content = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    parse_import_document(&content)
}

fn set_status(ui: &SettingsWindow, message: impl Into<SharedString>) {
    ui.set_status_text(message.into());
}

fn export_settings(ui: &SettingsWindow, settings_path: &Path) {
    let Some(destination) = rfd::FileDialog::new()
        .add_filter("JSON", &["json"])
        .set_file_name("bloom-settings.json")
        .save_file()
    else {
        set_status(ui, "Export canceled.");
        return;
    };

    let result = (|| {
        let _file_guard = lock_settings_file(settings_path)?;
        let document = read_document(settings_path)?;
        let content = serde_json::to_vec_pretty(&document)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        std::fs::write(destination, content)
    })();

    match result {
        Ok(()) => set_status(ui, "Settings exported."),
        Err(error) => set_status(ui, format!("Export failed: {error}")),
    }
}

fn import_settings(ui: &SettingsWindow, settings_path: &Path, descriptors: &[SettingDescriptor]) {
    let Some(source) = rfd::FileDialog::new()
        .add_filter("JSON", &["json"])
        .pick_file()
    else {
        set_status(ui, "Import canceled.");
        return;
    };

    let result = (|| {
        let imported = read_import_document(&source)?;
        let _file_guard = lock_settings_file(settings_path)?;
        write_settings_document(settings_path, &imported)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    })();

    match result {
        Ok(()) => match refresh_entries(ui, settings_path, descriptors) {
            Ok(()) => set_status(ui, "Settings imported."),
            Err(error) => set_status(ui, format!("Settings imported, but reload failed: {error}")),
        },
        Err(error) => set_status(ui, format!("Import failed: {error}")),
    }
}

fn update_document<F>(path: &Path, update: F) -> io::Result<SettingsDocument>
where
    F: FnOnce(&mut SettingsDocument),
{
    let _file_guard = lock_settings_file(path)?;
    let mut document = read_document(path)?;
    update(&mut document);
    write_settings_document(path, &document)?;
    Ok(document)
}

fn set_document_string(document: &mut SettingsDocument, key: &str, value: String) {
    document.insert(key.to_string(), Value::String(value));
}

fn reset_document(document: &mut SettingsDocument) {
    document.retain(|key, _| !key.starts_with("bloom-") || LIFECYCLE_KEYS.contains(&key.as_str()));
}

fn make_entry(descriptor: &SettingDescriptor, value: &str) -> SettingsEntry {
    // Unknown or missing values keep the historical default, matching the launcher.
    let value = if descriptor.key == super::renderer::MODE_KEY {
        super::renderer::RendererMode::from_setting(Some(value)).setting()
    } else {
        value
    };
    let option_labels = descriptor.options.iter().map(|option| {
        if descriptor.key == super::renderer::MODE_KEY {
            super::renderer::RendererMode::parse(option)
                .map(|mode| SharedString::from(mode.label()))
                .unwrap_or_else(|| SharedString::from(option.as_str()))
        } else {
            SharedString::from(option.as_str())
        }
    }).collect::<Vec<_>>();
    let options = descriptor
        .options
        .iter()
        .cloned()
        .map(SharedString::from)
        .collect::<Vec<_>>();
    let selected_index = descriptor
        .options
        .iter()
        .position(|option| option == value)
        .map(|index| index as i32)
        .unwrap_or(0);

    SettingsEntry {
        category: SharedString::from(descriptor.category.as_str()),
        key: SharedString::from(descriptor.key.as_str()),
        label: SharedString::from(descriptor.label.as_str()),
        description: SharedString::from(descriptor.description.as_str()),
        kind: SharedString::from(descriptor.kind.as_str()),
        value: SharedString::from(value),
        options: ModelRc::from(Rc::new(VecModel::from(options))),
        option_labels: ModelRc::from(Rc::new(VecModel::from(option_labels))),
        number_value: value.parse::<f32>().unwrap_or(0.0),
        minimum: descriptor.minimum,
        maximum: descriptor.maximum,
        step: descriptor.step,
        decimals: descriptor.decimals as i32,
        selected_index,
    }
}

fn refresh_entries(
    ui: &SettingsWindow,
    path: &Path,
    descriptors: &[SettingDescriptor],
) -> io::Result<()> {
    let document = read_document(path)?;
    apply_theme(ui, &document);
    let raw_settings = display_settings(&document);
    let entries = settings_entries(descriptors, &raw_settings);
    ui.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
    Ok(())
}

fn save_setting(
    ui: &SettingsWindow,
    path: &Path,
    descriptors: &[SettingDescriptor],
    key: &str,
    value: String,
) {
    if key == super::renderer::MODE_KEY && super::renderer::RendererMode::parse(&value).is_none() {
        set_status(ui, "Unsupported renderer mode.");
        return;
    }
    match update_document(path, |document| {
        set_document_string(document, key, value);
    }) {
        Ok(document) => {
            apply_theme(ui, &document);
            let entries = settings_entries(descriptors, &display_settings(&document));
            ui.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
            set_status(ui, if key == super::renderer::MODE_KEY {
                "Renderer saved. Quit Ethra and reopen it to apply."
            } else {
                "Setting saved."
            });
        }
        Err(error) => {
            eprintln!("Settings save failed for {key}: {error}");
            set_status(ui, format!("Save failed: {error}"));
        }
    }
}

fn save_number(
    ui: &SettingsWindow,
    path: &Path,
    descriptors: &[SettingDescriptor],
    key: &str,
    value: f32,
) {
    let decimals = descriptors
        .iter()
        .find(|descriptor| descriptor.key == key)
        .map(|descriptor| descriptor.decimals)
        .unwrap_or(0);
    let saved_value = if decimals == 0 {
        format!("{value:.0}")
    } else {
        format!("{value:.decimals$}")
    };
    save_setting(ui, path, descriptors, key, saved_value);
}

fn reset_settings(ui: &SettingsWindow, path: &Path, descriptors: &[SettingDescriptor]) {
    match update_document(path, reset_document) {
        Ok(document) => {
            apply_theme(ui, &document);
            let entries = settings_entries(descriptors, &display_settings(&document));
            ui.set_entries(ModelRc::from(Rc::new(VecModel::from(entries))));
            set_status(ui, "Settings reset to defaults.");
        }
        Err(error) => {
            eprintln!("Settings reset failed: {error}");
            set_status(ui, format!("Reset failed: {error}"));
        }
    }
}

fn settings_path() -> io::Result<PathBuf> {
    default_settings_path()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
}

fn document_setting(document: &SettingsDocument, key: &str) -> Option<String> {
    document.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    })
}

pub(crate) fn parse_hex_color(value: &str) -> Option<Color> {
    let hex = value.trim().strip_prefix('#')?;
    let bytes = hex.as_bytes();
    if bytes.len() != 6 {
        return None;
    }
    let red = u8::from_str_radix(std::str::from_utf8(&bytes[0..2]).ok()?, 16).ok()?;
    let green = u8::from_str_radix(std::str::from_utf8(&bytes[2..4]).ok()?, 16).ok()?;
    let blue = u8::from_str_radix(std::str::from_utf8(&bytes[4..6]).ok()?, 16).ok()?;
    Some(Color::from_rgb_u8(red, green, blue))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HslColor {
    hue: f32,
    saturation: f32,
    lightness: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct ThemePalette {
    pub(crate) dark_mode: bool,
    pub(crate) accent: Color,
    pub(crate) scale: f32,
    pub(crate) surface_bg: Color,
    pub(crate) surface_border: Color,
    pub(crate) group_bg: Color,
    pub(crate) group_bg_hover: Color,
    pub(crate) item_selected_bg: Color,
    pub(crate) item_selected_border: Color,
    pub(crate) text_primary: Color,
    pub(crate) text_secondary: Color,
    pub(crate) text_muted: Color,
    pub(crate) settings_sidebar_bg: Color,
    pub(crate) settings_card_bg: Color,
    pub(crate) settings_card_border: Color,
    pub(crate) settings_control_bg: Color,
    pub(crate) settings_control_border: Color,
    pub(crate) badge_bg: Color,
}

#[derive(Clone, Copy)]
pub(crate) struct ThemeSettings {
    pub(crate) mode: &'static str,
    pub(crate) custom_color: Color,
    pub(crate) system_accent: Option<Color>,
    pub(crate) accent_setting: Color,
    pub(crate) text_setting: Option<Color>,
    pub(crate) opacity: f32,
    pub(crate) saturation: f32,
    pub(crate) brightness: f32,
    pub(crate) scale: f32,
    pub(crate) performance_mode: bool,
}

fn color_to_hsl(color: Color) -> HslColor {
    let red = color.red() as f32 / 255.0;
    let green = color.green() as f32 / 255.0;
    let blue = color.blue() as f32 / 255.0;
    let maximum = red.max(green).max(blue);
    let minimum = red.min(green).min(blue);
    let delta = maximum - minimum;
    let lightness = (maximum + minimum) / 2.0;

    let (hue, saturation) = if delta == 0.0 {
        (0.0, 0.0)
    } else {
        let saturation = if lightness > 0.5 {
            delta / (2.0 - maximum - minimum)
        } else {
            delta / (maximum + minimum)
        };
        let hue = if maximum == red {
            (green - blue) / delta + if green < blue { 6.0 } else { 0.0 }
        } else if maximum == green {
            (blue - red) / delta + 2.0
        } else {
            (red - green) / delta + 4.0
        };
        (hue * 60.0, saturation)
    };

    HslColor {
        hue: hue.round(),
        saturation,
        lightness,
    }
}

fn hsl_to_color(hue: f32, saturation: f32, lightness: f32) -> Color {
    let hue = if hue.is_finite() {
        hue.rem_euclid(360.0)
    } else {
        0.0
    };
    let saturation = if saturation.is_finite() {
        saturation.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let lightness = if lightness.is_finite() {
        lightness.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let hue_section = hue / 60.0;
    let second = chroma * (1.0 - (hue_section.rem_euclid(2.0) - 1.0).abs());
    let (red, green, blue) = match hue_section as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let match_value = lightness - chroma / 2.0;
    let channel = |value: f32| ((value + match_value) * 255.0).round() as u8;
    Color::from_rgb_u8(channel(red), channel(green), channel(blue))
}

pub(crate) fn color_with_alpha(color: Color, alpha: f32) -> Color {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    Color::from_argb_u8(
        (alpha * 255.0).round() as u8,
        color.red(),
        color.green(),
        color.blue(),
    )
}

fn setting_float(
    document: &SettingsDocument,
    key: &str,
    default: f32,
    minimum: f32,
    maximum: f32,
) -> f32 {
    document_setting(document, key)
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(default)
        .clamp(minimum, maximum)
}

pub(crate) fn theme_palette(settings: ThemeSettings) -> ThemePalette {
    let ThemeSettings {
        mode,
        custom_color,
        system_accent,
        accent_setting,
        text_setting,
        opacity,
        saturation,
        brightness,
        scale,
        performance_mode,
    } = settings;
    let mode = match mode.to_ascii_lowercase().as_str() {
        "light" => "light",
        "custom" => "custom",
        "adaptive" if system_accent.is_some() => "adaptive",
        _ => "dark",
    };
    let opacity = if performance_mode {
        0.98
    } else if opacity.is_finite() {
        opacity.clamp(0.1, 1.0)
    } else {
        0.8
    };
    let saturation = if saturation.is_finite() {
        saturation.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let brightness = if brightness.is_finite() {
        brightness.clamp(0.0, 1.0)
    } else {
        0.15
    };
    let adaptive = mode == "adaptive";
    let custom = mode == "custom" || adaptive;
    let is_light = mode == "light" || (custom && brightness > 0.55);
    let base_color = match mode {
        "light" => Color::from_rgb_u8(255, 255, 255),
        "custom" => {
            let hsl = color_to_hsl(custom_color);
            hsl_to_color(hsl.hue, saturation, brightness)
        }
        "adaptive" => {
            let hsl = color_to_hsl(system_accent.unwrap_or(custom_color));
            hsl_to_color(hsl.hue, saturation, brightness)
        }
        _ => Color::from_rgb_u8(0, 0, 0),
    };
    let base_color = if performance_mode && !custom {
        if is_light {
            Color::from_rgb_u8(245, 245, 247)
        } else {
            Color::from_rgb_u8(22, 22, 26)
        }
    } else {
        base_color
    };
    let accent = if adaptive {
        system_accent.unwrap_or(accent_setting)
    } else {
        accent_setting
    };
    let text_primary = text_setting.unwrap_or_else(|| {
        if is_light {
            Color::from_rgb_u8(28, 28, 30)
        } else {
            Color::from_rgb_u8(255, 255, 255)
        }
    });
    let text_muted = match text_setting {
        Some(color) => color_with_alpha(color, 0.65),
        None if is_light => color_with_alpha(Color::from_rgb_u8(28, 28, 30), 0.65),
        None if custom => color_with_alpha(Color::from_rgb_u8(255, 255, 255), 0.65),
        None => color_with_alpha(Color::from_rgb_u8(255, 255, 255), 0.6),
    };
    let neutral = if is_light {
        Color::from_rgb_u8(0, 0, 0)
    } else {
        Color::from_rgb_u8(255, 255, 255)
    };
    let (border_alpha, group_alpha, hover_alpha, control_alpha, control_border_alpha) = if is_light
    {
        (0.12, 0.04, 0.08, 0.08, 0.12)
    } else if custom {
        (0.12, 0.06, 0.12, 0.12, 0.22)
    } else {
        (0.1, 0.04, 0.12, 0.12, 0.14)
    };

    ThemePalette {
        dark_mode: !is_light,
        accent,
        scale: if scale.is_finite() {
            scale.clamp(0.8, 1.3)
        } else {
            1.0
        },
        surface_bg: color_with_alpha(base_color, opacity),
        surface_border: color_with_alpha(neutral, border_alpha),
        group_bg: color_with_alpha(neutral, group_alpha),
        group_bg_hover: color_with_alpha(neutral, hover_alpha),
        item_selected_bg: color_with_alpha(accent, if custom { 0.22 } else { 0.18 }),
        item_selected_border: color_with_alpha(accent, 0.44),
        text_primary,
        text_secondary: color_with_alpha(text_primary, 0.85),
        text_muted,
        settings_sidebar_bg: color_with_alpha(
            if is_light {
                Color::from_rgb_u8(240, 240, 244)
            } else {
                Color::from_rgb_u8(16, 16, 20)
            },
            opacity,
        ),
        settings_card_bg: color_with_alpha(neutral, if is_light { 0.04 } else { 0.06 }),
        settings_card_border: color_with_alpha(neutral, border_alpha),
        settings_control_bg: color_with_alpha(neutral, control_alpha),
        settings_control_border: color_with_alpha(neutral, control_border_alpha),
        badge_bg: color_with_alpha(neutral, if is_light { 0.1 } else { 0.12 }),
    }
}

pub(crate) fn read_windows_accent_color() -> Option<Color> {
    unsafe {
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_READ, REG_BINARY, REG_DWORD, RegCloseKey, RegOpenKeyExW,
            RegQueryValueExW,
        };

        let accent_key =
            windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent");
        let mut key = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, accent_key, Some(0), KEY_READ, &mut key).is_ok() {
            let mut value_type = REG_BINARY;
            let mut palette = [0u8; 32];
            let mut value_size = palette.len() as u32;
            let result = RegQueryValueExW(
                key,
                windows::core::w!("AccentPalette"),
                None,
                Some(&mut value_type),
                Some(palette.as_mut_ptr()),
                Some(&mut value_size),
            );
            let _ = RegCloseKey(key);
            if result.is_ok() && value_size >= 15 {
                return Some(Color::from_rgb_u8(palette[12], palette[13], palette[14]));
            }
        }

        let dwm_key = windows::core::w!("Software\\Microsoft\\Windows\\DWM");
        let mut key = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, dwm_key, Some(0), KEY_READ, &mut key).is_ok() {
            let mut value_type = REG_DWORD;
            let mut value = 0u32;
            let mut value_size = std::mem::size_of::<u32>() as u32;
            let result = RegQueryValueExW(
                key,
                windows::core::w!("AccentColor"),
                None,
                Some(&mut value_type),
                Some((&mut value as *mut u32).cast::<u8>()),
                Some(&mut value_size),
            );
            let _ = RegCloseKey(key);
            if result.is_ok() && value_size >= std::mem::size_of::<u32>() as u32 {
                return Some(Color::from_rgb_u8(
                    (value & 0xff) as u8,
                    ((value >> 8) & 0xff) as u8,
                    ((value >> 16) & 0xff) as u8,
                ));
            }
        }

        let mut color = 0u32;
        let mut opaque = windows::core::BOOL(0);
        windows::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut color, &mut opaque)
            .ok()
            .map(|()| {
                Color::from_rgb_u8(
                    ((color >> 16) & 0xff) as u8,
                    ((color >> 8) & 0xff) as u8,
                    (color & 0xff) as u8,
                )
            })
    }
}

fn raw_setting_float(
    settings: &RawSettings,
    key: &str,
    default: f32,
    minimum: f32,
    maximum: f32,
) -> f32 {
    settings
        .get(key)
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(default)
        .clamp(minimum, maximum)
}

pub(crate) fn theme_palette_from_raw_settings(settings: &RawSettings) -> ThemePalette {
    let mode = settings
        .get("bloom-theme-mode")
        .map(String::as_str)
        .unwrap_or("dark");
    let custom_color = settings
        .get("bloom-theme-color")
        .map(String::as_str)
        .and_then(parse_hex_color)
        .unwrap_or_else(|| Color::from_rgb_u8(0, 122, 255));
    let system_accent = mode
        .eq_ignore_ascii_case("adaptive")
        .then(read_windows_accent_color)
        .flatten();
    let accent_setting = settings
        .get("bloom-theme-accent-color")
        .or_else(|| settings.get("bloom-accent-color"))
        .map(String::as_str)
        .and_then(parse_hex_color)
        .unwrap_or_else(|| Color::from_rgb_u8(226, 134, 155));
    let text_setting = settings
        .get("bloom-theme-text-color")
        .map(String::as_str)
        .and_then(parse_hex_color);
    let opacity = raw_setting_float(settings, "bloom-theme-opacity", 0.8, 0.1, 1.0);
    let saturation = raw_setting_float(settings, "bloom-theme-saturation", 0.5, 0.0, 1.0);
    let brightness = raw_setting_float(settings, "bloom-theme-brightness", 0.15, 0.0, 1.0);
    let scale = raw_setting_float(settings, "bloom-scale", 1.0, 0.8, 1.3);
    let performance_mode = settings
        .get("bloom-performance-mode")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    theme_palette(ThemeSettings {
        mode: match mode.to_ascii_lowercase().as_str() {
            "light" => "light",
            "custom" => "custom",
            "adaptive" => "adaptive",
            _ => "dark",
        },
        custom_color,
        system_accent,
        accent_setting,
        text_setting,
        opacity,
        saturation,
        brightness,
        scale,
        performance_mode,
    })
}

pub(crate) fn apply_palette_to_theme(theme: &EthraTheme<'_>, palette: ThemePalette) {
    theme.set_dark_mode(palette.dark_mode);
    theme.set_accent(palette.accent);
    theme.set_accent_soft(color_with_alpha(palette.accent, 0.22));
    theme.set_scale(palette.scale);
    theme.set_surface_bg(palette.surface_bg);
    theme.set_surface_border(palette.surface_border);
    theme.set_group_bg(palette.group_bg);
    theme.set_group_bg_hover(palette.group_bg_hover);
    theme.set_item_selected_bg(palette.item_selected_bg);
    theme.set_item_selected_border(palette.item_selected_border);
    theme.set_text_primary(palette.text_primary);
    theme.set_text_secondary(palette.text_secondary);
    theme.set_text_muted(palette.text_muted);
    theme.set_settings_sidebar_bg(palette.settings_sidebar_bg);
    theme.set_settings_card_bg(palette.settings_card_bg);
    theme.set_settings_card_border(palette.settings_card_border);
    theme.set_settings_control_bg(palette.settings_control_bg);
    theme.set_settings_control_border(palette.settings_control_border);
    theme.set_badge_bg(palette.badge_bg);
}

fn apply_theme(window: &SettingsWindow, document: &SettingsDocument) {
    let mode = document_setting(document, "bloom-theme-mode").unwrap_or_else(|| "dark".into());
    let custom_color = document_setting(document, "bloom-theme-color")
        .as_deref()
        .and_then(parse_hex_color)
        .unwrap_or_else(|| Color::from_rgb_u8(0, 122, 255));
    let system_accent = mode
        .eq_ignore_ascii_case("adaptive")
        .then(read_windows_accent_color)
        .flatten();
    let accent_setting = document_setting(document, "bloom-theme-accent-color")
        .or_else(|| document_setting(document, "bloom-accent-color"))
        .as_deref()
        .and_then(parse_hex_color)
        .unwrap_or_else(|| Color::from_rgb_u8(226, 134, 155));
    let text_setting = document_setting(document, "bloom-theme-text-color")
        .as_deref()
        .and_then(parse_hex_color);
    let opacity = setting_float(document, "bloom-theme-opacity", 0.8, 0.1, 1.0);
    let saturation = setting_float(document, "bloom-theme-saturation", 0.5, 0.0, 1.0);
    let brightness = setting_float(document, "bloom-theme-brightness", 0.15, 0.0, 1.0);
    let scale = setting_float(document, "bloom-scale", 1.0, 0.8, 1.3);
    let performance_mode = document_setting(document, "bloom-performance-mode")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let palette = theme_palette(ThemeSettings {
        mode: match mode.to_ascii_lowercase().as_str() {
            "light" => "light",
            "custom" => "custom",
            "adaptive" => "adaptive",
            _ => "dark",
        },
        custom_color,
        system_accent,
        accent_setting,
        text_setting,
        opacity,
        saturation,
        brightness,
        scale,
        performance_mode,
    });

    let theme = window.global::<EthraTheme>();
    apply_palette_to_theme(&theme, palette);
}

fn bind_setting_changes(window: &SettingsWindow, path: &Path, descriptors: &[SettingDescriptor]) {
    let window_weak = window.as_weak();
    let path = path.to_owned();
    let descriptors = descriptors.to_vec();
    window.on_setting_changed(move |key, value| {
        if let Some(window) = window_weak.upgrade() {
            save_setting(&window, &path, &descriptors, key.as_str(), value.to_string());
        }
    });
}

pub fn run(managed: bool) -> Result<(), Box<dyn Error>> {
    let _ole_apartment = OleApartmentGuard::initialize()?;
    let path = settings_path()?;
    let descriptors = parse_setting_catalog(SETTINGS_REFERENCE);
    if descriptors.is_empty() {
        return Err("SETTINGS.md did not contain any documented settings".into());
    }

    let window = SettingsWindow::new()?;
    settings_updates::bind(&window, managed);
    refresh_entries(&window, &path, &descriptors)?;

    match ethra_win32::autostart::ethra_is_enabled() {
        Ok(enabled) => window.set_autostart_enabled(enabled),
        Err(error) => {
            window.set_autostart_enabled(false);
            set_status(&window, format!("Could not read startup setting: {error}"));
        }
    }

    let window_weak = window.as_weak();
    window.on_autostart_changed(move |enabled| {
        if let Some(window) = window_weak.upgrade() {
            match ethra_win32::autostart::set_ethra_enabled(enabled) {
                Ok(()) => {
                    window.set_autostart_enabled(enabled);
                    set_status(
                        &window,
                        if enabled {
                            "Ethra will start when you sign in."
                        } else {
                            "Ethra will no longer start when you sign in."
                        },
                    );
                }
                Err(error) => {
                    window.set_autostart_enabled(!enabled);
                    set_status(
                        &window,
                        format!("Could not change startup setting: {error}"),
                    );
                }
            }
        }
    });

    bind_setting_changes(&window, &path, &descriptors);

    let window_weak = window.as_weak();
    let path_for_number = path.clone();
    let descriptors_for_number = descriptors.clone();
    window.on_setting_number_changed(move |key, value| {
        if let Some(window) = window_weak.upgrade() {
            save_number(
                &window,
                &path_for_number,
                &descriptors_for_number,
                key.as_str(),
                value,
            );
        }
    });

    let window_weak = window.as_weak();
    let path_for_action = path.clone();
    let descriptors_for_action = descriptors.clone();
    window.on_action_requested(move |action| match action.as_str() {
        "reset" => {
            if let Some(window) = window_weak.upgrade() {
                reset_settings(&window, &path_for_action, &descriptors_for_action);
            }
        }
        "import" => {
            if let Some(window) = window_weak.upgrade() {
                import_settings(&window, &path_for_action, &descriptors_for_action);
            }
        }
        "export" => {
            if let Some(window) = window_weak.upgrade() {
                export_settings(&window, &path_for_action);
            }
        }
        "quit" => {
            let _ = slint::quit_event_loop();
        }
        _ => eprintln!("Unknown Settings action: {action}"),
    });

    let close_button_window = window.as_weak();
    window.on_close_requested(move || {
        if managed {
            let _ = slint::quit_event_loop();
            return;
        }
        if let Some(window) = close_button_window.upgrade() {
            let _ = window.window().hide();
        }
    });
    window
        .window()
        .on_close_requested(move || {
            if managed {
                let _ = slint::quit_event_loop();
            }
            CloseRequestResponse::HideWindow
        });

    let tray_window = window.as_weak();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let menu_id = event.id().as_ref().to_owned();
        let weak_window = tray_window.clone();
        let _ = slint::invoke_from_event_loop(move || match menu_id.as_str() {
            "show-settings" => {
                if let Some(window) = weak_window.upgrade() {
                    let _ = window.window().show();
                    window.window().with_winit_window(|native_window| {
                        native_window.set_visible(true);
                        native_window.focus_window();
                    });
                    schedule_settings_mica(weak_window);
                }
            }
            "quit" => {
                let _ = slint::quit_event_loop();
            }
            _ => {}
        });
    }));
    let tray_icon = if managed {
        None
    } else {
        Some(crate::create_tray_icon(crate::TrayMenuMode::Settings)?)
    };

    let mut previous_modified = std::fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok();
    let weak_window = window.as_weak();
    let watch_path = path.clone();
    let watch_descriptors = descriptors.clone();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let modified = std::fs::metadata(&watch_path)
            .and_then(|metadata| metadata.modified())
            .ok();
        if modified != previous_modified {
            previous_modified = modified;
            if let Some(window) = weak_window.upgrade() {
                if let Err(error) = refresh_entries(&window, &watch_path, &watch_descriptors) {
                    eprintln!("Settings external reload failed: {error}");
                }
            }
        }
    });

    window.show()?;
    schedule_settings_mica(window.as_weak());
    let result = window.run();
    drop(timer);
    MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
    drop(tray_icon);
    result?;
    Ok(())
}

struct OleApartmentGuard;

impl OleApartmentGuard {
    fn initialize() -> io::Result<Self> {
        unsafe {
            windows::Win32::System::Ole::OleInitialize(None)
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
        Ok(Self)
    }
}

impl Drop for OleApartmentGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Ole::OleUninitialize() };
    }
}

fn schedule_settings_mica(window: Weak<SettingsWindow>) {
    for delay_ms in [50_u64, 300, 1000] {
        let weak_window = window.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak_window.upgrade() {
                    crate::apply_mica(window.window());
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SETTINGS_REFERENCE, display_settings, parse_setting_catalog, reset_document,
        set_document_string, settings_entries, make_entry, update_document, read_document,
    };
    use ethra_core::settings::RawSettings;
    use serde_json::json;

    #[test]
    fn settings_layout_controls_fit_reference_and_narrow_viewport() {
        use i_slint_backend_testing::{TestingBackend, TestingBackendOptions};
        use slint::ComponentHandle;
        slint::platform::set_platform(Box::new(TestingBackend::new(TestingBackendOptions {
            renderer_name: Some("software".into()), ..Default::default()
        }))).unwrap();
        let window = super::SettingsWindow::new().unwrap();
        let catalog = parse_setting_catalog(SETTINGS_REFERENCE);
        let raw = RawSettings::from([("bloom-renderer-mode".into(), "hybrid".into())]);
        window.set_entries(slint::ModelRc::new(slint::VecModel::from(settings_entries(&catalog, &raw))));
        window.set_autostart_enabled(true);
        window.show().unwrap();
        for width in [766, 650] {
            window.window().set_size(slint::PhysicalSize::new(width, 526));
            let snapshot = window.window().take_snapshot().unwrap();
            assert_eq!(snapshot.width(), width);
            assert_eq!(snapshot.height(), 526);
            if let Some(dir) = std::env::var_os("ETHRA_LAYOUT_QA_OUTPUT") {
                use std::io::Write;
                let path = std::path::PathBuf::from(dir).join(format!("settings-{width}.ppm"));
                let mut file = std::fs::File::create(path).unwrap();
                write!(file, "P6\n{} {}\n255\n", snapshot.width(), snapshot.height()).unwrap();
                let rgb: Vec<u8> = snapshot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                file.write_all(&rgb).unwrap();
            }
            // Software screenshot geometry: the accent track must have an
            // unclipped horizontal span, plus an inset from the right edge.
            // Inspect only the content pane, not the sidebar selection.
            let mut maximum_run = 0;
            let mut rightmost = 0;
            for row in snapshot.as_slice().chunks_exact(width as usize) {
                let mut run = 0;
                for (x, pixel) in row.iter().enumerate().skip(220) {
                    let is_accent = pixel.r.abs_diff(226) <= 3
                        && pixel.g.abs_diff(134) <= 3 && pixel.b.abs_diff(155) <= 3;
                    if is_accent {
                        run += 1;
                        maximum_run = maximum_run.max(run);
                        rightmost = rightmost.max(x);
                    } else {
                        run = 0;
                    }
                }
            }
            assert!(maximum_run >= 28, "toggle track clipped at {width}: {maximum_run}");
            assert!(rightmost >= width as usize - 100 && rightmost < width as usize - 8,
                "accent controls outside expected right inset at {width}: {rightmost}");
        }
        window.hide().unwrap();
    }

    #[test]
    fn renderer_mode_settings_callback_saves_and_reports_restart() {
        use slint::Model;
        i_slint_backend_testing::init_no_event_loop();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let catalog = parse_setting_catalog(SETTINGS_REFERENCE);
        let window = super::SettingsWindow::new().unwrap();
        super::refresh_entries(&window, &path, &catalog).unwrap();
        super::bind_setting_changes(&window, &path, &catalog);
        let key = super::super::renderer::MODE_KEY;

        let field = || window.get_entries().iter()
            .find(|entry| entry.key.as_str() == key)
            .unwrap();
        assert_eq!(field().value.as_str(), "wgpu");
        window.invoke_setting_changed(key.into(), "hybrid".into());
        assert_eq!(field().value.as_str(), "hybrid");
        assert_eq!(field().selected_index, 1);
        assert!(window.get_status_text().contains("Quit Ethra and reopen"));
        assert_eq!(display_settings(&read_document(&path).unwrap())[key], "hybrid");

        window.invoke_setting_changed(key.into(), "invalid".into());
        assert_eq!(field().value.as_str(), "hybrid");
        assert!(window.get_status_text().contains("Unsupported"));
        assert_eq!(display_settings(&read_document(&path).unwrap())[key], "hybrid");

        window.invoke_setting_changed(key.into(), "wgpu".into());
        assert_eq!(field().selected_index, 0);
        assert_eq!(display_settings(&read_document(&path).unwrap())[key], "wgpu");
    }

    #[test]
    fn renderer_mode_settings_round_trip_and_display_labels() {
        use slint::Model;
        let catalog = parse_setting_catalog(SETTINGS_REFERENCE);
        let descriptor = catalog.iter().find(|item| item.key == super::super::renderer::MODE_KEY).unwrap();
        assert_eq!(descriptor.category, "general");
        assert_eq!(descriptor.kind, "select");
        assert_eq!(descriptor.default_value, "wgpu");
        assert_eq!(descriptor.options, ["wgpu", "hybrid"]);
        assert!(descriptor.description.contains("restart"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for (index, (value, label)) in [("wgpu", "WGPU (default)"), ("hybrid", "Hybrid (low RAM)")].into_iter().enumerate() {
            update_document(&path, |doc| set_document_string(doc, super::super::renderer::MODE_KEY, value.to_owned())).unwrap();
            let entries = settings_entries(&catalog, &display_settings(&read_document(&path).unwrap()));
            let entry = entries.iter().find(|entry| entry.key.as_str() == super::super::renderer::MODE_KEY).unwrap();
            assert_eq!(entry.value.as_str(), value);
            assert_eq!(entry.selected_index, index as i32);
            assert_eq!(entry.option_labels.row_data(index).unwrap().as_str(), label);
        }
        let bad = make_entry(descriptor, "unsupported");
        assert_eq!(bad.value.as_str(), "wgpu");
        assert_eq!(bad.selected_index, 0);
        assert_eq!(make_entry(descriptor, "wgpu").selected_index, 0);
    }

    #[test]
    fn catalog_parses_documented_editable_settings_and_defaults() {
        let catalog = parse_setting_catalog(SETTINGS_REFERENCE);
        assert!(
            catalog.len() >= 70,
            "expected the documented preference catalog"
        );
        assert!(
            catalog
                .iter()
                .all(|setting| !setting.key.contains("deprecated"))
        );
        assert!(
            catalog
                .iter()
                .any(|setting| setting.key == "bloom-dock-enabled")
        );
        assert!(
            catalog
                .iter()
                .any(|setting| setting.key == "bloom-theme-mode")
        );
    }

    #[test]
    fn auto_update_setting_is_categorized_under_about() {
        assert_eq!(super::category_for("System", "bloom-auto-update"), "about");
    }

    #[test]
    fn theme_settings_accept_hex_accent_and_clamp_scale_inputs() {
        let accent = super::parse_hex_color("#e2869b").unwrap();
        assert_eq!(accent.red(), 226);
        assert_eq!(accent.green(), 134);
        assert_eq!(accent.blue(), 155);
        assert!(super::parse_hex_color("#xyzxyz").is_none());
        assert!(super::parse_hex_color("#éééééé").is_none());
    }

    #[test]
    fn hsl_conversion_round_trips_primary_colors() {
        let red = super::parse_hex_color("#ff0000").unwrap();
        let hsl = super::color_to_hsl(red);
        assert_eq!(hsl.hue, 0.0);
        assert_eq!(hsl.saturation, 1.0);
        assert_eq!(hsl.lightness, 0.5);
        assert_eq!(
            super::hsl_to_color(120.0, 1.0, 0.5),
            slint::Color::from_rgb_u8(0, 255, 0)
        );
        assert_eq!(
            super::hsl_to_color(240.0, 1.0, 0.5),
            slint::Color::from_rgb_u8(0, 0, 255)
        );
    }

    #[test]
    fn custom_theme_clamps_hsl_opacity_and_scale_values() {
        let palette = super::theme_palette(super::ThemeSettings {
            mode: "custom",
            custom_color: slint::Color::from_rgb_u8(255, 0, 0),
            system_accent: None,
            accent_setting: slint::Color::from_rgb_u8(10, 20, 30),
            text_setting: None,
            opacity: 2.0,
            saturation: -1.0,
            brightness: 2.0,
            scale: 2.0,
            performance_mode: false,
        });

        assert_eq!(palette.surface_bg, slint::Color::from_rgb_u8(255, 255, 255));
        assert!(!palette.dark_mode);
        assert_eq!(palette.scale, 1.3);
    }

    #[test]
    fn performance_theme_uses_high_opacity_and_text_override() {
        let text = slint::Color::from_rgb_u8(12, 34, 56);
        let palette = super::theme_palette(super::ThemeSettings {
            mode: "dark",
            custom_color: slint::Color::from_rgb_u8(0, 122, 255),
            system_accent: None,
            accent_setting: slint::Color::from_rgb_u8(226, 134, 155),
            text_setting: Some(text),
            opacity: 0.2,
            saturation: 0.5,
            brightness: 0.15,
            scale: 1.0,
            performance_mode: true,
        });

        assert_eq!(palette.surface_bg.alpha(), 250);
        assert_eq!(palette.surface_bg.red(), 22);
        assert_eq!(palette.text_primary, text);
        assert_eq!(palette.text_muted.alpha(), 166);
    }

    #[test]
    fn entries_use_documented_defaults_and_keep_unknown_values() {
        let catalog = parse_setting_catalog(SETTINGS_REFERENCE);
        let raw = RawSettings::from([
            ("bloom-dock-enabled".to_string(), "false".to_string()),
            ("bloom-future-custom-key".to_string(), "keep-me".to_string()),
            ("bloom-app-version".to_string(), "0.0.0".to_string()),
        ]);
        let entries = settings_entries(&catalog, &raw);

        let dock = entries
            .iter()
            .find(|entry| entry.key.as_str() == "bloom-dock-enabled")
            .unwrap();
        assert_eq!(dock.value.as_str(), "false");
        let defaulted = entries
            .iter()
            .find(|entry| entry.key.as_str() == "bloom-dock-position")
            .unwrap();
        assert_eq!(defaulted.value.as_str(), "left");
        assert!(
            entries
                .iter()
                .any(|entry| entry.key.as_str() == "bloom-future-custom-key")
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry.key.as_str() == "bloom-app-version")
        );
    }

    #[test]
    fn edits_preserve_unrelated_values_and_reset_removes_preferences_only() {
        let mut document = serde_json::from_value(json!({
            "third-party": { "keep": true },
            "bloom-first-run": "done",
            "bloom-app-version": "1.2.3",
            "bloom-array-setting": ["preserve", 1],
            "bloom-dock-enabled": "true"
        }))
        .unwrap();

        set_document_string(&mut document, "bloom-dock-enabled", "false".into());
        assert_eq!(
            display_settings(&document)
                .get("bloom-dock-enabled")
                .unwrap(),
            "false"
        );
        assert!(!display_settings(&document).contains_key("bloom-array-setting"));
        assert_eq!(
            document.get("bloom-array-setting"),
            Some(&json!(["preserve", 1]))
        );
        reset_document(&mut document);

        assert_eq!(document.get("third-party"), Some(&json!({ "keep": true })));
        assert_eq!(document.get("bloom-first-run"), Some(&json!("done")));
        assert_eq!(document.get("bloom-app-version"), Some(&json!("1.2.3")));
        assert!(!document.contains_key("bloom-array-setting"));
        assert!(!document.contains_key("bloom-dock-enabled"));
    }

    #[test]
    fn import_document_accepts_bom_and_preserves_nested_values() {
        let imported = super::parse_import_document(
            "\u{feff}{\"bloom-theme-mode\":\"dark\",\"custom\":{\"nested\":true}}",
        )
        .unwrap();
        assert_eq!(imported["bloom-theme-mode"], json!("dark"));
        assert_eq!(imported["custom"]["nested"], json!(true));
    }

    #[test]
    fn import_document_rejects_non_object_and_invalid_json() {
        assert!(super::parse_import_document("[]").is_err());
        assert!(super::parse_import_document("{not json}").is_err());
    }

    #[test]
    fn import_size_is_bounded() {
        assert!(super::ensure_import_size(super::MAX_SETTINGS_IMPORT_BYTES).is_ok());
        assert!(super::ensure_import_size(super::MAX_SETTINGS_IMPORT_BYTES + 1).is_err());
    }
}
