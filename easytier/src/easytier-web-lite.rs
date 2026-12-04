//! Local single-node Web control panel for EasyTier.
//!
//! Serves the official `easytier-frontend-lib` UI (the same components the
//! desktop GUI and Android app use) as a web page, and bridges its
//! `RemoteClient` calls to a local `easytier-core` over its `rpc-portal`.
//!
//! ```text
//! browser --HTTP/JSON--> easytier-web-lite --(rpc tunnel)--> easytier-core:15888
//! ```
//!
//! No account, no central server: it talks to one local core, like the desktop
//! app in "normal" mode.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::Context as _;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use easytier::{
    common::config::{ConfigLoader as _, NetworkConfigExt as _, TomlConfigLoader},
    proto::rpc::standalone::runtime_rpc_dialer,
    utils::panic::setup_panic_handler,
};
use easytier_core::{
    connectivity::protocol::raw::TunnelDialer as _,
    management::{
        application_client::{
            ApplicationClient, ConfigRepository, ManagementHost, PersistedConfigSource,
            StoredConfig,
        },
        remote_client::{
            GetNetworkMetasResponse, ListNetworkInstanceIdsJsonResp, RemoteClientError,
            RemoteClientManager as _,
        },
    },
};
use easytier_proto::api::config::{ConfigPatchAction, VpnPortalClientPatch};
use easytier_proto::api::manage::NetworkConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Headless host: no platform events, no TUN ownership.
#[derive(Clone)]
struct HeadlessHost;

#[async_trait::async_trait]
impl ManagementHost for HeadlessHost {
    fn emit<S: serde::Serialize + Clone>(&self, _event: &str, _payload: S) -> anyhow::Result<()> {
        Ok(())
    }
    fn shared_tun(&self) -> bool {
        false
    }
    async fn observe_instance(&self, _instance_id: uuid::Uuid) {}
}

type Client = ApplicationClient<HeadlessHost>;
type ClientResult<T> = Result<T, RemoteClientError<anyhow::Error>>;

/// File-backed config persistence (single JSON file).
struct FileRepository {
    path: PathBuf,
    inner: Mutex<RepoState>,
}

#[derive(Default, Serialize, Deserialize)]
struct RepoState {
    #[serde(default)]
    configs: Vec<StoredConfig>,
    #[serde(default)]
    enabled: Vec<String>,
}

impl FileRepository {
    fn load(path: PathBuf) -> anyhow::Result<Self> {
        let state = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<RepoState>(&s).ok())
            .unwrap_or_default();
        Ok(Self {
            path,
            inner: Mutex::new(state),
        })
    }
    fn flush(&self, s: &RepoState) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&self.path, serde_json::to_vec_pretty(s)?)?;
        Ok(())
    }
}

impl ConfigRepository for FileRepository {
    fn load_or_import(&self, legacy: &[StoredConfig]) -> anyhow::Result<Vec<StoredConfig>> {
        let mut s = self.inner.lock().unwrap();
        if s.configs.is_empty() && !legacy.is_empty() {
            s.configs = legacy.to_vec();
        }
        Ok(s.configs.clone())
    }
    fn save_configs(&self, configs: &[StoredConfig]) -> anyhow::Result<()> {
        let mut s = self.inner.lock().unwrap();
        s.configs = configs.to_vec();
        self.flush(&s)
    }
    fn save_enabled(&self, ids: &[String]) -> anyhow::Result<()> {
        let mut s = self.inner.lock().unwrap();
        s.enabled = ids.to_vec();
        self.flush(&s)
    }
    fn load_desired_enabled(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.inner.lock().unwrap().enabled.clone())
    }
}

struct App {
    client_slot: Mutex<Option<Arc<Client>>>,
    repo: Arc<dyn ConfigRepository>,
    rpc_url: String,
}

