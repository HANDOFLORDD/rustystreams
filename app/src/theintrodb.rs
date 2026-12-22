use std::{sync::OnceLock, time::Duration};

use anyhow::Context;

/// TheIntroDB API v4 (v2/v3 are frozen and stop working on 18 Jan 2027).
const API_MEDIA_URL: &str = "https://api.theintrodb.org/v4/media";

#[derive(Clone, Debug, PartialEq)]
pub struct TidbSegment {
    pub segment_type: String,
    pub start_secs: f64,
    pub end_secs: f64,
}

#[derive(serde::Deserialize)]
struct TidbResponseSegment {
    start_ms: Option<f64>,
    end_ms: Option<f64>,
}

#[derive(serde::Deserialize)]
struct TidbResponse {
    intro: Option<Vec<TidbResponseSegment>>,
    recap: Option<Vec<TidbResponseSegment>>,
    credits: Option<Vec<TidbResponseSegment>>,
    preview: Option<Vec<TidbResponseSegment>>,
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not configure TheIntroDB HTTP client; using defaults");
                reqwest::Client::new()
            })
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the TheIntroDB query parameters one-to-one; a request struct would be built and destructured at a single call site"
)]
pub fn fetch_segments(
    runtime_handle: &tokio::runtime::Handle,
    api_key: String,
    id_type: &'static str,
    media_id: String,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
    on_complete: impl FnOnce(Vec<TidbSegment>) + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    runtime_handle.spawn(async move {
        let segments =
            request_segments(&api_key, id_type, &media_id, season, episode, duration_secs)
                .await
                .unwrap_or_else(|error| {
                    // Optional enrichment: a missing/blocked API must never
                    // spam the log or interrupt playback.
                    tracing::debug!(%error, "TheIntroDB request failed");
                    Vec::new()
                });
        on_complete(segments);
    })
}

fn request_url(
    id_type: &str,
    media_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
) -> anyhow::Result<url::Url> {
    // v4 accepts tvdb_id / tmdb_id / imdb_id with the same query names.
    let mut url = url::Url::parse(API_MEDIA_URL).context("invalid TheIntroDB endpoint")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("duration_ms", &(duration_secs.max(0) * 1_000).to_string());
        query.append_pair(id_type, media_id);
        if let (Some(season), Some(episode)) = (season, episode) {
            query.append_pair("season", &season.to_string());
            query.append_pair("episode", &episode.to_string());
        }
    }
    Ok(url)
}

async fn request_segments(
    api_key: &str,
    id_type: &str,
    media_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    duration_secs: i64,
) -> anyhow::Result<Vec<TidbSegment>> {
    let url = request_url(id_type, media_id, season, episode, duration_secs)?;

    tracing::debug!(%url, "fetching TheIntroDB v4 segments");
    let mut request = client()
        .get(url)
        .header("User-Agent", "TheIntroDB RustyStreams Client");
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }
    let response = request
        .send()
        .await
        .context("could not reach TheIntroDB")?
        .error_for_status()
        .context("TheIntroDB returned an error status")?;
    let response = response
        .json::<TidbResponse>()
        .await
        .context("could not decode TheIntroDB response")?;

    let mut segments = Vec::new();
    append_segments(&mut segments, response.intro, "intro", duration_secs);
    append_segments(&mut segments, response.recap, "recap", duration_secs);
    append_segments(&mut segments, response.credits, "credits", duration_secs);
    append_segments(&mut segments, response.preview, "preview", duration_secs);
    if !segments.is_empty() {
        tracing::info!(count = segments.len(), "loaded TheIntroDB skip segments");
    }
    Ok(segments)
}

fn append_segments(
    segments: &mut Vec<TidbSegment>,
    source: Option<Vec<TidbResponseSegment>>,
    segment_type: &str,
    duration_secs: i64,
) {
    let Some(source) = source else {
        return;
    };
    let max_span = match segment_type {
        "credits" => 600.0,
        _ => 360.0,
    };
    segments.extend(source.into_iter().filter_map(|segment| {
        let start_secs = segment.start_ms.unwrap_or_default().max(0.0) / 1_000.0;
        let end_secs = segment
            .end_ms
            .map(|milliseconds| milliseconds / 1_000.0)
            .unwrap_or(duration_secs as f64);
        let span = end_secs - start_secs;
        if span >= 5.0 && span <= max_span {
            Some(TidbSegment {
                segment_type: segment_type.to_owned(),
                start_secs,
                end_secs,
            })
        } else {
            None
        }
    }));
}

pub fn check_active_segment(current_time: f64, segments: &[TidbSegment]) -> Option<&TidbSegment> {
    segments
        .iter()
        .find(|segment| current_time >= segment.start_secs && current_time < segment.end_secs)
}

#[cfg(test)]
mod tests {
    use super::{TidbSegment, check_active_segment, request_url};

    #[test]
    fn request_url_targets_the_v4_media_endpoint() {
        let url = request_url("imdb_id", "tt1254207", None, None, 7_200).expect("valid url");
        assert_eq!(url.host_str(), Some("api.theintrodb.org"));
        assert_eq!(url.path(), "/v4/media");
        let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert!(query.contains(&("duration_ms".to_owned(), "7200000".to_owned())));
        assert!(query.contains(&("imdb_id".to_owned(), "tt1254207".to_owned())));
        assert!(!query.iter().any(|(key, _)| key == "season" || key == "episode"));

        let episode = request_url("tmdb_id", "1399", Some(1), Some(2), 3_600).expect("valid url");
        let query: Vec<(String, String)> = episode.query_pairs().into_owned().collect();
        assert!(query.contains(&("tmdb_id".to_owned(), "1399".to_owned())));
        assert!(query.contains(&("season".to_owned(), "1".to_owned())));
        assert!(query.contains(&("episode".to_owned(), "2".to_owned())));
    }

    #[test]
    fn active_segment_uses_inclusive_start_and_exclusive_end() {
        let segments = [TidbSegment {
            segment_type: "intro".to_owned(),
            start_secs: 10.0,
            end_secs: 20.0,
        }];

        assert_eq!(
            check_active_segment(10.0, &segments).map(|segment| segment.segment_type.as_str()),
            Some("intro")
        );
        assert!(check_active_segment(20.0, &segments).is_none());
    }
}
