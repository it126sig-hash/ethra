# Ethra Settings Reference

All settings are stored in `settings.json` in the app config directory (`%APPDATA%/bloom/`). The file is a flat JSON object with `bloom-` prefixed keys. Ethra uses this file for persisted preferences. The legacy directory and key names are intentionally retained so settings survive upgrades.

## Quick Start

Edit `settings.json` with any text editor while Bloom is running. Changes are applied immediately — no restart required.

```json
{
	"bloom-dock-enabled": "true",
	"bloom-dock-mode": "fixed",
	"bloom-dock-position": "left",
	"bloom-notch-position": "top",
	"bloom-alttab-position": "right",
	"bloom-theme-mode": "dark",
	"bloom-scale": "1.0"
}
```

## Settings Keys

### Dock

| Key                                | Type                             | Default       | Description                                                                                                                                                                      |
| ---------------------------------- | -------------------------------- | ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bloom-dock-enabled`               | `"true"` / `"false"`             | `"true"`      | Show or hide the Ethra Dock (taskbar replacement).                                                                                                                               |
| `bloom-dock-display`               | `"primary"` / monitor name / index | `"primary"`   | Requested monitor. Protected native taskbar takeover currently supports a single primary monitor.                                                                                                                   |
| `bloom-dock-mode`                  | `"fixed"` / `"smart"` / `"peek"` | `"smart"`     | Compatibility mode selector. Protected takeover currently requires **fixed**. Unsupported modes keep the Windows taskbar available. |
| `bloom-dock-position`              | `"left"` / `"right"` / `"top"` / `"bottom"` | `"left"` | Requested dock edge. The standalone takeover currently supports the left edge; unsupported positions leave the native taskbar available. |
| `bloom-dock-edge-delay`            | milliseconds `"0"`–`"2000"`      | `"200"`       | In smart/peek mode, how long the cursor must rest against the dock's configured screen edge before it appears. `"0"` reveals instantly.                                               |
| `bloom-dock-width`                 | integer string `"40"`–`"64"`       | `"48"`        | Width of the standalone left Dock in logical pixels. Changes apply on refresh and follow monitor DPI. |
| `bloom-dock-preview-enabled`       | `"true"` / `"false"`             | `"true"`      | Show window thumbnail previews when hovering dock icons.                                                                                                                         |
| `bloom-dock-separator-enabled`     | `"true"` / `"false"`             | `"true"`      | Show a divider between pinned and unpinned dock apps when unpinned apps are present. Unpinned apps remain on the right when disabled.                                            |
| `bloom-dock-separate-browser-profiles` | `"true"` / `"false"`         | `"true"`      | Show separate dock items for different Google Chrome, Microsoft Edge, and Brave user profiles with user avatar badge and window isolation.                                        |
| `bloom-start-icon`                 | icon key / `custom:<data URI>`   | `"default"`   | Start button icon: `default`, `bloom-colorful`, `bloom-golden`, `bloom-biscuit`, `windows`, or `custom:` followed by an uploaded image's data URI.                               |
| `bloom-dock-win-number-enabled`    | `"true"` / `"false"`             | `"true"`      | When the taskbar is replaced, Win+1 through Win+9 activate the matching pinned dock app (focus/minimize if running, launch otherwise) instead of the native taskbar slots.       |
| `bloom-alttab-enabled`             | `"true"` / `"false"`             | `"true"`      | Replace Windows native Alt+Tab with Bloom's vertical task switcher drawer.                                                                                                       |
| `bloom-alttab-position`            | `"left"` / `"right"`              | `"right"`     | Screen edge for the Alt+Tab task switcher drawer and its edge trigger.                                                                                                           |
| `bloom-alttab-edge-trigger`        | `"true"` / `"false"`             | `"false"`     | Reveal the Alt+Tab task switcher drawer when the cursor touches and dwells at its configured screen edge.                                                                         |
| `bloom-alttab-confirm-on-release`  | `"true"` / `"false"`             | `"true"`      | When using the Alt+Tab shortcut, automatically switch to the selected window when releasing Alt instead of requiring Enter or click.                                             |
| `bloom-dock-extras-position`       | `"off"` / `"left"` / `"right"`   | `"off"`       | Show a dock extras section with drives, folders and the Recycle Bin beside the app icons, on the left or right side of the dock.                                                 |
| `bloom-dock-extras-drives`         | `"true"` / `"false"`             | `"true"`      | Show fixed, removable (with media) and connected mapped network drives in the dock extras. Empty card readers and unloaded discs are hidden.                                     |
| `bloom-dock-extras-recycle-bin`    | `"true"` / `"false"`             | `"true"`      | Show the Recycle Bin in the dock extras. The icon reflects whether the bin holds anything.                                                                                       |
| `bloom-dock-extras-folders`        | comma-separated ids              | `"downloads"` | Known folders in the dock extras: any of `desktop`, `downloads`, `documents`, `pictures`, `music`, `videos`, or `"none"` for no folders.                                         |
| `bloom-dock-extras-custom-folders` | JSON array                       | `"[]"`        | User-added folders, e.g. `[{"name":"Projects","path":"D:\\Projects"}]`. Folders that no longer exist are skipped until they return.                                              |
| `bloom-dock-icon-only`             | `"true"` / `"false"`             | (deprecated)  | Legacy horizontal dock icon-only mode.                                                                                                                                           |
| `bloom-dock-adaptive`              | `"true"` / `"false"`             | (deprecated)  | Legacy horizontal dock adaptive width mode.                                                                                                                                      |

### Notch

| Key                          | Type                             | Default   | Description                                                                                                                    |
| ---------------------------- | -------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `bloom-notch-mode`           | `"fixed"` / `"smart"` / `"peek"` | `"fixed"` | Notch visibility behavior. Same modes as dock. **peek** shows the notch briefly on media events and notifications.   |
| `bloom-notch-position`       | `"top"` / `"bottom"`              | `"top"`   | Screen edge for the notch. The notch stays horizontal and its edge hover trigger follows the selected edge.                    |
| `bloom-notch-display`        | `"primary"` / monitor name / index | `"primary"` | Target display/monitor for the notch in multiple display setups.                                                               |
| `bloom-notch-edge-delay`     | milliseconds `"0"`–`"2000"`      | `"200"`   | In smart/peek mode, how long the cursor must rest against the notch's configured screen edge before it peeks. `"0"` reveals instantly. |
| `bloom-notch-hover-expand`   | `"true"` / `"false"`             | `"true"`  | Expand mini handle preview on hover before clicking to open full panel.                                                        |
| `bloom-notch-remember-tab`   | `"true"` / `"false"`             | `"true"`  | Remember the active Caelestia tab across opens.                                                                                |
| `bloom-notch-default-tab`    | integer `"0"`–`"2"`              | `"0"`     | Default tab opened when tab memory is disabled (0 = Dashboard, 1 = Media, 2 = Shelf).                          |
| `bloom-notch-last-tab`       | integer `"0"`–`"4"`              | `"0"`     | Last selected Caelestia tab: Notifications, Control, Media, Calendar, or Shelf.                                 |
| `bloom-notch-todos`          | JSON array string                  | `"[]"`    | Calendar tasks with an id, text, completion state, and optional local date key.                                 |
| `bloom-notch-trigger-indicator` | `"true"` / `"false"`             | `"true"`  | Show indicator marker line at screen edge when notch is inactive/hidden.                                                       |
| `bloom-notch-trigger-indicator-width` | integer string `"40"`–`"400"`   | `"120"`   | Width in pixels of the notch trigger indicator line.                                                                           |
| `bloom-notch-trigger-indicator-height` | integer string `"2"`–`"8"`     | `"3"`     | Thickness in pixels of the notch trigger indicator line.                                                                       |

### Weather

| Key                              | Type                         | Default     | Description                                                                        |
| -------------------------------- | ---------------------------- | ----------- | ---------------------------------------------------------------------------------- |
| `bloom-weather-enabled`          | `"true"` / `"false"`         | `"true"`    | Show weather widget in the notch status bar.                                       |
| `bloom-weather-city`             | string                       | `""`        | Manually set city name for weather. Empty string = auto-detect via IP geolocation. |
| `bloom-weather-lat`              | number string                | (auto)      | Latitude coordinate for weather. Set automatically when a city is selected.        |
| `bloom-weather-lon`              | number string                | (auto)      | Longitude coordinate for weather. Set automatically when a city is selected.       |
| `bloom-weather-cached-temp`      | number string                | (none)      | Cached temperature value shown before next API fetch.                              |
| `bloom-weather-cached-condition` | string                       | (none)      | Cached weather condition text (e.g. "Partly Cloudy").                              |
| `bloom-temp-unit`                | `"celsius"` / `"fahrenheit"` | `"celsius"` | Temperature display unit.                                                          |

### Modules

| Key                         | Type                              | Default  | Description                                                                                              |
| --------------------------- | --------------------------------- | -------- | -------------------------------------------------------------------------------------------------------- |
| `bloom-music-mode-enabled`  | `"true"` / `"false"`              | `"true"` | Enable interactive music media widget.                                                                   |
| `bloom-music-compact-notch` | `"true"` / `"false"`              | `"true"` | Show compact music display (visualizer + artwork) in collapsed notch.                                    |
| `bloom-calendar-enabled`    | `"true"` / `"false"`              | (deprecated) | Legacy notch calendar mode toggle.                                                                    |
| `bloom-notch-remember-panel` | `"true"` / `"false"`             | (deprecated) | Superseded by `bloom-notch-remember-tab`.                                                               |
| `bloom-notch-default-panel` | string                            | (deprecated) | Superseded by `bloom-notch-default-tab`.                                                                |
| `bloom-notch-last-panel`    | string                            | (deprecated) | Superseded by `bloom-notch-last-tab`.                                                                   |

### Shelf

| Key                   | Type                 | Default   | Description                                                                                                    |
| --------------------- | -------------------- | --------- | -------------------------------------------------------------------------------------------------------------- |
| `bloom-shelf-persist` | `"true"` / `"false"` | `"false"` | Keep Slint notch shelf items across restarts. Off = items are cleared when Bloom closes. Max 10 items, newest first. |
| `bloom-notch-shelf-items` | JSON string | `"[]"` | Internal persisted native shelf file/text items. Older saved data is kept separate and migrated only by the existing compatibility path. |

### Music & Status (Legacy / Deprecated)

| Key                                | Type                      | Default     | Description                                                                                     |
| ---------------------------------- | ------------------------- | ----------- | ----------------------------------------------------------------------------------------------- |
| `bloom-media-layout`               | `"classic"` / `"compact"` | (deprecated) | Classic vs compact layout toggle in legacy notch.                                               |
| `bloom-media-ambience-enabled`     | `"true"` / `"false"`      | (deprecated) | Colored ambient glow behind album art in legacy notch.                                          |
| `bloom-media-compact-glow-enabled` | `"true"` / `"false"`      | (deprecated) | Glow effect around collapsed thumbnail in legacy notch.                                         |
| `bloom-status-widgets`             | JSON string               | (deprecated) | Customizable widget slots in legacy notch. Replaced by integrated Caelestia status dashboard.    |

### Overlays

| Key                                | Type                 | Default  | Description                                                              |
| ---------------------------------- | -------------------- | -------- | ------------------------------------------------------------------------ |
| `bloom-volume-overlay-enabled`     | `"true"` / `"false"` | `"true"` | Show Bloom volume HUD when volume changes (replaces native Windows OSD). |
| `bloom-volume-edge-enabled`        | `"true"` / `"false"` | `"true"` | Trigger volume HUD by hovering the left screen edge.                     |
| `bloom-brightness-overlay-enabled` | `"true"` / `"false"` | `"true"` | Show Bloom brightness HUD when brightness changes.                       |
| `bloom-brightness-edge-enabled`    | `"true"` / `"false"` | `"true"` | Trigger brightness HUD by hovering the right screen edge.                |
| `bloom-overlay-display`            | `"primary"` / monitor name / index | `"primary"` | Target display/monitor for HUD overlays in multiple display setups.       |

### Appearance

| Key                      | Type                                             | Default     | Description                                                                                                                                                 |
| ------------------------ | ------------------------------------------------ | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bloom-theme-mode`       | `"dark"` / `"light"` / `"custom"` / `"adaptive"` | `"dark"`    | Theme mode. **dark** = dark translucent. **light** = light translucent. **custom** = user-picked color. **adaptive** = follows Windows system accent color. |
| `bloom-theme-color`        | hex string                                       | `"#007aff"` | Custom theme background color (used in `custom` and `adaptive` modes).                                                                                      |
| `bloom-theme-text-color`   | hex string                                       | `"#ffffff"` | Custom theme text color (used in `custom` mode).                                                                                                            |
| `bloom-theme-accent-color` | hex string                                       | `"#e2869b"` | Accent color for active indicators, markers, and highlights across dock, notch & overlays.                                                                  |
| `bloom-theme-opacity`    | float string                                     | `"0.80"`    | Background opacity (0.1 to 1.0).                                                                                                                            |
| `bloom-theme-saturation` | float string                                     | `"0.50"`    | Color saturation for custom/adaptive themes (0.0 to 1.0).                                                                                                   |
| `bloom-theme-brightness` | float string                                     | `"0.15"`    | Background brightness for custom/adaptive themes (0.0 to 1.0).                                                                                              |
| `bloom-corners-enabled`  | `"true"` / `"false"`                             | `"false"`   | Render rounded screen corner overlays.                                                                                                                      |
| `bloom-corner-size`      | integer string                                   | `"26"`      | Screen corner roundness / size in pixels (12 to 48).                                                                                                        |
| `bloom-dock-shadow-enabled` | `"true"` / `"false"`                           | `"true"`    | Enable drop shadow along the dock edge.                                                                                                                     |
| `bloom-dock-shadow-intensity` | float string `"0.1"`–`"1.0"`                 | `"0.50"`    | Drop shadow intensity for the dock.                                                                                                                         |
| `bloom-dock-shadow-spread`    | integer string `"-10"`–`"25"`                | `"0"`       | Drop shadow spread radius (in pixels) for the dock.                                                                                                         |
| `bloom-notch-shadow-enabled` | `"true"` / `"false"`                          | `"true"`    | Enable drop shadow under the top notch.                                                                                                                     |
| `bloom-notch-shadow-intensity` | float string `"0.1"`–`"1.0"`                | `"0.50"`    | Drop shadow intensity for the top notch.                                                                                                                    |
| `bloom-notch-shadow-spread`    | integer string `"-10"`–`"25"`                | `"0"`       | Drop shadow spread radius (in pixels) for the top notch.                                                                                                    |
| `bloom-overlay-shadow-enabled` | `"true"` / `"false"`                        | `"true"`    | Enable drop shadow for volume & brightness flyouts.                                                                                                         |
| `bloom-overlay-shadow-intensity` | float string `"0.1"`–`"1.0"`              | `"0.50"`    | Drop shadow intensity for volume & brightness flyouts.                                                                                                      |
| `bloom-overlay-shadow-spread`    | integer string `"-10"`–`"25"`                | `"0"`       | Drop shadow spread radius (in pixels) for volume & brightness flyouts.                                                                                       |
| `bloom-alttab-shadow-enabled` | `"true"` / `"false"`                         | `"true"`    | Enable drop shadow on the Alt+Tab task switcher drawer.                                                                                                     |
| `bloom-alttab-shadow-intensity` | float string `"0.1"`–`"1.0"`               | `"0.50"`    | Drop shadow intensity for the Alt+Tab task switcher drawer.                                                                                                 |
| `bloom-alttab-shadow-spread`    | integer string `"-10"`–`"25"`                | `"0"`       | Drop shadow spread radius (in pixels) for the Alt+Tab task switcher drawer.                                                                                |

