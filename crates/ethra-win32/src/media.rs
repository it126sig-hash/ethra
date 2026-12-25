use ethra_core::types::{MediaSessionItem, RgbaImageData};
use image::ImageFormat;
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};

const MAX_ARTWORK_BYTES: u64 = 2 * 1024 * 1024;
const ARTWORK_EDGE: u32 = 256;
const ARTWORK_REFRESH: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct MediaError(String);

impl fmt::Display for MediaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}
impl std::error::Error for MediaError {}
impl From<windows::core::Error> for MediaError {
    fn from(error: windows::core::Error) -> Self { Self(error.message().to_string()) }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaSnapshot {
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub has_media: bool,
    pub artwork: Option<RgbaImageData>,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub seek_enabled: bool,
    pub position_updated_at: u64,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub available_sources: Vec<MediaSessionItem>,
}

pub struct MediaSessionClient {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    selected_source_id: Option<String>,
    artwork: ArtworkCache,
    _apartment: ComApartment,
}

type ArtworkKey = (Option<String>, String, String, String);

#[derive(Default)]
struct ArtworkCache(Option<(ArtworkKey, Instant, Option<RgbaImageData>)>);

impl ArtworkCache {
    fn get_or_load(&mut self, key: ArtworkKey, include: bool, now: Instant, load: impl FnOnce() -> Option<RgbaImageData>) -> Option<RgbaImageData> {
        if !include {
            self.0 = None;
            return None;
        }
        if !self.0.as_ref().is_some_and(|(cached, time, _)| *cached == key && now.saturating_duration_since(*time) < ARTWORK_REFRESH) {
            self.0 = Some((key, now, load()));
        }
        self.0.as_ref().and_then(|(_, _, image)| image.clone())
    }
}

struct ComApartment;
impl ComApartment {
    fn initialize() -> Result<Self, MediaError> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
        Ok(Self)
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) { unsafe { CoUninitialize(); } }
}

fn source_name(source_id: &str) -> String {
    let leaf = source_id.rsplit(['!', '.']).find(|part| !part.is_empty()).unwrap_or(source_id);
    leaf.replace('_', " ").trim().to_owned()
}

fn stable_source_id(source_id: &str) -> String { source_id.trim().to_owned() }

fn ticks_to_ms(ticks: i64) -> i64 { ticks.max(0) / 10_000 }

fn millis_to_ticks(milliseconds: i64, start_ticks: i64, end_ticks: i64) -> i64 {
    let absolute = milliseconds.max(0).saturating_mul(10_000).saturating_add(start_ticks);
    absolute.clamp(start_ticks, end_ticks.max(start_ticks))
}

fn artwork_data(stream_ref: &IRandomAccessStreamReference) -> Option<RgbaImageData> {
    let stream = stream_ref.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ARTWORK_BYTES { return None; }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    reader.LoadAsync(size as u32).ok()?.join().ok()?;
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let decoded = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
        .or_else(|_| image::load_from_memory(&bytes)).ok()?;
    let thumb = decoded.thumbnail(ARTWORK_EDGE, ARTWORK_EDGE).to_rgba8();
    Some(RgbaImageData { width: thumb.width(), height: thumb.height(), rgba: thumb.into_raw() })
}

fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis() as u64).unwrap_or_default()
}

fn async_bool(result: Result<bool, windows::core::Error>) -> Result<(), MediaError> {
    if result? { Ok(()) } else { Err(MediaError("media command was rejected by the session".into())) }
}

impl MediaSessionClient {
    /// Must be constructed and used on the same MTA worker thread.
    pub fn new() -> Result<Self, MediaError> {
        let apartment = ComApartment::initialize()?;
        let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?;
        Ok(Self { manager, selected_source_id: None, artwork: ArtworkCache::default(), _apartment: apartment })
    }

    pub fn select_source(&mut self, source_id: Option<&str>) -> Result<(), MediaError> {
        let sessions = self.manager.GetSessions()?;
        if let Some(source_id) = source_id {
            let wanted = stable_source_id(source_id);
            let available = (0..sessions.Size()?).any(|index| {
                sessions.GetAt(index).ok().and_then(|session| session.SourceAppUserModelId().ok())
                    .is_some_and(|id| stable_source_id(&id.to_string()) == wanted)
            });
            if !available { return Err(MediaError("selected media source is no longer available".into())); }
            self.selected_source_id = Some(wanted);
        } else {
            self.selected_source_id = None;
        }
        Ok(())
    }

    fn selected_session(&self) -> Result<Option<GlobalSystemMediaTransportControlsSession>, MediaError> {
        if let Some(selected) = &self.selected_source_id {
            let sessions = self.manager.GetSessions()?;
            for index in 0..sessions.Size()? {
                let session = sessions.GetAt(index)?;
                if stable_source_id(&session.SourceAppUserModelId()?.to_string()) == *selected { return Ok(Some(session)); }
            }
        }
        Ok(self.manager.GetCurrentSession().ok())
    }