impl App {
    /// Clone the client handle; error if not connected.
    fn client(&self) -> Result<Arc<Client>, ApiError> {
        self.client_slot.lock().unwrap().clone().ok_or_else(|| {
            ApiError(format!(
                "未连接到 core（{}）。请确认 easytier-core 在运行，或调用 reconnect。",
                self.rpc_url
            ))
        })
    }
    async fn reconnect(&self) -> anyhow::Result<()> {
        let c = connect(&self.rpc_url, self.repo.clone()).await?;
        *self.client_slot.lock().unwrap() = Some(Arc::new(c));
        // Core restarted (or came up late): replay the networks the user had
        // enabled so the panel matches the durable intent without a manual click.
        if let Err(e) = self.restore_desired().await {
            eprintln!("[web-lite] restore desired networks failed: {e:#}");
        }
        Ok(())
    }

    /// Re-run every network marked enabled in the durable state file.
    ///
    /// A blank `--no-listener` core starts with no network; unlike the desktop
    /// GUI, this bridge has no platform reconciler, so on connect we replay the
    /// persisted `desired_enabled` set. `load_configs` is idempotent (already
    /// running instances are left untouched), so this is safe to call on every
    /// (re)connect.
    async fn restore_desired(&self) -> anyhow::Result<()> {
        let configs = self
            .repo
            .load_or_import(&[])
            .context("load stored configs")?;
        let enabled = self
            .repo
            .load_desired_enabled()
            .context("load desired enabled list")?;
        if enabled.is_empty() || configs.is_empty() {
            return Ok(());
        }
        let c = self
            .client_slot
            .lock()
            .unwrap()
            .clone()
            .context("not connected to core")?;
        c.load_configs(headless(), configs, enabled)
            .await
            .context("replay desired networks")?;
        Ok(())
    }
}

fn headless() -> HeadlessHost {
    HeadlessHost
}

async fn connect(url: &str, repo: Arc<dyn ConfigRepository>) -> anyhow::Result<Client> {
    let parsed: url::Url = url.parse().context("bad rpc url")?;
    let tunnel = runtime_rpc_dialer(parsed)
        .connect()
        .await
        .context("connect to core rpc-portal")?;
    let mut slot: Option<Client> = None;
    Client::connect_or_reconnect(&mut slot, tunnel, Some(repo))?;
    slot.context("client slot empty")
}

/// Run a `RemoteClientManager` call, reconnecting once if the session dropped.
async fn call<T, F, Fut>(app: &App, f: F) -> Result<T, ApiError>
where
    F: Fn(Arc<Client>) -> Fut + Clone,
    Fut: std::future::Future<Output = ClientResult<T>>,
{
    let c = app.client()?;
    match f(c).await {
        Ok(v) => Ok(v),
        Err(RemoteClientError::RpcError(_)) => {
            // session likely dropped with core restart; reconnect and retry once
            app.reconnect().await.map_err(err)?;
            let c = app.client()?;
            f(c).await.map_err(err)
        }
        Err(e) => Err(err(e)),
    }
}
// ---- error helper ----
struct ApiError(String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": self.0 })),
        )
            .into_response()
    }
}
fn err<E: std::fmt::Display>(e: E) -> ApiError {
    ApiError(e.to_string())
}

fn uuid(s: &str) -> Result<uuid::Uuid, ApiError> {
    s.parse().map_err(err)
}

// ---- request bodies ----
#[derive(Deserialize)]
struct ConfigBody {
    config: NetworkConfig,
}
#[derive(Deserialize)]
struct RunBody {
    config: NetworkConfig,
    #[serde(default)]
    #[allow(dead_code)]
    save: bool,
}
#[derive(Deserialize)]
struct InstBody {
    inst_id: String,
}
#[derive(Deserialize)]
struct StateBody {
    inst_id: String,
    disabled: bool,
}
#[derive(Deserialize)]
struct VpnPatchBody {
    inst_id: String,
    action: String,
    #[serde(default)]
    client: Option<easytier_proto::api::manage::VpnPortalClientConfig>,
    #[serde(default)]
    name: Option<String>,
}
#[derive(Deserialize)]
struct MetasBody {
    instance_ids: Vec<String>,
}

