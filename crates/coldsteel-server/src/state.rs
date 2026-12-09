//! Shared, thread-safe design state.
//!
//! One [`DesignStore`] holds the live frame (config, compiled design, scene, DFM report,
//! last CAM result and undo/redo history). Every mutation validates the config, rebuilds
//! everything, bumps `revision` and broadcasts a [`WsEvent`] so each open browser tab and
//! MCP client sees the same design.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use coldsteel_core::cam::{self, CamJobConfig, CamJobResult};
use coldsteel_core::materials::{self, MaterialPreset};
use coldsteel_core::{
    ConfigPatch, DfmReport, FlatPlateSpec, FrameConfig, FrameDesign, SceneCapture, analyze_dfm, build_frame,
    compile_scene,
};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

/// Undo history depth.
pub const UNDO_LIMIT: usize = 50;
/// Default local OpenAI-compatible LLM server (override via `COLDSTEEL_LLM_URL` or `--llm-url`).
pub const DEFAULT_LLM_URL: &str = "http://127.0.0.1:8200";

/// `COLDSTEEL_LLM_URL`, or the built-in default.
pub fn default_llm_url() -> String {
    std::env::var("COLDSTEEL_LLM_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_LLM_URL.to_string())
}

#[derive(Debug, Clone, thiserror::Error, PartialEq)]
pub enum StateError {
    /// The request is malformed or the config fails validation (HTTP 400).
    #[error("{0}")]
    Invalid(String),
    /// The request is valid but cannot apply to the current state (HTTP 409).
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Internal(String),
}

/// One WebSocket broadcast: `{ "type", "revision", "payload" }`.
///
/// `payload` is pre-serialized JSON so a full-scene update is serialized once, however
/// many clients are connected.
#[derive(Clone, Debug)]
pub struct WsEvent {
    /// `"state_updated"`, `"cam_updated"` or `"chat_tool_call"`.
    pub kind: &'static str,
    pub revision: u64,
    pub payload: Arc<str>,
}

impl WsEvent {
    pub fn new(kind: &'static str, revision: u64, payload: &impl Serialize) -> Self {
        let payload = serde_json::to_string(payload).unwrap_or_else(|_| "null".into());
        Self { kind, revision, payload: payload.into() }
    }

    /// The WebSocket text frame.
    pub fn to_text(&self) -> String {
        format!(r#"{{"type":"{}","revision":{},"payload":{}}}"#, self.kind, self.revision, self.payload)
    }
}

/// A plate the CAM job can select by id (for the frontend's sheet-group picker).
#[derive(Serialize)]
struct SheetPart<'a> {
    id: &'a str,
    name: &'a str,
    weldment: &'a str,
    sheet_group: &'a str,
    thickness_in: f64,
    quantity: u32,
}

/// The `/api/state` body.
#[derive(Serialize)]
struct Snapshot<'a> {
    revision: u64,
    config: &'a FrameConfig,
    design_name: &'a str,
    scene: &'a SceneCapture,
    dfm: &'a DfmReport,
    cam_result: Option<&'a CamJobResult>,
    can_undo: bool,
    can_redo: bool,
    materials: &'a [MaterialPreset],
    sheet_groups: Vec<&'a str>,
    sheet_parts: Vec<SheetPart<'a>>,
    stations_in: BTreeMap<&'static str, f64>,
}

pub struct DesignStore {
    pub revision: u64,
    pub config: FrameConfig,
    pub design: Arc<FrameDesign>,
    pub scene: Arc<SceneCapture>,
    pub dfm: Arc<DfmReport>,
    pub cam_result: Option<Arc<CamJobResult>>,
    pub undo_stack: Vec<FrameConfig>,
    pub redo_stack: Vec<FrameConfig>,
    /// Flat plates of `design` (what CAM cuts); used to tell when a CAM result goes stale.
    pub plates: Arc<Vec<FlatPlateSpec>>,
    materials: Vec<MaterialPreset>,
    /// Serialized [`Snapshot`], rebuilt after every mutation.
    snapshot_json: Arc<str>,
}

struct Compiled {
    design: Arc<FrameDesign>,
    scene: Arc<SceneCapture>,
    dfm: Arc<DfmReport>,
    plates: Arc<Vec<FlatPlateSpec>>,
}

