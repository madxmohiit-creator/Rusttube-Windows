use crate::youtube::VideoItem;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct AlgoCache {
    pub visitor_data: Option<String>,
    pub watched_ids: Vec<String>,
    pub search_queries: Vec<String>,
    pub cached_home: Vec<VideoItem>,
}

impl AlgoCache {
    pub fn file_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("rusttube").join("algo_cache.json")
    }

    pub fn load() -> Self {
        let path = Self::file_path();
        let Ok(bytes) = std::fs::read(&path) else {
            return Self::default();
        };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
            return Self::default();
        };

        let visitor_data = val
            .get("visitor_data")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let watched_ids = val
            .get("watched_ids")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let search_queries = val
            .get("search_queries")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let cached_home = val
            .get("cached_home")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        Some(VideoItem {
                            id: item.get("id")?.as_str()?.to_string(),
                            title: item.get("title")?.as_str()?.to_string(),
                            channel: item.get("channel")?.as_str()?.to_string(),
                            duration_text: item
                                .get("duration_text")
                                .and_then(|d| d.as_str())
                                .unwrap_or("")
                                .to_string(),
                            thumbnail_url: item.get("thumbnail_url")?.as_str()?.to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Self {
            visitor_data,
            watched_ids,
            search_queries,
            cached_home,
        }
    }

    pub fn save(&self) {
        let path = Self::file_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let payload = json!({
            "visitor_data": self.visitor_data,
            "watched_ids": self.watched_ids,
            "search_queries": self.search_queries,
            "cached_home": self.cached_home.iter().map(|v| json!({
                "id": v.id,
                "title": v.title,
                "channel": v.channel,
                "duration_text": v.duration_text,
                "thumbnail_url": v.thumbnail_url,
            })).collect::<Vec<_>>()
        });

        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn record_watch(&mut self, video_id: &str) {
        self.watched_ids.retain(|id| id != video_id);
        self.watched_ids.insert(0, video_id.to_string());
        self.watched_ids.truncate(12);
        self.save();
    }

    pub fn record_search(&mut self, query: &str) {
        let q = query.trim();
        if q.is_empty() {
            return;
        }
        self.search_queries.retain(|x| !x.eq_ignore_ascii_case(q));
        self.search_queries.insert(0, q.to_string());
        self.search_queries.truncate(6);
        self.save();
    }

    pub fn set_cached_home(&mut self, items: &[VideoItem]) {
        self.cached_home = items.iter().take(36).cloned().collect();
        self.save();
    }

    pub fn clear(&mut self) {
        *self = Self::default();
        let path = Self::file_path();
        let _ = std::fs::remove_file(path);
    }
}
