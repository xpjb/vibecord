pub mod admin;
pub mod db;
pub mod hub;
pub mod public;

use axum::{
    Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use db::{Store, StoreError};
use hub::Hub;
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;
use vibecord_proto::{ErrorResponse, IceServer};

pub struct ServerConfig {
    pub server_name: String,
    pub public_listen: SocketAddr,
    pub admin_listen: SocketAddr,
    pub public_url: String,
    pub data_dir: PathBuf,
    pub web_dir: PathBuf,
    pub fonts_dir: PathBuf,
    pub releases_dir: PathBuf,
    pub ice_servers: Vec<IceServer>,
}

pub fn default_ice_servers() -> Vec<IceServer> {
    vec![IceServer {
        urls: vec![
            "stun:stun.l.google.com:19302".into(),
            "stun:stun1.l.google.com:19302".into(),
        ],
        username: None,
        credential: None,
    }]
}

pub struct AppState {
    pub server_name: String,
    pub store: Store,
    pub hub: Hub,
    pub public_url: String,
    pub web_dir: PathBuf,
    pub fonts_dir: PathBuf,
    pub releases_dir: PathBuf,
    pub ice_servers: Vec<IceServer>,
    pub login_failures: Mutex<HashMap<String, Vec<i64>>>,
}

impl AppState {
    pub fn open(config: &ServerConfig) -> Result<Arc<Self>, StoreError> {
        let store = Store::open(&config.data_dir)?;
        Ok(Arc::new(Self {
            server_name: config.server_name.clone(),
            store,
            hub: Hub::new(),
            public_url: config.public_url.clone(),
            web_dir: config.web_dir.clone(),
            fonts_dir: config.fonts_dir.clone(),
            releases_dir: config.releases_dir.clone(),
            ice_servers: config.ice_servers.clone(),
            login_failures: Mutex::new(HashMap::new()),
        }))
    }
}

pub fn build_public_router(state: Arc<AppState>) -> Router {
    public::router(state)
}

pub fn build_admin_router(state: Arc<AppState>) -> Router {
    admin::router(state)
}

pub async fn serve(config: ServerConfig) -> Result<(), String> {
    let state = AppState::open(&config).map_err(|e| format!("failed to open store: {e:?}"))?;
    let public_listener = TcpListener::bind(config.public_listen)
        .await
        .map_err(|e| format!("bind public {}: {e}", config.public_listen))?;
    let admin_listener = TcpListener::bind(config.admin_listen)
        .await
        .map_err(|e| format!("bind admin {}: {e}", config.admin_listen))?;

    log::info!(
        "vibecordd listening: public={} admin={} public_url={}",
        public_listener.local_addr().unwrap(),
        admin_listener.local_addr().unwrap(),
        state.public_url
    );

    let pub_app = build_public_router(state.clone());
    let adm_app = build_admin_router(state);

    tokio::select! {
        res = axum::serve(public_listener, pub_app) => res.map_err(|e| e.to_string()),
        res = axum::serve(admin_listener, adm_app) => res.map_err(|e| e.to_string()),
        _ = tokio::signal::ctrl_c() => {
            log::info!("shutdown signal received");
            Ok(())
        }
    }
}

pub(crate) fn error_response(err: StoreError) -> Response {
    let (status, code, message) = match err {
        StoreError::BadRequest(c, m) => (StatusCode::BAD_REQUEST, c, m),
        StoreError::Unauthorized(c, m) => (StatusCode::UNAUTHORIZED, c, m),
        StoreError::Forbidden(c, m) => (StatusCode::FORBIDDEN, c, m),
        StoreError::NotFound(c, m) => (StatusCode::NOT_FOUND, c, m),
        StoreError::Conflict(c, m) => (StatusCode::CONFLICT, c, m),
        StoreError::TooManyRequests(c, m) => (StatusCode::TOO_MANY_REQUESTS, c, m),
        StoreError::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error", m),
    };
    (
        status,
        Json(ErrorResponse {
            code: code.into(),
            message,
        }),
    )
        .into_response()
}