fn compile(cfg: &FrameConfig) -> Result<Compiled, StateError> {
    cfg.validate().map_err(|e| StateError::Invalid(e.to_string()))?;
    let design = build_frame(cfg).map_err(|e| StateError::Invalid(format!("{e:#}")))?;
    let scene = compile_scene(&design);
    let dfm = analyze_dfm(&design);
    let plates = design.flat_plates();
    Ok(Compiled { design: Arc::new(design), scene: Arc::new(scene), dfm: Arc::new(dfm), plates: Arc::new(plates) })
}

/// The parametric stations the frame generator derives from a config (inches). These mirror
/// the constants at the top of `coldsteel_core::frame::build_frame`; a test pins them against
/// the generated design's key dimensions.
pub fn stations(cfg: &FrameConfig) -> BTreeMap<&'static str, f64> {
    let wb = cfg.wheelbase_length;
    let primary_od = materials::get_material(&cfg.material).map(|m| m.primary_od_in).unwrap_or(1.25);
    BTreeMap::from([
        ("x_tail", -10.5),
        ("x_rear_axle", 0.0),
        ("x_firewall", 9.0),
        ("x_cockpit_f", wb - 22.0),
        ("x_front_axle", wb),
        ("x_nose", wb + 6.0),
        ("y_cockpit", cfg.cockpit_half_width()),
        ("z_low", primary_od / 2.0),
        ("z_mid", cfg.beltline_height()),
        ("z_dash_top", cfg.dash_height()),
        ("z_cage_top", cfg.roll_cage_height()),
    ])
}

impl DesignStore {
    fn new() -> Self {
        let config = FrameConfig::default();
        let c = compile(&config).expect("the default Sloth-Kart frame must build");
        let mut s = Self {
            revision: 1,
            config,
            design: c.design,
            scene: c.scene,
            dfm: c.dfm,
            cam_result: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            plates: c.plates,
            materials: materials::all_materials(),
            snapshot_json: "null".into(),
        };
        s.rebuild_snapshot();
        s
    }

    pub fn sheet_groups(&self) -> Vec<&str> {
        let mut groups: Vec<&str> = Vec::new();
        for p in self.plates.iter() {
            if !groups.contains(&p.sheet_group.as_str()) {
                groups.push(&p.sheet_group);
            }
        }
        groups.sort_unstable();
        groups
    }

    fn rebuild_snapshot(&mut self) {
        let snap = Snapshot {
            revision: self.revision,
            config: &self.config,
            design_name: &self.design.name,
            scene: &self.scene,
            dfm: &self.dfm,
            cam_result: self.cam_result.as_deref(),
            can_undo: !self.undo_stack.is_empty(),
            can_redo: !self.redo_stack.is_empty(),
            materials: &self.materials,
            sheet_groups: self.sheet_groups(),
            sheet_parts: self
                .plates
                .iter()
                .map(|p| SheetPart {
                    id: &p.id,
                    name: &p.name,
                    weldment: &p.weldment,
                    sheet_group: &p.sheet_group,
                    thickness_in: p.thickness_in,
                    quantity: p.quantity,
                })
                .collect(),
            stations_in: stations(&self.config),
        };
        self.snapshot_json = serde_json::to_string(&snap).unwrap_or_else(|_| "null".into()).into();
    }

    /// Swap in a compiled config. A CAM result survives only while the flat plates it cut
    /// are unchanged.
    fn install(&mut self, config: FrameConfig, c: Compiled) {
        if *c.plates != *self.plates {
            self.cam_result = None;
        }
        self.config = config;
        self.design = c.design;
        self.scene = c.scene;
        self.dfm = c.dfm;
        self.plates = c.plates;
        self.revision += 1;
        self.rebuild_snapshot();
    }
}

/// How long a one-shot cloud-upload confirmation token stays valid.
pub const CONFIRM_TOKEN_TTL: Duration = Duration::from_secs(60);
/// Outstanding confirmation tokens kept at once (oldest are dropped first).
const MAX_CONFIRM_TOKENS: usize = 16;

