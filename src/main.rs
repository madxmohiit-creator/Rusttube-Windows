#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod algo_cache;
mod media;
mod youtube;

use algo_cache::AlgoCache;
use alhazen_core::Player;
use media::PlayerSession;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use youtube::{ContinuationTarget, FeedPage, FeedTab, StreamSource, VideoItem};

slint::include_modules!();

struct AppState {
    active_tab: FeedTab,
    results: Vec<VideoItem>,
    shorts: Vec<VideoItem>,
    related: Vec<VideoItem>,
    continuation: Option<ContinuationTarget>,
    is_loading_feed: bool,
    is_loading_more: bool,

    algo_cache: AlgoCache,
    home_needs_refresh: bool,
    paused_from_watch: bool,

    active_feed_id: u64,
    active_play_id: u64,
    active_preview_id: u64,

    session: Option<PlayerSession>,
    last_pts_key: String,
    rgba_buf: Vec<u8>,
    was_minimized: bool,
    minimized_audio_mode: bool,
    pending_bg_info: Option<(StreamSource, usize, usize, Duration)>,

    hover_id: Option<String>,
    hover_started: Option<Instant>,
    requested_preview_id: Option<String>,
    preview_id: Option<String>,
    preview_player: Option<Player>,
    preview_pts_key: String,
    preview_rgba_buf: Vec<u8>,

    thumbs_in_flight: HashSet<String>,
}