// ---- handlers ----
async fn h_validate(
    State(app): State<Arc<App>>,
    Json(b): Json<ConfigBody>,
) -> Result<Json<Value>, ApiError> {
    let r = call(&app, |c| {
        let cfg = b.config.clone();
        async move { c.handle_validate_config(headless(), cfg).await }
    })
    .await?;
    Ok(Json(serde_json::to_value(r).map_err(err)?))
}

async fn h_run(
    State(app): State<Arc<App>>,
    Json(b): Json<RunBody>,
) -> Result<Json<Value>, ApiError> {
    call(&app, |c| {
        let cfg = b.config.clone();
        async move { c.handle_run_network_instance(headless(), cfg, true).await }
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn h_list_ids(
    State(app): State<Arc<App>>,
) -> Result<Json<ListNetworkInstanceIdsJsonResp>, ApiError> {
    let r = call(&app, |c| async move {
        c.handle_list_network_instance_ids(headless()).await
    })
    .await?;
    Ok(Json(r))
}

async fn h_info(
    State(app): State<Arc<App>>,
    Json(b): Json<InstBody>,
) -> Result<Json<Value>, ApiError> {
    let id = uuid(&b.inst_id)?;
    let r = call(&app, |c| async move {
        c.handle_collect_network_info(headless(), Some(vec![id]))
            .await
    })
    .await?;
    Ok(Json(serde_json::to_value(r).map_err(err)?))
}

async fn h_get_config(
    State(app): State<Arc<App>>,
    Json(b): Json<InstBody>,
) -> Result<Json<NetworkConfig>, ApiError> {
    let id = uuid(&b.inst_id)?;
    let r = call(&app, |c| async move {
        c.handle_get_network_config(headless(), id).await
    })
    .await?;
    Ok(Json(r))
}

async fn h_save_config(
    State(app): State<Arc<App>>,
    Json(b): Json<ConfigBody>,
) -> Result<Json<Value>, ApiError> {
    let cfg = b.config;
    // A brand-new config may not carry an instance_id yet; core assigns it.
    let id = cfg
        .instance_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(uuid)
        .transpose()?
        .unwrap_or_else(uuid::Uuid::nil);
    call(&app, |c| {
        let cfg = cfg.clone();
        async move { c.handle_save_network_config(headless(), id, cfg).await }
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn h_delete(
    State(app): State<Arc<App>>,
    Json(b): Json<InstBody>,
) -> Result<Json<Value>, ApiError> {
    let id = uuid(&b.inst_id)?;
    call(&app, |c| async move {
        c.handle_remove_network_instances(headless(), vec![id])
            .await
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn h_set_state(
    State(app): State<Arc<App>>,
    Json(b): Json<StateBody>,
) -> Result<Json<Value>, ApiError> {
    let id = uuid(&b.inst_id)?;
    call(&app, |c| async move {
        c.handle_update_network_state(headless(), id, b.disabled)
            .await
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn h_metas(
    State(app): State<Arc<App>>,
    Json(b): Json<MetasBody>,
) -> Result<Json<GetNetworkMetasResponse>, ApiError> {
    let ids: Vec<uuid::Uuid> = b
        .instance_ids
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    let r = call(&app, move |c| {
        let ids = ids.clone();
        async move { c.handle_get_network_metas(headless(), ids).await }
    })
    .await?;
    Ok(Json(r))
}

async fn h_vpn_patch(
    State(app): State<Arc<App>>,
    Json(b): Json<VpnPatchBody>,
) -> Result<Json<Value>, ApiError> {
    use easytier_proto::api::manage::VpnPortalClientConfig;
    let id = uuid(&b.inst_id)?;
    let patch = match b.action.to_ascii_lowercase().as_str() {
        "add" => VpnPortalClientPatch {
            action: ConfigPatchAction::Add as i32,
            client: Some(b.client.clone().unwrap_or_default()),
        },
        "remove" => VpnPortalClientPatch {
            action: ConfigPatchAction::Remove as i32,
            client: Some(VpnPortalClientConfig {
                name: b.name.clone().unwrap_or_default(),
                virtual_ip: String::new(),
                groups: Vec::new(),
            }),
        },
        "clear" => VpnPortalClientPatch {
            action: ConfigPatchAction::Clear as i32,
            client: None,
        },
        other => return Err(ApiError(format!("bad vpn patch action: {other}"))),
    };
    call(&app, move |c| {
        let patch = patch.clone();
        async move {
            c.handle_patch_vpn_portal_clients(headless(), id, vec![patch])
                .await
        }
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn h_vpn_info(
    State(app): State<Arc<App>>,
    Json(b): Json<InstBody>,
) -> Result<Json<Value>, ApiError> {
    // vpn portal info is an instance RPC; route through the shared rpc client.
    let id = uuid(&b.inst_id)?;
    let v = call(&app, move |c| async move {
        let manager = c.rpc_manager.clone();
        let client = manager
            .rpc_client()
            .scoped_client::<easytier_proto::api::instance::VpnPortalRpcClientFactory<
                easytier_proto::rpc_types::controller::BaseController,
            >>(1, 1, String::new());
        use easytier_proto::api::instance::{
            GetVpnPortalInfoRequest, InstanceIdentifier, instance_identifier,
        };
        client
            .get_vpn_portal_info(
                easytier_proto::rpc_types::controller::BaseController::default(),
                GetVpnPortalInfoRequest {
                    instance: Some(InstanceIdentifier {
                        selector: Some(instance_identifier::Selector::Id(id.into())),
                    }),
                },
            )
            .await
            .map(|r| r.vpn_portal_info)
            .map_err(RemoteClientError::RpcError)
    })
    .await?;
    Ok(Json(json!({ "vpn_portal_info": v })))
}

async fn h_generate(
    State(_app): State<Arc<App>>,
    Json(b): Json<ConfigBody>,
) -> Result<Json<Value>, ApiError> {
    let toml = b.config.gen_config().map_err(err)?;
    Ok(Json(json!({ "toml_config": toml.dump() })))
}

async fn h_parse(
    State(_app): State<Arc<App>>,
    Json(b): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let toml_str = b
        .get("toml_config")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let loader = TomlConfigLoader::new_from_str(toml_str).map_err(err)?;
    let cfg = NetworkConfig::new_from_config(&loader).map_err(err)?;
    Ok(Json(json!({ "config": cfg })))
}

async fn h_status(State(app): State<Arc<App>>) -> Result<Json<Value>, ApiError> {
    let connected = app.client_slot.lock().unwrap().is_some();
    let (running, desired) = if let Ok(c) = app.client() {
        let s = c.management_status();
        (s.running_instances, s.desired_enabled)
    } else {
        (vec![], vec![])
    };
    Ok(Json(json!({
        "ok": connected,
        "connected": connected,
        "running_instances": running,
        "desired_enabled": desired,
    })))
}

async fn h_reconnect(State(app): State<Arc<App>>) -> Result<Json<Value>, ApiError> {
    app.reconnect().await.map_err(err)?;
    Ok(Json(json!({ "ok": true })))
}

/// The official frontend reads `/api_meta.js` to learn its API origin. Serving
/// an empty origin keeps all requests same-origin (our bridge).
async fn h_api_meta() -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .body(Body::from(
            "window.api_meta = { api_host: '' }; window.API_META = { api_host: '' };",
        ))
        .unwrap()
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> std::process::ExitCode {
    setup_panic_handler();
    rust_i18n::i18n!("locales", fallback = "en");

    let args: Vec<String> = std::env::args().collect();
    let arg = |flag: &str| -> Option<String> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let bind = arg("--bind").unwrap_or_else(|| "127.0.0.1".into());
    let port: u16 = arg("--port").and_then(|p| p.parse().ok()).unwrap_or(8919);
    let rpc_url = arg("--rpc-portal").unwrap_or_else(|| "tcp://127.0.0.1:15888".into());
    let static_dir = arg("--static")
        .or_else(|| std::env::var("ET_WEB_LITE_STATIC").ok())
        .unwrap_or_else(|| "punch-fusion/web-lite/dist".into());
    let state_path = arg("--state")
        .or_else(|| std::env::var("ET_WEB_LITE_STATE").ok())
        .unwrap_or_else(|| "/tmp/easytier-web-lite.json".into());

    let repo: Arc<dyn ConfigRepository> = match FileRepository::load(PathBuf::from(&state_path)) {
        Ok(r) => Arc::new(r),
        Err(e) => {
            eprintln!("[web-lite] state file error: {e:#}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let initial = match connect(&rpc_url, repo.clone()).await {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            eprintln!(
                "[web-lite] initial connect to {rpc_url} failed: {e:#} (core can be started later; the UI reconnects)"
            );
            None
        }
    };

    let app = Arc::new(App {
        client_slot: Mutex::new(initial),
        repo,
        rpc_url: rpc_url.clone(),
    });

    // If we connected at startup, replay persisted networks right away; otherwise
    // `h_reconnect` does it when the core comes up later.
    if let Err(e) = app.restore_desired().await {
        eprintln!("[web-lite] initial restore desired networks failed: {e:#}");
    }

    let api = Router::new()
        .route("/api/status", get(h_status))
        .route("/api_meta.js", get(h_api_meta))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/reconnect", post(h_reconnect))
        .route("/api/validate_config", post(h_validate))
        .route("/api/run_network", post(h_run))
        .route(
            "/api/list_network_instance_ids",
            get(h_list_ids).post(h_list_ids),
        )
        .route("/api/get_network_info", post(h_info))
        .route("/api/get_network_config", post(h_get_config))
        .route("/api/save_config", post(h_save_config))
        .route("/api/delete_network", post(h_delete))
        .route("/api/update_network_instance_state", post(h_set_state))
        .route("/api/get_network_metas", post(h_metas))
        .route("/api/generate_config", post(h_generate))
        .route("/api/parse_config", post(h_parse))
        .route("/api/patch_vpn_portal_clients", post(h_vpn_patch))
        .route("/api/get_vpn_portal_info", post(h_vpn_info))
        .with_state(app);

    let router = api.fallback_service(serve_static(static_dir.clone()));

    let addr = format!("{bind}:{port}");
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[web-lite] bind {addr} failed: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("[web-lite] http://{addr}  (core rpc {rpc_url}, static {static_dir})");
    if let Err(e) = axum::serve(listener, router).await {
        eprintln!("[web-lite] serve error: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// Minimal static file service for the built frontend dist.
fn serve_static(dir: String) -> axum::routing::method_routing::MethodRouter {
    get(move |uri: Uri| {
        let dir = dir.clone();
        async move {
            let mut rel = uri.path().trim_start_matches('/').to_string();
            if rel.is_empty() {
                rel = "index.html".into();
            }
            if rel.contains("..") {
                return (StatusCode::BAD_REQUEST, "bad path").into_response();
            }
            let path = Path::new(&dir).join(&rel);
            match tokio::fs::read(&path).await {
                Ok(bytes) => {
                    let ctype = match path.extension().and_then(|e| e.to_str()) {
                        Some("html") => "text/html; charset=utf-8",
                        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
                        Some("css") => "text/css; charset=utf-8",
                        Some("json") => "application/json",
                        Some("svg") => "image/svg+xml",
                        Some("png") => "image/png",
                        Some("ico") => "image/x-icon",
                        Some("woff2") => "font/woff2",
                        _ => "application/octet-stream",
                    };
                    let mut resp = Response::new(Body::from(bytes));
                    resp.headers_mut()
                        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
                    resp
                }
                Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
            }
        }
    })
}
