use ethra_core::settings::RawSettings;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::{fmt, iter};
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::*;

const DEFAULT_LAT: f64 = 28.6139;
const DEFAULT_LON: f64 = 77.209;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct WeatherObservation {
    pub temperature: i32,
    pub condition: String,
    pub is_day: bool,
    pub city: String,
}

#[derive(Debug)]
pub enum WeatherError {
    Request(windows::core::Error),
    MissingCurrent,
    InvalidCoordinates,
}
impl fmt::Display for WeatherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) => write!(f, "weather request failed: {error}"),
            Self::MissingCurrent => f.write_str("weather response was missing current conditions"),
            Self::InvalidCoordinates => f.write_str("weather coordinates are invalid"),
        }
    }
}
impl std::error::Error for WeatherError {}
impl From<windows::core::Error> for WeatherError {
    fn from(error: windows::core::Error) -> Self {
        Self::Request(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Coordinates {
    latitude: f64,
    longitude: f64,
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(iter::once(0))
        .collect()
}

fn get_https(host: &str, path: &str) -> Result<Vec<u8>, WeatherError> {
    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR::null(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(WeatherError::Request(windows::core::Error::from_thread()));
        }
        WinHttpSetTimeouts(session.0, 6000, 6000, 6000, 6000)?;
        let host_w = wide(host);
        let connection = Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0));
        if connection.0.is_null() {
            return Err(WeatherError::Request(windows::core::Error::from_thread()));
        }
        let path_w = wide(path);
        let get_w = wide("GET");
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            PCWSTR(get_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
        ));
        if request.0.is_null() {
            return Err(WeatherError::Request(windows::core::Error::from_thread()));
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut available)?;
            if available == 0 {
                break;
            }
            if body.len() + available as usize > MAX_RESPONSE_BYTES {
                return Err(WeatherError::MissingCurrent);
            }
            let start = body.len();
            body.resize(start + available as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr() as *mut c_void,
                available,
                &mut read,
            )?;
            body.truncate(start + read as usize);
        }
        Ok(body)
    }
}

fn coordinates(settings: &RawSettings) -> Result<(Option<Coordinates>, String), WeatherError> {
    if let (Some(lat), Some(lon)) = (
        settings.get("bloom-weather-lat"),
        settings.get("bloom-weather-lon"),
    ) {
        let latitude = lat
            .parse::<f64>()
            .map_err(|_| WeatherError::InvalidCoordinates)?;
        let longitude = lon
            .parse::<f64>()
            .map_err(|_| WeatherError::InvalidCoordinates)?;
        if !latitude.is_finite()
            || !longitude.is_finite()
            || !(-90.0..=90.0).contains(&latitude)
            || !(-180.0..=180.0).contains(&longitude)
        {
            return Err(WeatherError::InvalidCoordinates);
        }
        let city = settings
            .get("bloom-weather-city")
            .filter(|value| !value.trim().is_empty())
            .cloned()
            .unwrap_or_default();
        return Ok((
            Some(Coordinates {
                latitude,
                longitude,
            }),
            city,
        ));
    }
    Ok((None, String::new()))
}

fn condition_for_code(code: u16) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly Clear",
        2 => "Partly Cloudy",
        3 => "Overcast",
        45 | 48 => "Foggy",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing Drizzle",
        61 | 63 | 65 => "Rainy",
        66 | 67 => "Freezing Rain",
        71 | 73 | 75 | 77 => "Snowy",
        80 | 81 | 82 => "Rain Showers",
        85 | 86 => "Snow Showers",
        95 | 96 | 99 => "Stormy",
        _ => "Unknown",
    }
}

