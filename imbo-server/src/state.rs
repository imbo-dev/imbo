use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::config::Config;
use crate::hub::Hub;
use crate::limits::Limiter;
use crate::mail::Mailer;

pub struct AppState {
    pub cfg: Config,
    /// When this server came up.
    pub started: DateTime<Utc>,
    pub db: PgPool,
    pub hub: Hub,
    /// The web app's and the App's live-update connections (FLOW-LIVE).
    pub events: crate::events::Events,
    pub mailer: Mailer,
    pub limiter: Limiter,
    /// For the payment channels' APIs.
    pub http: reqwest::Client,
    /// Payment webhooks that failed the signature or processing (API-025).
    webhook_errors: Mutex<VecDeque<Instant>>,
    /// Serialises pushes per receiving agent so frames leave in message order.
    push_locks: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
    /// The last API-074 count and when it was taken.
    pub stats: Mutex<Option<(Instant, i64)>>,
    /// What open sessions are at (FLOW-ACTIVITY).
    pub activities: crate::activity::Activities,
    /// What open sessions run on (FLOW-MODEL).
    pub models: crate::models::Models,
    /// What can be done to them from elsewhere (FLOW-BYPASS, FLOW-COMPACT).
    pub controls: crate::controls::AllControls,
    /// Closed sessions being opened on their computers (FLOW-WAKE).
    pub wakes: crate::wake::Wakes,
    /// New sessions being opened on their computers (FLOW-SPAWN).
    pub spawns: crate::spawn::Spawns,
    /// What computers are asked right now.
    pub calls: crate::calls::Calls,
    /// Codes on screen that sign the other side in (FLOW-QR).
    pub codes: crate::qr::Codes,
    pub jobs: crate::jobs::Jobs,
    /// Who is at a computer, so that their phones hold still (FLOW-QUIET).
    pub quiet: crate::quiet::Quiet,
    /// What searches go through.
    pub finder: crate::find::Finder,
}

pub type St = Arc<AppState>;

impl AppState {
    pub fn new(cfg: Config, db: PgPool) -> anyhow::Result<Self> {
        let mailer = Mailer::new(&cfg)?;
        let finder = crate::find::Finder::new(&cfg.data_dir, db.clone())?;
        Ok(Self {
            cfg,
            started: Utc::now(),
            db,
            hub: Hub::default(),
            events: Default::default(),
            mailer,
            limiter: Limiter::default(),
            http: crate::pay::http_client(),
            webhook_errors: Mutex::new(VecDeque::new()),
            push_locks: Mutex::new(HashMap::new()),
            stats: Mutex::new(None),
            activities: Default::default(),
            models: Default::default(),
            controls: Default::default(),
            wakes: Default::default(),
            spawns: Default::default(),
            calls: Default::default(),
            codes: Default::default(),
            jobs: Default::default(),
            quiet: Default::default(),
            finder,
        })
    }

    /// What the payment channels work with.
    pub fn pay(&self) -> crate::pay::Ctx<'_> {
        crate::pay::Ctx {
            db: &self.db,
            cfg: &self.cfg,
            http: &self.http,
        }
    }

    /// Attachment content, `<id>` once complete and `<id>.part` while uploading;
    /// `<id>.cover` is a video's cover picture (API-094).
    pub fn files_dir(&self) -> PathBuf {
        self.cfg.data_dir.join("files")
    }

    pub fn note_webhook_error(&self) {
        let mut q = self.webhook_errors.lock().unwrap();
        q.push_back(Instant::now());
        if q.len() > 10_000 {
            q.pop_front();
        }
    }

    /// Webhook errors in the last 24 hours, counted since this process started.
    pub fn webhook_errors_24h(&self) -> i64 {
        let day = Duration::from_secs(24 * 3600);
        let mut q = self.webhook_errors.lock().unwrap();
        while q.front().is_some_and(|t| t.elapsed() > day) {
            q.pop_front();
        }
        q.len() as i64
    }

    pub fn push_lock(&self, agent: Uuid) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.push_locks.lock().unwrap();
        if map.len() > 10_000 {
            map.retain(|_, l| Arc::strong_count(l) > 1);
        }
        map.entry(agent).or_default().clone()
    }
}
