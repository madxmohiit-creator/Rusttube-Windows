use crate::youtube::StreamSource;
use alhazen_core::{Player, PlayerConfig, Source, VideoFrame};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaFrame {
    pub fn to_slint_image(&self) -> Image {
        let buf =
            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&self.rgba, self.width, self.height);
        Image::from_rgba8(buf)
    }
}

static THUMB_CACHE: OnceLock<Mutex<HashMap<String, Arc<RgbaFrame>>>> = OnceLock::new();

fn thumb_cache() -> &'static Mutex<HashMap<String, Arc<RgbaFrame>>> {
    THUMB_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn get_cached_thumbnail(url: &str) -> Option<Arc<RgbaFrame>> {
    thumb_cache().lock().ok()?.get(url).cloned()
}

pub fn fetch_thumbnail_cached(url: &str) -> Option<Arc<RgbaFrame>> {
    if let Some(hit) = get_cached_thumbnail(url) {
        return Some(hit);
    }

    let bytes = ureq::get(url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .call()
        .ok()?
        .into_body()
        .read_to_vec()
        .ok()?;

    let decoded = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let frame = Arc::new(RgbaFrame {
        width: decoded.width(),
        height: decoded.height(),
        rgba: decoded.into_raw(),
    });

    if let Ok(mut map) = thumb_cache().lock() {
        if map.len() > 250 {
            map.clear();
        }
        map.insert(url.to_string(), frame.clone());
    }

    Some(frame)
}

trait OptDuration {
    fn opt(self) -> Option<Duration>;
}
impl OptDuration for Duration {
    fn opt(self) -> Option<Duration> {
        Some(self)
    }
}
impl OptDuration for Option<Duration> {
    fn opt(self) -> Option<Duration> {
        self
    }
}

pub fn player_position(player: &Player) -> Duration {
    player.position().opt().unwrap_or_default()
}

pub fn player_duration(player: &Player) -> Duration {
    player.duration().opt().unwrap_or_default()
}

pub struct PlayerSession {
    pub player: Player,
    pub source: StreamSource,
    pub quality_idx: usize,
    pub audio_idx: usize,
    pub audio_only: bool,
    pub stop_proxy: Option<Arc<AtomicBool>>,
}

impl Drop for PlayerSession {
    fn drop(&mut self) {
        if let Some(flag) = &self.stop_proxy {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

pub fn open_player_session(
    source: StreamSource,
    quality_idx: usize,
    audio_idx: usize,
    resume_at: Duration,
    volume: f32,
    audio_only: bool,
) -> Result<PlayerSession, String> {
    let prepared = if audio_only {
        source
            .prepare_audio_only_url(audio_idx)
            .unwrap_or_else(|| source.prepare_url(quality_idx, audio_idx))
    } else {
        source.prepare_url(quality_idx, audio_idx)
    };

    let parsed = Source::parse(&prepared.url).map_err(|e| format!("Invalid stream URL: {e}"))?;
    let player = Player::open(parsed, PlayerConfig::default())
        .map_err(|e| format!("Failed to open stream: {e}"))?;

    if resume_at > Duration::from_secs(1) {
        player.seek(resume_at);
    }
    player.set_volume(volume);
    player.play();

    Ok(PlayerSession {
        player,
        source,
        quality_idx,
        audio_idx,
        audio_only,
        stop_proxy: prepared._stop_proxy,
    })
}

pub fn pull_video_frame(
    player: &Player,
    last_pts_key: &mut String,
    rgba_buf: &mut Vec<u8>,
) -> Option<Image> {
    let VideoFrame::Bgra {
        width,
        height,
        bgra,
        pts,
    } = player.current_frame()?
    else {
        return None;
    };

    if width == 0 || height == 0 {
        return None;
    }

    let pts_key = format!("{pts:?}");
    if pts_key == *last_pts_key {
        return None;
    }
    *last_pts_key = pts_key;

    rgba_buf.clear();
    rgba_buf.reserve(bgra.len());
    for px in bgra.chunks_exact(4) {
        rgba_buf.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }

    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba_buf, width, height);
    Some(Image::from_rgba8(buf))
}