    pub fn snapshot(&mut self, include_artwork: bool) -> Result<MediaSnapshot, MediaError> {
        let sessions = self.manager.GetSessions()?;
        let selected = self.selected_session()?;
        let selected_id = selected.as_ref().and_then(|session| session.SourceAppUserModelId().ok()).map(|id| stable_source_id(&id.to_string()));
        let mut available_sources = Vec::new();
        for index in 0..sessions.Size()? {
            let session = sessions.GetAt(index)?;
            let id = stable_source_id(&session.SourceAppUserModelId()?.to_string());
            let properties = session.TryGetMediaPropertiesAsync()?.join().ok();
            let playback = session.GetPlaybackInfo().ok();
            available_sources.push(MediaSessionItem {
                id: id.clone(), app_id: id.clone(), app_name: source_name(&id),
                title: properties.as_ref().and_then(|props| props.Title().ok()).map(|value| value.to_string()).unwrap_or_default(),
                artist: properties.as_ref().and_then(|props| props.Artist().ok()).map(|value| value.to_string()).unwrap_or_default(),
                is_playing: playback.as_ref().and_then(|info| info.PlaybackStatus().ok()) == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing),
                is_selected: selected_id.as_deref() == Some(id.as_str()),
            });
        }
        let Some(session) = selected else {
            self.artwork.0 = None;
            return Ok(MediaSnapshot { title: String::new(), artist: String::new(), is_playing: false, has_media: false, artwork: None, position_ms: 0, duration_ms: 0, seek_enabled: false, position_updated_at: now_millis(), source_id: None, source_name: None, available_sources });
        };
        let source_id = selected_id.or_else(|| session.SourceAppUserModelId().ok().map(|id| stable_source_id(&id.to_string())));
        let props = session.TryGetMediaPropertiesAsync()?.join()?;
        let timeline = session.GetTimelineProperties()?;
        let playback = session.GetPlaybackInfo()?;
        let controls = playback.Controls()?;
        let start = timeline.StartTime()?.Duration;
        let end = timeline.EndTime()?.Duration;
        let position = timeline.Position()?.Duration;
        let title = props.Title()?.to_string();
        let artist = props.Artist()?.to_string();
        let artwork_key = (source_id.clone(), title.clone(), artist.clone(), props.AlbumTitle().ok().map(|s| s.to_string()).unwrap_or_default());
        let artwork = self.artwork.get_or_load(artwork_key, include_artwork, Instant::now(), || {
            props.Thumbnail().ok().and_then(|reference| artwork_data(&reference))
        });
        Ok(MediaSnapshot {
            title, artist,
            is_playing: playback.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing,
            has_media: true, artwork, position_ms: ticks_to_ms(position.saturating_sub(start)),
            duration_ms: ticks_to_ms(end.saturating_sub(start)), seek_enabled: controls.IsPlaybackPositionEnabled()?,
            position_updated_at: now_millis(), source_name: source_id.as_deref().map(source_name), source_id, available_sources,
        })
    }

    fn active_session(&self) -> Result<GlobalSystemMediaTransportControlsSession, MediaError> {
        self.selected_session()?.ok_or_else(|| MediaError("no active media session".into()))
    }
    pub fn play(&self) -> Result<(), MediaError> { async_bool(self.active_session()?.TryPlayAsync()?.join()) }
    pub fn pause(&self) -> Result<(), MediaError> { async_bool(self.active_session()?.TryPauseAsync()?.join()) }
    pub fn play_pause(&self) -> Result<(), MediaError> {
        let session = self.active_session()?;
        let playing = session.GetPlaybackInfo()?.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
        if playing { async_bool(session.TryPauseAsync()?.join()) } else { async_bool(session.TryPlayAsync()?.join()) }
    }
    pub fn next(&self) -> Result<(), MediaError> { async_bool(self.active_session()?.TrySkipNextAsync()?.join()) }
    pub fn previous(&self) -> Result<(), MediaError> { async_bool(self.active_session()?.TrySkipPreviousAsync()?.join()) }
    pub fn seek_to_ms(&self, position_ms: i64) -> Result<(), MediaError> {
        let session = self.active_session()?;
        let timeline = session.GetTimelineProperties()?;
        let start = timeline.StartTime()?.Duration;
        let end = timeline.EndTime()?.Duration;
        let ticks = millis_to_ticks(position_ms, start, end);
        async_bool(session.TryChangePlaybackPositionAsync(ticks)?.join())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artwork_cache_skips_hidden_loads_and_reuses_current_track() {
        let now = Instant::now();
        let key = (Some("app".into()), "song".into(), "artist".into(), "album".into());
        let mut cache = ArtworkCache::default();
        assert!(cache.get_or_load(key.clone(), false, now, || panic!("hidden artwork decoded")).is_none());
        let image = || Some(RgbaImageData { width: 1, height: 1, rgba: vec![1, 2, 3, 255] });
        assert!(cache.get_or_load(key.clone(), true, now, image).is_some());
        assert!(cache.get_or_load(key.clone(), true, now, || panic!("same artwork decoded")).is_some());
        assert!(cache.get_or_load(key.clone(), false, now, || panic!("hidden artwork decoded")).is_none());
        assert!(cache.0.is_none());
        assert!(cache.get_or_load(key, true, now, image).is_some());
    }

    #[test]
    fn source_ids_are_trimmed_without_case_folding() {
        assert_eq!(stable_source_id("  App.Player!main  "), "App.Player!main");
        assert_ne!(stable_source_id("App.Player"), stable_source_id("app.player"));
    }

    #[test]
    fn source_names_use_the_identifier_leaf() {
        assert_eq!(source_name("Vendor.Player!app_entry"), "app entry");
    }

    #[test]
    fn seek_mapping_clamps_to_timeline_and_converts_100ns_ticks() {
        assert_eq!(ticks_to_ms(25_000_000), 2500);
        assert_eq!(millis_to_ticks(5_000, 10_000_000, 80_000_000), 60_000_000);
        assert_eq!(millis_to_ticks(-1, 10_000_000, 80_000_000), 10_000_000);
        assert_eq!(millis_to_ticks(99_000, 10_000_000, 80_000_000), 80_000_000);
    }
}