/// 256 random bits, hex. Reads the OS generator; the fallback hashes with std's
/// per-process randomly keyed SipHash, which is seeded from the OS as well.
fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::io::Read;

    let mut bytes = [0u8; 32];
    let from_os = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    if !from_os {
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<RwLock<DesignStore>>,
    pub tx: broadcast::Sender<WsEvent>,
    pub llm_url: String,
    /// Extra LLM hosts (`host` or `host:port`) a request may name in `llm_url`, on top of
    /// the configured `llm_url` host and loopback. See `llm::resolve_llm_url`.
    pub allowed_llm_hosts: Arc<Vec<String>>,
    /// `--allow-lan`: the server is deliberately reachable from other machines, so a
    /// browser origin equal to the request's own `Host` is accepted besides loopback.
    pub allow_lan: bool,
    /// HTTP client for the LLM, OSH Cut and stdio forwarding. It never follows redirects.
    pub http: reqwest::Client,
    /// One-shot cloud-upload confirmation tokens -> expiry.
    confirm_tokens: Arc<Mutex<HashMap<String, Instant>>>,
    /// Serializes design mutations, so a rebuild can run outside the state lock without
    /// two edits racing each other.
    mutation: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(llm_url: impl Into<String>) -> Self {
        let (tx, _) = broadcast::channel(64);
        let http = reqwest::Client::builder()
            .user_agent(concat!("coldsteel/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(8))
            // A redirect could bounce an allowed LLM host to a metadata or internal address.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client");
        Self {
            store: Arc::new(RwLock::new(DesignStore::new())),
            tx,
            llm_url: llm_url.into(),
            allowed_llm_hosts: Arc::new(Vec::new()),
            allow_lan: false,
            http,
            confirm_tokens: Arc::new(Mutex::new(HashMap::new())),
            mutation: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_allowed_llm_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_llm_hosts = Arc::new(hosts);
        self
    }

    pub fn with_allow_lan(mut self, allow_lan: bool) -> Self {
        self.allow_lan = allow_lan;
        self
    }

    /// Mint a single-use confirmation token for one OSH Cut upload.
    pub fn mint_confirm_token(&self) -> String {
        let token = random_token();
        let now = Instant::now();
        let mut tokens = self.confirm_tokens.lock().unwrap_or_else(|e| e.into_inner());
        tokens.retain(|_, expires| *expires > now);
        while tokens.len() >= MAX_CONFIRM_TOKENS {
            let Some(oldest) = tokens.iter().min_by_key(|(_, expires)| **expires).map(|(t, _)| t.clone()) else { break };
            tokens.remove(&oldest);
        }
        tokens.insert(token.clone(), now + CONFIRM_TOKEN_TTL);
        token
    }

    /// Consume a confirmation token. True only for a token this server minted, that has
    /// not expired and has not been used before.
    pub fn consume_confirm_token(&self, token: &str) -> bool {
        let now = Instant::now();
        let mut tokens = self.confirm_tokens.lock().unwrap_or_else(|e| e.into_inner());
        tokens.retain(|_, expires| *expires > now);
        tokens.remove(token).is_some()
    }

    #[cfg(test)]
    pub fn expire_confirm_tokens(&self) {
        let past = Instant::now() - Duration::from_secs(1);
        for expires in self.confirm_tokens.lock().unwrap().values_mut() {
            *expires = past;
        }
    }

    // A poisoned lock only means another request panicked mid-read/write of plain data that
    // is replaced wholesale on the next mutation, so keep serving.
    pub fn read(&self) -> RwLockReadGuard<'_, DesignStore> {
        self.store.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, DesignStore> {
        self.store.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn revision(&self) -> u64 {
        self.read().revision
    }

    /// The serialized `/api/state` body.
    pub fn snapshot(&self) -> Arc<str> {
        self.read().snapshot_json.clone()
    }

    /// [`Self::snapshot`] parsed (tests and small tools).
    pub fn snapshot_value(&self) -> Value {
        serde_json::from_str(&self.snapshot()).unwrap_or(Value::Null)
    }

    pub fn broadcast(&self, kind: &'static str, revision: u64, payload: &impl Serialize) {
        let _ = self.tx.send(WsEvent::new(kind, revision, payload));
    }

    fn broadcast_state(&self, s: &DesignStore) -> Arc<str> {
        let _ = self.tx.send(WsEvent { kind: "state_updated", revision: s.revision, payload: s.snapshot_json.clone() });
        s.snapshot_json.clone()
    }

    /// Rebuild a config off the async workers. The state lock is not held while it runs.
    async fn compile_blocking(cfg: FrameConfig) -> Result<(FrameConfig, Compiled), StateError> {
        tokio::task::spawn_blocking(move || compile(&cfg).map(|c| (cfg, c)))
            .await
            .map_err(|e| StateError::Internal(format!("frame rebuild crashed: {e}")))?
    }

    /// Commit a compiled config as a new edit. Callers hold the `mutation` lock, so the
    /// config cannot have changed since they read it.
    fn commit_edit(&self, cfg: FrameConfig, compiled: Compiled) -> Arc<str> {
        let mut s = self.write();
        let previous = s.config.clone();
        s.undo_stack.push(previous);
        if s.undo_stack.len() > UNDO_LIMIT {
            let extra = s.undo_stack.len() - UNDO_LIMIT;
            s.undo_stack.drain(..extra);
        }
        s.redo_stack.clear();
        s.install(cfg, compiled);
        self.broadcast_state(&s)
    }

    async fn set_config_locked(&self, cfg: FrameConfig) -> Result<Arc<str>, StateError> {
        {
            let s = self.read();
            if cfg == s.config {
                return Ok(s.snapshot_json.clone());
            }
        }
        let (cfg, compiled) = Self::compile_blocking(cfg).await?;
        Ok(self.commit_edit(cfg, compiled))
    }

    /// Replace the whole config. An identical config is a no-op (no revision, no history).
    /// The rebuild runs on the blocking pool; the write lock is taken only to commit it.
    pub async fn set_config(&self, cfg: FrameConfig) -> Result<Arc<str>, StateError> {
        let _edit = self.mutation.lock().await;
        self.set_config_locked(cfg).await
    }

    /// Merge a partial patch into the current config.
    pub async fn patch_config(&self, patch: &ConfigPatch) -> Result<Arc<str>, StateError> {
        let _edit = self.mutation.lock().await;
        let mut cfg = self.read().config.clone();
        cfg.apply_patch(patch);
        self.set_config_locked(cfg).await
    }

    pub async fn undo(&self) -> Result<Arc<str>, StateError> {
        let _edit = self.mutation.lock().await;
        let Some(cfg) = self.read().undo_stack.last().cloned() else {
            return Err(StateError::Conflict("nothing to undo".into()));
        };
        let (cfg, compiled) = Self::compile_blocking(cfg).await.map_err(|e| StateError::Internal(e.to_string()))?;
        let mut s = self.write();
        s.undo_stack.pop();
        let current = s.config.clone();
        s.redo_stack.push(current);
        s.install(cfg, compiled);
        Ok(self.broadcast_state(&s))
    }

    pub async fn redo(&self) -> Result<Arc<str>, StateError> {
        let _edit = self.mutation.lock().await;
        let Some(cfg) = self.read().redo_stack.last().cloned() else {
            return Err(StateError::Conflict("nothing to redo".into()));
        };
        let (cfg, compiled) = Self::compile_blocking(cfg).await.map_err(|e| StateError::Internal(e.to_string()))?;
        let mut s = self.write();
        s.redo_stack.pop();
        let current = s.config.clone();
        s.undo_stack.push(current);
        s.install(cfg, compiled);
        Ok(self.broadcast_state(&s))
    }

    /// Back to the baseline Sloth-Kart 64x50 4130 frame (undoable).
    pub async fn reset(&self) -> Result<Arc<str>, StateError> {
        self.set_config(FrameConfig::default()).await
    }

    /// Nest + post a CAM job for the current design's flat plates. camlib runs off the
    /// async runtime and outside the state lock; the result is stored (and `cam_updated`
    /// broadcast) only if the plates did not change while it ran.
    pub async fn run_cam(&self, cam_cfg: CamJobConfig) -> Result<Arc<CamJobResult>, StateError> {
        let plates = self.read().plates.clone();
        let job_plates = plates.clone();
        let mut result = tokio::task::spawn_blocking(move || cam::run_cam_job(&job_plates, &cam_cfg))
            .await
            .map_err(|e| StateError::Internal(format!("CAM job crashed: {e}")))?
            .map_err(|e| StateError::Invalid(format!("{e:#}")))?;

        let mut s = self.write();
        if *s.plates != *plates {
            result.notes.push(
                "The design changed while this job was running, so this result was not stored. Run the job again."
                    .into(),
            );
            return Ok(Arc::new(result));
        }
        let result = Arc::new(result);
        s.cam_result = Some(result.clone());
        s.revision += 1;
        s.rebuild_snapshot();
        self.broadcast("cam_updated", s.revision, &*result);
        Ok(result)
    }
}
