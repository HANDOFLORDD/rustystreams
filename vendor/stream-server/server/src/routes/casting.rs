use crate::net_guard;
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use std::process::Stdio;
use tokio::process::Command;
use tokio_util::io::ReaderStream;
use url::Url;

#[derive(Debug, Deserialize)]
pub struct TranscodeParams {
    pub video: String,
    pub time: Option<f64>,
    #[serde(rename = "audioTrack")]
    pub _audio_track: Option<usize>,
    pub fmp4: Option<String>,
    pub _subtitles: Option<String>,
    #[serde(rename = "subtitlesDelay")]
    pub _subtitles_delay: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct PlayerParams {
    pub source: Option<String>,
    pub paused: Option<String>,
    pub time: Option<f64>,
    pub volume: Option<f32>,
    pub stop: Option<String>,
    #[serde(rename = "audioTrack")]
    pub audio_track: Option<usize>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_devices))
        .route("/transcode", get(transcode))
        .route("/convert", get(transcode))
        .route("/{devID}", get(get_device))
        .route("/{devID}/player", get(player_control).post(player_control))
}

pub async fn list_devices(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl IntoResponse {
    let devices = state.devices.read().await;
    Json(devices.clone())
}

pub async fn get_device(Path(dev_id): Path<String>) -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        format!("Device {} not found", dev_id),
    )
        .into_response()
}

fn parse_validated_video_url(raw: &str) -> Result<Url, (StatusCode, &'static str)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err((StatusCode::BAD_REQUEST, "Invalid video URL"));
    }
    let url = Url::parse(trimmed).map_err(|_| (StatusCode::BAD_REQUEST, "Invalid video URL"))?;
    net_guard::validate_url_syntax(&url)
        .map_err(|_| (StatusCode::FORBIDDEN, "Blocked video URL"))?;
    Ok(url)
}

pub async fn transcode(Query(params): Query<TranscodeParams>) -> Response {
    let parsed_url = match parse_validated_video_url(&params.video) {
        Ok(url) => url,
        Err((status, msg)) => return (status, msg).into_response(),
    };
    if let Err(err) = net_guard::resolve_and_validate_url(&parsed_url).await {
        return (err.status_code(), format!("Blocked video URL: {}", err.message())).into_response();
    }
    let video_url: String = parsed_url.into();
    let offset = params
        .time
        .filter(|t| t.is_finite() && *t >= 0.0)
        .unwrap_or(0.0);
    let is_fmp4 = params.fmp4.is_some();

    let mut args = vec![
        "-nostdin".to_string(),
        "-protocol_whitelist".to_string(),
        "http,https,tcp,tls".to_string(),
        "-copyts".to_string(),
        "-ss".to_string(),
        offset.to_string(),
        "-i".to_string(),
        video_url,
    ];

    args.extend(vec![
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "ultrafast".to_string(),
        "-tune".to_string(),
        "zerolatency".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-threads".to_string(),
        "0".to_string(),
    ]);

    if is_fmp4 {
        args.extend(vec![
            "-movflags".to_string(),
            "frag_keyframe+empty_moov".to_string(),
            "-f".to_string(),
            "mp4".to_string(),
        ]);
    } else {
        args.extend(vec!["-f".to_string(), "matroska".to_string()]);
    }

    args.push("pipe:1".to_string());

    let mut cmd = Command::new("ffmpeg");
    crate::hide_tokio_console_window(&mut cmd);
    cmd.kill_on_drop(true)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to spawn ffmpeg: {}", e),
            )
                .into_response();
        }
    };

    let stdout = child.stdout.take().expect("Failed to open stdout");
    let stream = ReaderStream::new(stdout);

    let content_type = if is_fmp4 {
        "video/mp4"
    } else {
        "video/x-matroska"
    };

    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::TRANSFER_ENCODING, "chunked")
        .header("transferMode.dlna.org", "Streaming")
        .header(
            "contentFeatures.dlna.org",
            "DLNA.ORG_OP=01;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01300000000000000000000000000000",
        )
        .body(axum::body::Body::from_stream(stream))
        .unwrap()
}

pub async fn player_control(
    method: axum::http::Method,
    Path(dev_id): Path<String>,
    Query(query_params): Query<PlayerParams>,
    body: Option<Json<PlayerParams>>,
) -> impl IntoResponse {
    let params = if method == axum::http::Method::POST {
        body.map(|Json(b)| b).unwrap_or(query_params)
    } else {
        query_params
    };

    let response_json = json!({
        "deviceId": dev_id,
        "status": "not_implemented",
        "params": {
            "source": params.source,
            "paused": params.paused,
            "time": params.time,
            "volume": params.volume,
            "stop": params.stop,
            "audio_track": params.audio_track
        }
    });

    Json(response_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcode_rejects_local_files_flags_and_ssrf_targets() {
        for bad in [
            "",
            "-f lavfi",
            "/etc/passwd",
            "C:\\Windows\\win.ini",
            "file:///etc/passwd",
            "concat:/etc/passwd",
            "http://127.0.0.1:11470/settings",
            "http://169.254.169.254/latest/meta-data/",
        ] {
            assert!(
                parse_validated_video_url(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
        assert!(parse_validated_video_url("https://example.com/movie.mkv").is_ok());
    }
}