impl AppState {
    fn new() -> Self {
        let algo_cache = AlgoCache::load();
        youtube::set_visitor_data(algo_cache.visitor_data.clone());
        let initial_results = algo_cache.cached_home.clone();

        Self {
            active_tab: FeedTab::Home,
            results: initial_results,
            shorts: Vec::new(),
            related: Vec::new(),
            continuation: None,
            is_loading_feed: false,
            is_loading_more: false,
            algo_cache,
            home_needs_refresh: false,
            paused_from_watch: false,
            active_feed_id: 0,
            active_play_id: 0,
            active_preview_id: 0,
            session: None,
            last_pts_key: String::new(),
            rgba_buf: Vec::new(),
            was_minimized: false,
            minimized_audio_mode: false,
            pending_bg_info: None,
            hover_id: None,
            hover_started: None,
            requested_preview_id: None,
            preview_id: None,
            preview_player: None,
            preview_pts_key: String::new(),
            preview_rgba_buf: Vec::new(),
            thumbs_in_flight: HashSet::new(),
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = MainWindow::new()?;
    let state = Arc::new(Mutex::new(AppState::new()));

    refresh_feed_ui(&ui, &state);

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_submit_search(move || {
            if let Some(ui) = ui_weak.upgrade() {
                start_search(&ui, &st);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_select_tab(move |tab_name| {
            if let Some(ui) = ui_weak.upgrade() {
                let tab = match tab_name.as_str() {
                    "Music" => FeedTab::Music,
                    "Gaming" => FeedTab::Gaming,
                    "News" => FeedTab::News,
                    "Sports" => FeedTab::Sports,
                    "Learning" => FeedTab::Learning,
                    _ => FeedTab::Home,
                };
                load_tab(&ui, &st, tab);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_open_settings(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.window().set_fullscreen(false);
            ui.set_is_fullscreen(false);

            let was_watch = ui.get_view_mode() == 1;
            {
                let mut s = st.lock().unwrap();
                stop_hover_preview_locked(&mut s);
                if was_watch {
                    if let Some(sess) = &s.session {
                        sess.player.pause();
                    }
                    s.paused_from_watch = true;
                }
            }
            if was_watch {
                ui.set_is_playing(false);
            }
            ui.set_preview_video_id(SharedString::new());
            ui.set_hover_video_id(SharedString::new());
            ui.set_view_mode(2);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_close_settings(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let (resume_watch, should_refresh_home) = {
                let mut s = st.lock().unwrap();
                let resume = s.paused_from_watch;
                s.paused_from_watch = false;
                let refresh = !resume && s.active_tab == FeedTab::Home && s.home_needs_refresh;
                (resume, refresh)
            };

            if resume_watch {
                ui.set_view_mode(1);
            } else {
                ui.set_view_mode(0);
                if should_refresh_home {
                    load_tab(&ui, &st, FeedTab::Home);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_clear_algorithm(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            {
                let mut s = st.lock().unwrap();
                s.algo_cache.clear();
                youtube::set_visitor_data(None);
                s.related.clear();
                s.home_needs_refresh = false;
            }
            ui.set_cleared_recently(true);
            ui.set_status_text("Algorithm suggestions cleared.".into());
            refresh_home_quietly(&ui, &st);

            let ui_w = ui.as_weak();
            Timer::single_shot(Duration::from_secs(2), move || {
                if let Some(u) = ui_w.upgrade() {
                    u.set_cleared_recently(false);
                }
            });
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_redesigned_home_toggled(move || {
            if let Some(ui) = ui_weak.upgrade() {
                refresh_feed_ui(&ui, &st);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_load_more(move || {
            if let Some(ui) = ui_weak.upgrade() {
                load_more_feed(&ui, &st);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_thumb_hover_changed(move |video_id, hovered| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let vid = video_id.to_string();
            let mut cleared = false;

            {
                let mut s = st.lock().unwrap();
                if hovered {
                    if s.hover_id.as_deref() != Some(&vid) {
                        stop_hover_preview_locked(&mut s);
                        s.hover_id = Some(vid.clone());
                        s.hover_started = Some(Instant::now());
                    }
                } else if s.hover_id.as_deref() == Some(&vid) {
                    s.hover_id = None;
                    s.hover_started = None;
                    stop_hover_preview_locked(&mut s);
                    cleared = true;
                }
            }

            if hovered {
                ui.set_hover_video_id(video_id);
                ui.set_hover_progress(0.0);
            } else if cleared {
                ui.set_hover_video_id(SharedString::new());
                ui.set_hover_progress(0.0);
                ui.set_preview_video_id(SharedString::new());
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_open_video(move |video_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let vid = video_id.to_string();
            let found = {
                let s = st.lock().unwrap();
                s.results
                    .iter()
                    .chain(s.shorts.iter())
                    .chain(s.related.iter())
                    .find(|v| v.id == vid)
                    .cloned()
            };
            if let Some(video) = found {
                open_video(&ui, &st, video);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_back_from_watch(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.window().set_fullscreen(false);
            ui.set_is_fullscreen(false);
            let should_refresh = {
                let mut s = st.lock().unwrap();
                clear_player_locked(&mut s);
                s.paused_from_watch = false;
                s.active_tab == FeedTab::Home && s.home_needs_refresh
            };
            ui.set_is_playing(false);
            ui.set_view_mode(0);
            if should_refresh {
                load_tab(&ui, &st, FeedTab::Home);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_play(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let next_playing = {
                let s = st.lock().unwrap();
                if let Some(sess) = &s.session {
                    let was = ui.get_is_playing();
                    if was {
                        sess.player.pause();
                    } else {
                        sess.player.play();
                    }
                    !was
                } else {
                    false
                }
            };
            ui.set_is_playing(next_playing);
        });
    }

    {
        let st = state.clone();
        ui.on_seek_to_ratio(move |ratio| {
            let s = st.lock().unwrap();
            if let Some(sess) = &s.session {
                let dur = media::player_duration(&sess.player);
                let target =
                    Duration::from_secs_f64(dur.as_secs_f64() * ratio.clamp(0.0, 1.0) as f64);
                sess.player.seek(target);
            }
        });
    }

    {
        let st = state.clone();
        ui.on_skip_seconds(move |delta| {
            let s = st.lock().unwrap();
            if let Some(sess) = &s.session {
                let pos = media::player_position(&sess.player);
                let dur = media::player_duration(&sess.player);
                let target = if delta < 0 {
                    pos.saturating_sub(Duration::from_secs((-delta) as u64))
                } else {
                    (pos + Duration::from_secs(delta as u64)).min(dur)
                };
                sess.player.seek(target);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_mute(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let next_muted = !ui.get_muted();
            let vol = ui.get_volume();
            ui.set_muted(next_muted);
            let s = st.lock().unwrap();
            if let Some(sess) = &s.session {
                sess.player.set_volume(if next_muted { 0.0 } else { vol });
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_set_volume(move |vol| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let v = vol.clamp(0.0, 1.0);
            ui.set_muted(false);
            ui.set_volume(v);
            let s = st.lock().unwrap();
            if let Some(sess) = &s.session {
                sess.player.set_volume(v);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_change_volume(move |delta| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let v = (ui.get_volume() + delta).clamp(0.0, 1.0);
            ui.set_muted(false);
            ui.set_volume(v);
            let s = st.lock().unwrap();
            if let Some(sess) = &s.session {
                sess.player.set_volume(v);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_quality_selected(move |idx| {
            let Some(ui) = ui_weak.upgrade() else { return };
            reload_selected_track(&ui, &st, Some(idx.max(0) as usize), None, false);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        ui.on_audio_selected(move |idx| {
            let Some(ui) = ui_weak.upgrade() else { return };
            reload_selected_track(&ui, &st, None, Some(idx.max(0) as usize), false);
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.get_is_fullscreen();
                ui.set_is_fullscreen(next);
                ui.window().set_fullscreen(next);
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_exit_fullscreen(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_fullscreen(false);
                ui.window().set_fullscreen(false);
            }
        });
    }

    let timer = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let st = state.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            tick_frame(&ui, &st);
        });
    }

    load_tab(&ui, &state, FeedTab::Home);

    ui.run()
}

fn tick_frame(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let view_mode = ui.get_view_mode();
    let minimized = ui.window().is_minimized();
    let bg_playback = ui.get_background_playback();
    let is_playing_ui = ui.get_is_playing();
    let algo_on = ui.get_algo_caching();

    let mut bg_action: Option<(StreamSource, usize, usize, Duration, bool)> = None;
    let mut pause_on_min = false;
    {
        let mut s = state.lock().unwrap();
        if minimized && !s.was_minimized {
            stop_hover_preview_locked(&mut s);
            if view_mode == 1 {
                if !bg_playback {
                    if let Some(sess) = &s.session {
                        sess.player.pause();
                        pause_on_min = true;
                    }
                } else if is_playing_ui && !s.minimized_audio_mode {
                    if let Some(sess) = &s.session {
                        if sess.source.has_audio_only() {
                            let pos = media::player_position(&sess.player);
                            bg_action = Some((
                                sess.source.clone(),
                                sess.quality_idx,
                                sess.audio_idx,
                                pos,
                                true,
                            ));
                            s.minimized_audio_mode = true;
                        }
                    }
                }
            }
        } else if !minimized && s.was_minimized && s.minimized_audio_mode {
            s.minimized_audio_mode = false;
            if let Some(sess) = &s.session {
                let pos = media::player_position(&sess.player);
                bg_action = Some((
                    sess.source.clone(),
                    sess.quality_idx,
                    sess.audio_idx,
                    pos,
                    false,
                ));
            } else if let Some((src, q, a, pos)) = s.pending_bg_info.take() {
                bg_action = Some((src, q, a, pos, false));
            }
        }
        s.was_minimized = minimized;
    }

    if pause_on_min {
        ui.set_is_playing(false);
    }
    if let Some((src, q, a, pos, audio_only)) = bg_action {
        reload_track_with_source(ui, state, src, q, a, pos, audio_only);
        return;
    }

    if view_mode == 1 && !minimized {
        let mut frame_out = None;
        let mut ratio_out = None;
        let mut time_out = None;

        {
            let mut s = state.lock().unwrap();
            let AppState {
                session,
                last_pts_key,
                rgba_buf,
                ..
            } = &mut *s;
            if let Some(sess) = session {
                if !sess.audio_only {
                    sess.player.set_max_output_size(Some((1280, 720)));
                    frame_out = media::pull_video_frame(&sess.player, last_pts_key, rgba_buf);
                }
                let pos = media::player_position(&sess.player);
                let dur = media::player_duration(&sess.player);
                let dur_s = dur.as_secs_f64().max(1.0);
                ratio_out = Some((pos.as_secs_f64() / dur_s).clamp(0.0, 1.0) as f32);
                time_out = Some(format!(
                    "{} / {}",
                    fmt_secs(pos.as_secs()),
                    fmt_secs(dur.as_secs())
                ));
            }
        }

        if let Some(img) = frame_out {
            ui.set_video_frame(img);
        }
        if let Some(r) = ratio_out {
            ui.set_seek_ratio(r);
        }
        if let Some(t) = time_out {
            ui.set_time_text(t.into());
        }
    }

    // Play muted thumbnail video after hovering for 1 second (no countdown bar)
    if view_mode == 0 && !minimized {
        let mut start_preview_for: Option<String> = None;
        let mut prev_img = None;

        {
            let mut s = state.lock().unwrap();
            let AppState {
                hover_id,
                hover_started,
                requested_preview_id,
                preview_id,
                preview_player,
                preview_pts_key,
                preview_rgba_buf,
                ..
            } = &mut *s;

            if let Some(p) = preview_player {
                p.set_max_output_size(Some((384, 216)));
                prev_img = media::pull_video_frame(p, preview_pts_key, preview_rgba_buf);
            } else if let (Some(hid), Some(started)) = (hover_id.as_ref(), *hover_started) {
                if preview_id.as_deref() != Some(hid)
                    && started.elapsed().as_secs_f32() >= 1.0
                    && requested_preview_id.as_deref() != Some(hid)
                {
                    *requested_preview_id = Some(hid.clone());
                    start_preview_for = Some(hid.clone());
                }
            }
        }

        if let Some(img) = prev_img {
            ui.set_preview_image(img);
        }
        if let Some(vid) = start_preview_for {
            start_hover_preview(ui.as_weak(), state.clone(), vid, algo_on);
        }
    }
}

fn load_tab(ui: &MainWindow, state: &Arc<Mutex<AppState>>, tab: FeedTab) {
    ui.window().set_fullscreen(false);
    ui.set_is_fullscreen(false);
    ui.set_view_mode(0);
    ui.set_active_tab_label(tab.label().into());
    ui.set_is_home_tab(tab == FeedTab::Home);
    ui.set_is_loading_feed(true);
    ui.set_is_loading_more(false);
    ui.set_has_more(false);
    ui.set_status_text(format!("Loading {}...", tab.label()).into());
    ui.set_hover_video_id(SharedString::new());
    ui.set_preview_video_id(SharedString::new());

    let algo_on = ui.get_algo_caching();
    let (req_id, snapshot) = {
        let mut s = state.lock().unwrap();
        clear_player_locked(&mut s);
        stop_hover_preview_locked(&mut s);
        s.paused_from_watch = false;
        s.active_tab = tab;
        s.continuation = None;
        s.is_loading_more = false;
        s.is_loading_feed = true;
        if tab == FeedTab::Home {
            s.home_needs_refresh = false;
        }
        s.active_feed_id += 1;
        (s.active_feed_id, s.algo_cache.clone())
    };

    let ui_weak = ui.as_weak();
    let st = state.clone();
    std::thread::spawn(move || {
        let result = youtube::fetch_feed(tab, algo_on, &snapshot);
        apply_feed_result(ui_weak, st, req_id, tab, result);
    });
}

fn refresh_home_quietly(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let algo_on = ui.get_algo_caching();
    let (req_id, snapshot) = {
        let mut s = state.lock().unwrap();
        s.active_tab = FeedTab::Home;
        s.home_needs_refresh = false;
        s.continuation = None;
        s.is_loading_more = false;
        s.is_loading_feed = true;
        s.active_feed_id += 1;
        (s.active_feed_id, s.algo_cache.clone())
    };

    let ui_weak = ui.as_weak();
    let st = state.clone();
    std::thread::spawn(move || {
        let result = youtube::fetch_feed(FeedTab::Home, algo_on, &snapshot);
        apply_feed_result(ui_weak, st, req_id, FeedTab::Home, result);
    });
}

fn start_search(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let query = ui.get_search_query().trim().to_string();
    if query.is_empty() {
        return;
    }

    ui.window().set_fullscreen(false);
    ui.set_is_fullscreen(false);
    ui.set_view_mode(0);
    ui.set_active_tab_label("Search".into());
    ui.set_is_home_tab(false);
    ui.set_is_loading_feed(true);
    ui.set_is_loading_more(false);
    ui.set_has_more(false);
    ui.set_status_text(format!("Searching for \"{query}\"...").into());
    ui.set_hover_video_id(SharedString::new());
    ui.set_preview_video_id(SharedString::new());

    let algo_on = ui.get_algo_caching();
    let req_id = {
        let mut s = state.lock().unwrap();
        clear_player_locked(&mut s);
        stop_hover_preview_locked(&mut s);
        s.paused_from_watch = false;
        if algo_on {
            s.algo_cache.record_search(&query);
            s.home_needs_refresh = true;
        }
        s.active_tab = FeedTab::Search;
        s.continuation = None;
        s.is_loading_more = false;
        s.is_loading_feed = true;
        s.active_feed_id += 1;
        s.active_feed_id
    };

    let ui_weak = ui.as_weak();
    let st = state.clone();
    std::thread::spawn(move || {
        let result = youtube::search_page(&query, algo_on);
        apply_feed_result(ui_weak, st, req_id, FeedTab::Search, result);
    });
}

fn load_more_feed(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let algo_on = ui.get_algo_caching();
    let (req_id, target) = {
        let mut s = state.lock().unwrap();
        if s.is_loading_more || s.is_loading_feed {
            return;
        }
        let Some(cont) = s.continuation.clone() else {
            return;
        };
        s.is_loading_more = true;
        (s.active_feed_id, cont)
    };

    ui.set_is_loading_more(true);
    let ui_weak = ui.as_weak();
    let st = state.clone();
    std::thread::spawn(move || {
        let result = youtube::fetch_continuation(target, algo_on);
        let _ = ui_weak.upgrade_in_event_loop(move |ui| {
            let urls: Vec<String>;
            let status: String;
            let has_more: bool;
            {
                let mut s = st.lock().unwrap();
                if req_id != s.active_feed_id {
                    return;
                }
                s.is_loading_more = false;
                if let Ok(page) = result {
                    let mut existing: HashSet<String> =
                        s.results.iter().map(|v| v.id.clone()).collect();
                    for v in page.videos {
                        if existing.insert(v.id.clone()) {
                            s.results.push(v);
                        }
                    }
                    let mut existing_s: HashSet<String> =
                        s.shorts.iter().map(|v| v.id.clone()).collect();
                    for sh in page.shorts {
                        if existing_s.insert(sh.id.clone()) {
                            s.shorts.push(sh);
                        }
                    }
                    s.continuation = page.continuation;
                }
                has_more = s.continuation.is_some();
                status = format!("{}  •  {} videos", s.active_tab.label(), s.results.len());
                urls = s
                    .results
                    .iter()
                    .chain(s.shorts.iter())
                    .map(|v| v.thumbnail_url.clone())
                    .collect();
            }
            ui.set_is_loading_more(false);
            ui.set_has_more(has_more);
            ui.set_status_text(status.into());
            refresh_feed_ui(&ui, &st);
            spawn_thumb_batch(ui.as_weak(), st, urls);
        });
    });
}

fn apply_feed_result(
    ui_weak: Weak<MainWindow>,
    st: Arc<Mutex<AppState>>,
    req_id: u64,
    tab: FeedTab,
    result: Result<FeedPage, String>,
) {
    let _ = ui_weak.upgrade_in_event_loop(move |ui| {
        let algo_on = ui.get_algo_caching();
        let mut urls = Vec::new();
        let status: String;
        let has_more: bool;

        {
            let mut s = st.lock().unwrap();
            if req_id != s.active_feed_id {
                return;
            }
            s.is_loading_feed = false;
            s.is_loading_more = false;
            match result {
                Ok(page) => {
                    if algo_on {
                        s.algo_cache.visitor_data = youtube::current_visitor_data();
                        if tab == FeedTab::Home {
                            s.algo_cache.set_cached_home(&page.videos);
                        } else {
                            s.algo_cache.save();
                        }
                    }
                    status = format!("{}  •  {} videos", tab.label(), page.videos.len());
                    s.results = page.videos;
                    s.shorts = page.shorts;
                    s.continuation = page.continuation;
                    urls = s
                        .results
                        .iter()
                        .chain(s.shorts.iter())
                        .map(|v| v.thumbnail_url.clone())
                        .collect();
                }
                Err(err) => {
                    status = err;
                }
            }
            has_more = s.continuation.is_some();
        }

        ui.set_is_loading_feed(false);
        ui.set_is_loading_more(false);
        ui.set_has_more(has_more);
        ui.set_status_text(status.into());
        refresh_feed_ui(&ui, &st);
        spawn_thumb_batch(ui.as_weak(), st, urls);
    });
}

fn start_hover_preview(
    ui_weak: Weak<MainWindow>,
    st: Arc<Mutex<AppState>>,
    video_id: String,
    algo_on: bool,
) {
    let req_id = {
        let mut s = state_lock(&st);
        s.active_preview_id += 1;
        s.active_preview_id
    };

    std::thread::spawn(move || {
        let res = youtube::resolve_stream_source(&video_id, algo_on).and_then(|source| {
            let q_idx = source.preview_quality_index();
            let a_idx = source.default_audio_index();
            let prepared = source.prepare_url(q_idx, a_idx);
            let parsed = alhazen_core::Source::parse(&prepared.url)
                .map_err(|e| format!("Preview URL error: {e}"))?;
            let player = Player::open(parsed, alhazen_core::PlayerConfig::default())
                .map_err(|e| format!("Preview open error: {e}"))?;
            if let Some(flag) = prepared._stop_proxy {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(2));
                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                });
            }
            player.set_volume(0.0);
            player.play();
            Ok(player)
        });

        let Ok(player) = res else { return };
        let _ = ui_weak.upgrade_in_event_loop(move |ui| {
            let mut active = false;
            {
                let mut s = st.lock().unwrap();
                if req_id == s.active_preview_id
                    && ui.get_view_mode() == 0
                    && s.hover_id.as_deref() == Some(&video_id)
                {
                    s.preview_id = Some(video_id.clone());
                    s.preview_player = Some(player);
                    s.preview_pts_key.clear();
                    active = true;
                }
            }
            if active {
                ui.set_preview_video_id(video_id.into());
            }
        });
    });
}

fn open_video(ui: &MainWindow, state: &Arc<Mutex<AppState>>, video: VideoItem) {
    let algo_on = ui.get_algo_caching();
    let vol = if ui.get_muted() { 0.0 } else { ui.get_volume() };

    ui.set_watch_title(video.title.clone().into());
    ui.set_watch_channel(video.channel.clone().into());
    ui.set_related_videos(ModelRc::new(VecModel::from(Vec::<VideoCardData>::new())));
    ui.set_is_opening_video(true);
    ui.set_is_playing(false);
    ui.set_seek_ratio(0.0);
    ui.set_time_text("0:00 / 0:00".into());
    ui.set_view_mode(1);
    ui.set_hover_video_id(SharedString::new());
    ui.set_preview_video_id(SharedString::new());
    ui.set_status_text(format!("Loading: {}...", video.title).into());

    let play_id = {
        let mut s = state.lock().unwrap();
        clear_player_locked(&mut s);
        stop_hover_preview_locked(&mut s);
        s.paused_from_watch = false;
        if algo_on {
            s.algo_cache.record_watch(&video.id);
            s.home_needs_refresh = true;
        }
        s.active_play_id
    };

    let vid_stream = video.id.clone();
    let ui_weak_s = ui.as_weak();
    let st_s = state.clone();
    std::thread::spawn(move || {
        let result = youtube::resolve_stream_source(&vid_stream, algo_on).and_then(|source| {
            let q = source.default_quality_index();
            let a = source.default_audio_index();
            media::open_player_session(source, q, a, Duration::ZERO, vol, false)
        });
        apply_player_ready(ui_weak_s, st_s, play_id, result);
    });

    let vid_rel = video.id;
    let ui_weak_r = ui.as_weak();
    let st_r = state.clone();
    std::thread::spawn(move || {
        let Ok(videos) = youtube::fetch_related_videos(&vid_rel, algo_on) else {
            return;
        };
        let _ = ui_weak_r.upgrade_in_event_loop(move |ui| {
            let urls: Vec<String>;
            {
                let mut s = st_r.lock().unwrap();
                if play_id != s.active_play_id {
                    return;
                }
                urls = videos.iter().map(|v| v.thumbnail_url.clone()).collect();
                s.related = videos;
            }
            refresh_related_ui(&ui, &st_r);
            spawn_thumb_batch(ui.as_weak(), st_r, urls);
        });
    });
}

fn reload_selected_track(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    new_q: Option<usize>,
    new_a: Option<usize>,
    audio_only: bool,
) {
    let info = {
        let s = state.lock().unwrap();
        s.session.as_ref().map(|sess| {
            let pos = media::player_position(&sess.player);
            (
                sess.source.clone(),
                new_q.unwrap_or(sess.quality_idx),
                new_a.unwrap_or(sess.audio_idx),
                pos,
            )
        })
    };

    if let Some((source, q, a, pos)) = info {
        reload_track_with_source(ui, state, source, q, a, pos, audio_only);
    }
}

fn reload_track_with_source(
    ui: &MainWindow,
    state: &Arc<Mutex<AppState>>,
    source: StreamSource,
    q: usize,
    a: usize,
    resume_at: Duration,
    audio_only: bool,
) {
    let vol = if ui.get_muted() { 0.0 } else { ui.get_volume() };
    ui.set_is_opening_video(!audio_only);
    ui.set_is_playing(false);
    ui.set_status_text(
        if audio_only {
            "Background audio mode..."
        } else {
            "Switching stream..."
        }
        .into(),
    );

    let play_id = {
        let mut s = state.lock().unwrap();
        s.session = None;
        s.last_pts_key.clear();
        s.pending_bg_info = Some((source.clone(), q, a, resume_at));
        s.active_play_id += 1;
        s.active_play_id
    };

    let ui_weak = ui.as_weak();
    let st = state.clone();
    std::thread::spawn(move || {
        let result = media::open_player_session(source, q, a, resume_at, vol, audio_only);
        apply_player_ready(ui_weak, st, play_id, result);
    });
}

fn apply_player_ready(
    ui_weak: Weak<MainWindow>,
    st: Arc<Mutex<AppState>>,
    play_id: u64,
    result: Result<PlayerSession, String>,
) {
    let _ = ui_weak.upgrade_in_event_loop(move |ui| {
        let algo_on = ui.get_algo_caching();
        let mut opts: Option<(Vec<String>, usize, Vec<String>, usize, String)> = None;
        let mut err_msg: Option<String> = None;

        {
            let mut s = st.lock().unwrap();
            if play_id != s.active_play_id {
                return;
            }
            s.pending_bg_info = None;
            match result {
                Ok(sess) => {
                    if algo_on {
                        s.algo_cache.visitor_data = youtube::current_visitor_data();
                        s.algo_cache.save();
                    }
                    let status = if sess.audio_only {
                        "Background audio".to_string()
                    } else {
                        let backend = sess.player.stats().video_backend;
                        format!("Playing (decoder: {backend:?})")
                    };
                    opts = Some((
                        sess.source.quality_labels(),
                        sess.quality_idx,
                        sess.source.audio_labels(),
                        sess.audio_idx,
                        status,
                    ));
                    s.session = Some(sess);
                    s.last_pts_key.clear();
                }
                Err(err) => err_msg = Some(err),
            }
        }

        ui.set_is_opening_video(false);
        if let Some((quals, q_idx, auds, a_idx, status)) = opts {
            let q_model: Vec<SharedString> = quals.into_iter().map(Into::into).collect();
            let a_model: Vec<SharedString> = auds.into_iter().map(Into::into).collect();
            ui.set_quality_options(ModelRc::new(VecModel::from(q_model)));
            ui.set_selected_quality_idx(q_idx as i32);
            ui.set_audio_options(ModelRc::new(VecModel::from(a_model)));
            ui.set_selected_audio_idx(a_idx as i32);
            ui.set_is_playing(true);
            ui.set_status_text(status.into());
        } else if let Some(err) = err_msg {
            ui.set_is_playing(false);
            ui.set_status_text(err.into());
        }
    });
}

fn spawn_thumb_batch(ui_weak: Weak<MainWindow>, st: Arc<Mutex<AppState>>, urls: Vec<String>) {
    let to_fetch: Vec<String> = {
        let mut s = st.lock().unwrap();
        let mut list = Vec::new();
        for url in urls {
            if media::get_cached_thumbnail(&url).is_none() && s.thumbs_in_flight.insert(url.clone())
            {
                list.push(url);
            }
        }
        list
    };

    if to_fetch.is_empty() {
        return;
    }

    std::thread::spawn(move || {
        let mut fetched_any = false;
        for (idx, url) in to_fetch.iter().enumerate() {
            if media::fetch_thumbnail_cached(url).is_some() {
                fetched_any = true;
            }
            if let Ok(mut s) = st.lock() {
                s.thumbs_in_flight.remove(url);
            }
            if fetched_any && (idx + 1) % 4 == 0 {
                let ui_w = ui_weak.clone();
                let st_c = st.clone();
                let _ = ui_w.upgrade_in_event_loop(move |ui| {
                    refresh_feed_ui(&ui, &st_c);
                    refresh_related_ui(&ui, &st_c);
                });
                fetched_any = false;
            }
        }
        if fetched_any {
            let st_c = st.clone();
            let _ = ui_weak.upgrade_in_event_loop(move |ui| {
                refresh_feed_ui(&ui, &st_c);
                refresh_related_ui(&ui, &st_c);
            });
        }
    });
}

fn to_card(v: &VideoItem) -> VideoCardData {
    let cached = media::get_cached_thumbnail(&v.thumbnail_url);
    let (thumbnail, has_thumbnail) = match cached {
        Some(frame) => (frame.to_slint_image(), true),
        None => (slint::Image::default(), false),
    };
    VideoCardData {
        id: v.id.clone().into(),
        title: v.title.clone().into(),
        channel: v.channel.clone().into(),
        duration: v.duration_text.clone().into(),
        thumbnail,
        has_thumbnail,
    }
}

fn refresh_feed_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let redesigned = ui.get_redesigned_home();
    let (is_home, results, shorts) = {
        let s = state.lock().unwrap();
        (
            s.active_tab == FeedTab::Home,
            s.results.clone(),
            s.shorts.clone(),
        )
    };

    if redesigned && is_home && !results.is_empty() {
        let top_count = results.len().min(2);
        let top_cards: Vec<VideoCardData> = results[..top_count].iter().map(to_card).collect();
        let short_cards: Vec<VideoCardData> = shorts.iter().take(4).map(to_card).collect();
        let rest_rows: Vec<VideoRow> = results[top_count..]
            .chunks(3)
            .map(|chunk| VideoRow {
                items: ModelRc::new(VecModel::from(
                    chunk.iter().map(to_card).collect::<Vec<_>>(),
                )),
            })
            .collect();

        ui.set_top_videos(ModelRc::new(VecModel::from(top_cards)));
        ui.set_shorts_list(ModelRc::new(VecModel::from(short_cards)));
        ui.set_feed_rows(ModelRc::new(VecModel::from(rest_rows)));
    } else {
        let rows: Vec<VideoRow> = results
            .chunks(3)
            .map(|chunk| VideoRow {
                items: ModelRc::new(VecModel::from(
                    chunk.iter().map(to_card).collect::<Vec<_>>(),
                )),
            })
            .collect();

        ui.set_top_videos(ModelRc::new(VecModel::from(Vec::<VideoCardData>::new())));
        ui.set_shorts_list(ModelRc::new(VecModel::from(Vec::<VideoCardData>::new())));
        ui.set_feed_rows(ModelRc::new(VecModel::from(rows)));
    }
}

fn refresh_related_ui(ui: &MainWindow, state: &Arc<Mutex<AppState>>) {
    let related = {
        let s = state.lock().unwrap();
        s.related.clone()
    };
    let cards: Vec<VideoCardData> = related.iter().map(to_card).collect();
    ui.set_related_videos(ModelRc::new(VecModel::from(cards)));
}

fn clear_player_locked(s: &mut AppState) {
    s.active_play_id += 1;
    s.minimized_audio_mode = false;
    s.pending_bg_info = None;
    s.session = None;
    s.related.clear();
    s.last_pts_key.clear();
}

fn stop_hover_preview_locked(s: &mut AppState) {
    s.active_preview_id += 1;
    s.requested_preview_id = None;
    s.preview_id = None;
    s.preview_player = None;
    s.preview_pts_key.clear();
}

fn state_lock(st: &Arc<Mutex<AppState>>) -> std::sync::MutexGuard<'_, AppState> {
    st.lock().unwrap()
}

fn fmt_secs(total: u64) -> String {
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
