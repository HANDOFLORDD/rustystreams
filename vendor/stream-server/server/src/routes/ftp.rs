use crate::routes::compat;
use crate::state::AppState;
use axum::{Router, response::Response, routing::get};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/create", get(ftp_unsupported).post(ftp_unsupported))
        .route("/create/{key}", get(ftp_unsupported).post(ftp_unsupported))
        .route("/stream", get(ftp_unsupported))
        .route("/stream/{key}/{*file}", get(ftp_unsupported))
        .route("/{filename}", get(ftp_unsupported))
}

async fn ftp_unsupported() -> Response {
    compat::unsupported("FTP compatibility routes")
}