### System

| Key                            | Type                 | Default   | Description                                                                                          |
| ------------------------------ | -------------------- | --------- | ---------------------------------------------------------------------------------------------------- |
| `bloom-renderer-mode`          | `"wgpu"` / `"hybrid"` | `"wgpu"` | Hybrid recommended for lower RAM; restart required. |
| `bloom-scale`                  | float string         | `"1.0"`   | UI scale factor (0.8 to 1.3). Changing this re-registers AppBars to resize the reserved screen area. |
| `bloom-low-battery-threshold`  | integer string       | `"20"`    | Battery percentage that triggers the low-battery alert pulse (5 to 50, step 5).                      |
| `bloom-auto-update`            | `"true"` / `"false"` | `"false"` | Check for and download updates automatically only when a valid signed update channel is configured.                                             |
| `bloom-show-update-indicator`  | `"true"` / `"false"` | `"true"`  | Show a green dot on the notch when an update is available.                                           |
| `bloom-announcement-dismissed` | announcement id      | `""`      | Retained compatibility key for an older announcement ID.    |
| `bloom-time-format-24h`        | `"true"` / `"false"` | `"false"` | Use 24-hour clock format in the notch. When `"false"`, displays 12-hour format with AM/PM.           |

### Internal (Do Not Edit Manually)

| Key                 | Type     | Description                                                                           |
| ------------------- | -------- | ------------------------------------------------------------------------------------- |
| `bloom-first-run`   | sentinel | Retained first-run lifecycle sentinel.                 |
| `bloom-app-version` | string   | Last known app version; retained lifecycle metadata. |


## Storage and synchronization

The Rust host reads and writes the settings document using an exclusive sibling lock and atomic replacement. Keep unknown keys and their JSON values. Prefer the Settings window to hand-editing files. For taskbar replacement use fixed, left, primary Dock on a single monitor.

- Preferences: `%APPDATA%/bloom/settings.json` (legacy name for upgrade compatibility).
- Pin data: `%APPDATA%/com.sehaz.bloom/pinned_apps.json`.
- `bloom-renderer-mode`: `hybrid` uses software Dock/Notch and WGPU Overlay; `wgpu` is the compatibility default. Quit and reopen to apply.
- Custom folder pins use the existing custom-folder setting and Start menu picker.
- Startup is enabled through Settings > General and uses the per-user Windows Run entry. No replacement of Explorer is required.
- Do not modify the taskbar recovery marker while Ethra is active.