/// Network work is synchronous; callers must execute this on a worker thread.
pub fn fetch(settings: &RawSettings) -> Result<WeatherObservation, WeatherError> {
    let (saved_coords, mut city) = coordinates(settings)?;
    let mut coords = saved_coords.unwrap_or(Coordinates {
        latitude: DEFAULT_LAT,
        longitude: DEFAULT_LON,
    });
    if saved_coords.is_none() {
        if let Ok(bytes) = get_https("ipapi.co", "/json/") {
            if let Ok(location) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let latitude = location.get("latitude").and_then(serde_json::Value::as_f64);
                let longitude = location
                    .get("longitude")
                    .and_then(serde_json::Value::as_f64);
                if let (Some(latitude), Some(longitude)) = (latitude, longitude) {
                    if latitude.is_finite()
                        && longitude.is_finite()
                        && (-90.0..=90.0).contains(&latitude)
                        && (-180.0..=180.0).contains(&longitude)
                    {
                        coords = Coordinates {
                            latitude,
                            longitude,
                        };
                        let local = location
                            .get("city")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        let region = location
                            .get("region")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        city = if !local.is_empty() && !region.is_empty() {
                            format!("{local}, {region}")
                        } else {
                            local.to_string()
                        };
                    }
                }
            }
        }
        if city.is_empty() {
            city = "Delhi".into();
        }
    }
    let unit = if settings
        .get("bloom-temp-unit")
        .is_some_and(|value| value == "fahrenheit")
    {
        "&temperature_unit=fahrenheit"
    } else {
        ""
    };
    let path = format!("/v1/forecast?latitude={}&longitude={}&current=temperature_2m,weather_code,is_day&timezone=auto{unit}", coords.latitude, coords.longitude);
    let forecast: serde_json::Value =
        serde_json::from_slice(&get_https("api.open-meteo.com", &path)?)
            .map_err(|_| WeatherError::MissingCurrent)?;
    let current = forecast
        .get("current")
        .ok_or(WeatherError::MissingCurrent)?;
    let temperature = current
        .get("temperature_2m")
        .and_then(serde_json::Value::as_f64)
        .ok_or(WeatherError::MissingCurrent)?;
    let code = current
        .get("weather_code")
        .and_then(serde_json::Value::as_u64)
        .ok_or(WeatherError::MissingCurrent)? as u16;
    let is_day = current.get("is_day").and_then(serde_json::Value::as_u64) == Some(1);
    Ok(WeatherObservation {
        temperature: temperature.round() as i32,
        condition: condition_for_code(code).into(),
        is_day,
        city,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_wmo_codes() {
        assert_eq!(condition_for_code(0), "Clear");
        assert_eq!(condition_for_code(2), "Partly Cloudy");
        assert_eq!(condition_for_code(61), "Rainy");
        assert_eq!(condition_for_code(95), "Stormy");
        assert_eq!(condition_for_code(999), "Unknown");
    }
    #[test]
    fn parses_saved_coordinates() {
        let s = RawSettings::from([
            ("bloom-weather-lat".into(), "-6.2".into()),
            ("bloom-weather-lon".into(), "106.8".into()),
            ("bloom-weather-city".into(), "Jakarta".into()),
        ]);
        let (c, city) = coordinates(&s).unwrap();
        assert_eq!(
            c,
            Some(Coordinates {
                latitude: -6.2,
                longitude: 106.8
            })
        );
        assert_eq!(city, "Jakarta");
    }
    #[test]
    fn blank_city_with_saved_coordinates_keeps_coordinates_for_default_label() {
        let s = RawSettings::from([
            ("bloom-weather-lat".into(), "-6.2".into()),
            ("bloom-weather-lon".into(), "106.8".into()),
            ("bloom-weather-city".into(), "".into()),
        ]);
        let (c, city) = coordinates(&s).unwrap();
        assert_eq!(
            c,
            Some(Coordinates {
                latitude: -6.2,
                longitude: 106.8
            })
        );
        assert!(city.is_empty());
    }
    #[test]
    fn rejects_invalid_coordinates() {
        let s = RawSettings::from([
            ("bloom-weather-lat".into(), "91".into()),
            ("bloom-weather-lon".into(), "0".into()),
        ]);
        assert!(matches!(
            coordinates(&s),
            Err(WeatherError::InvalidCoordinates)
        ));
    }
    #[test]
    fn no_saved_location_allows_ip_lookup_before_default() {
        let (c, city) = coordinates(&RawSettings::new()).unwrap();
        assert_eq!(c, None);
        assert!(city.is_empty());
    }
}
