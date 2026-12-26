//! Application state — initialized once, shared across MCP tool handlers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use ironrace_core::VectorIndex;
use ironrace_embed::Embedder;

use crate::config::{Config, EmbedMode};
use crate::db::schema::Database;
use crate::error::MemoryError;
use crate::mcp::readiness::{ReadinessGate, ReadinessState};
use crate::search::graph::MemoryGraph;

/// Repository-and-branch key for process-local Collab attribution.
pub type CollabScope = (String, String);

/// One process-local Collab attribution binding: its scope and session id.
pub type CollabAttributionBinding = (CollabScope, String);

/// HNSW index + id_map bundled together to eliminate TOCTOU between separate locks.
pub struct IndexState {
    pub index: VectorIndex,
    /// Maps HNSW index position → drawer_id.
    pub id_map: Vec<String>,
    generation: i64,
    data_version: i64,
}

/// Top-level application state.
pub struct App {
    pub config: Config,
    pub db: Database,
    pub embedder: RwLock<Embedder>,
    pub(crate) reranker: RwLock<Option<Arc<dyn ironrace_rerank::RerankerScorer>>>,
    /// Test-only — installs a concrete `LlmPreferenceExtractor` that bypasses
    /// the OnceLock-cached `tunables::pref_extractor()` selection so the
    /// pref-extract usage path is exercisable deterministically. `None` in
    /// production; `build_synthetic` consults the tunable when this is unset.
    pub(crate) pref_extractor_override:
        RwLock<Option<Arc<crate::search::pref_extract_llm::LlmPreferenceExtractor>>>,
    /// Test-only: force the rerank stage even when `IRONMEM_RERANK` is unset
    /// (the env gate is OnceLock-cached and can't be flipped per-test).
    pub(crate) force_rerank: bool,
    /// Test-only: run pseudo-relevance feedback even when
    /// `IRONMEM_PRF_ENABLED` is unset (the gate is OnceLock-cached too).
    pub(crate) force_prf: bool,
    pub index_state: RwLock<IndexState>,
    /// Dirty flag: set after writes, cleared after rebuild.
    dirty: AtomicBool,
    /// Cached memory graph (wing/room adjacency). Invalidated on writes.
    pub graph_cache: RwLock<Option<MemoryGraph>>,
    pub(crate) graph_data_version: AtomicI64,
    /// Resolves once background memory init (model load + bootstrap) completes
    /// (or fails). Pending during warm-up.
    ///
    /// How a tool should consult this depends on its shape, and getting it
    /// wrong is how warm-up writes were silently discarded:
    ///
    /// - **Write-shaped** (needs the embedder): add the tool's name to
    ///   `tools::WRITE_SHAPED_TOOLS`. That is the ONLY step — `call_tool` and
    ///   `server::dispatch_request` derive the wait from that list. Do NOT
    ///   call `App::wait_for_write_ready` from a handler: that runs the
    ///   SYNCHRONOUS wait on the thread that owns the `App` and freezes every
    ///   connection for the readiness timeout. Returning a soft `warming_up`
    ///   body is worse still — a success-shaped response for a write that
    ///   never happened.
    /// - **Read-shaped**: branch on `App::readiness_snapshot`. A soft
    ///   `warming_up` body is correct for `Pending` only; `Failed` is terminal
    ///   and must be reported as an error, not as "try again shortly".
    ///
    /// `is_warming_up()` is the narrow "can I touch the embedder" check and
    /// collapses `Pending` and `Failed` — do not report it to a client.
    pub memory_ready: Arc<ReadinessGate>,
    /// Guards the one-time HNSW rebuild triggered when `memory_ready` resolves `Ready`.
    memory_ready_rebuilt: AtomicBool,
    /// Active collab sessions this server process is participating in, scoped
    /// by repository path and branch.
    ///
    /// Set by `collab_start`/`collab_start_code_review`, refreshed by
    /// `collab_send`/`collab_recv`/`collab_wait_my_turn`/`collab_resume`, and
    /// cleared by `collab_end` via
    /// `clear_active_collab_session_for_scope_if_matches` (compare-and-remove,
    /// so ending an older session cannot erase a newer binding). Deliberately
    /// NOT set by `collab_status`, which is also used to inspect foreign/stale
    /// sessions — and, for the same reason, a session id carried on a request
    /// is honoured for attribution only when it is already bound in THIS map.
    ///
    /// This is process state rather than request state because the dominant
    /// token volume (`search` rerank, pref-extract) carries no collab argument
    /// at all — only process state can attribute it. Keying by scope rather
    /// than holding a single process-global slot is what permits concurrent
    /// collaboration in separate repository branches; unscoped work is
    /// attributed only when the map has one unambiguous binding, so a second
    /// live scope makes such work unstamped rather than misattributed.
    active_collab_sessions: RwLock<HashMap<CollabScope, String>>,
    /// Explicit task tag for non-collab work (METRICS_SPEC §2.3 item 2), set
    /// via `status` tool args. Consulted only when there are ZERO active collab
    /// bindings — an ambiguous multi-scope set suppresses the tag too, since
    /// the work may belong to any one of those collab sessions.
    explicit_task_tag: RwLock<Option<String>>,
    /// Process-local cache of the ACTIVE generation this MCP process is bound
    /// to per (session_id, agent). Inertness mechanism for the generation lease
    /// (issue #91): a process whose cached generation is behind the DB active
    /// generation is a stale predecessor, rejected from mutating/binding collab
    /// calls. Populated by the first guarded call for a (session, agent) and on
    /// a successful token claim.
    pub(crate) active_collab_generations:
        RwLock<std::collections::HashMap<(String, crate::collab::Agent), u64>>,
}

impl App {
    /// Initialize the application: open DB, load model, rebuild HNSW index.
    pub fn new(config: Config) -> Result<Self, MemoryError> {
        config.ensure_dirs()?;

        let db = Database::open(&config.db_path)?;
        db.migrate()?;

        // Prune old WAL entries to prevent unbounded growth
        if let Err(e) = db.wal_prune(None) {
            tracing::warn!("WAL pruning failed (non-fatal): {e}");
        }

        // Load embedder
        let embedder = match config.embed_mode {
            EmbedMode::Noop => Embedder::new_noop(),
            EmbedMode::Real => {
                let model_dir = ironrace_embed::embedder::ensure_model_in_dir(
                    &config.model_dir,
                    !config.model_dir_explicit,
                )
                .map_err(MemoryError::Embed)?;
                Embedder::new(&model_dir).map_err(MemoryError::Embed)?
            }
        };

        // Load vectors and build HNSW index
        // Capture before the snapshot, so a racing commit remains detectable.
        let data_version = db.data_version()?;
        let generation = db.vector_generation()?;
        let vectors_with_ids = db.load_all_vectors()?;
        let indexed_count = vectors_with_ids.len();
        let vectors_for_index: Vec<Vec<f32>> =
            vectors_with_ids.iter().map(|(_, v)| v.clone()).collect();
        let id_map: Vec<String> = vectors_with_ids.into_iter().map(|(id, _)| id).collect();

        let index = if vectors_for_index.is_empty() {
            VectorIndex::build(&[], 100)
        } else {
            VectorIndex::build(&vectors_for_index, 100)
        };

        tracing::info!(
            "Memory loaded: {} drawers in the HNSW index, MCP mode: {:?}",
            indexed_count,
            config.mcp_access_mode,
        );

        Ok(Self {
            config,
            db,
            embedder: RwLock::new(embedder),
            reranker: RwLock::new(None),
            pref_extractor_override: RwLock::new(None),
            force_rerank: false,
            force_prf: false,
            index_state: RwLock::new(IndexState {
                index,
                id_map,
                generation,
                data_version,
            }),
            dirty: AtomicBool::new(false),
            graph_cache: RwLock::new(None),
            graph_data_version: AtomicI64::new(-1),
            memory_ready: Arc::new(ReadinessGate::new_ready()),
            memory_ready_rebuilt: AtomicBool::new(true),
            active_collab_sessions: RwLock::new(HashMap::new()),
            explicit_task_tag: RwLock::new(None),
            active_collab_generations: RwLock::new(std::collections::HashMap::new()),
        })
    }

    /// Phase-1 fast init for `serve`: open DB and migrate schema only (~50ms).
    /// The embedder is a noop placeholder; background init replaces it via
    /// `run_background_memory_init` and signals `memory_ready` when done.
    pub fn new_server_ready(config: Config) -> Result<Self, MemoryError> {
        config.ensure_dirs()?;
        let db = Database::open(&config.db_path)?;
        db.migrate()?;
        if let Err(e) = db.wal_prune(None) {
            tracing::warn!("WAL pruning failed (non-fatal): {e}");
        }
        tracing::info!(
            "Server ready (memory warming up in background), MCP mode: {:?}",
            config.mcp_access_mode,
        );
        Ok(Self {
            config,
            db,
            embedder: RwLock::new(Embedder::new_noop()),
            reranker: RwLock::new(None),
            pref_extractor_override: RwLock::new(None),
            force_rerank: false,
            force_prf: false,
            index_state: RwLock::new(IndexState {
                index: VectorIndex::build(&[], 100),
                id_map: Vec::new(),
                generation: -1,
                data_version: -1,
            }),
            dirty: AtomicBool::new(false),
            graph_cache: RwLock::new(None),
            graph_data_version: AtomicI64::new(-1),
            memory_ready: Arc::new(ReadinessGate::new_pending()),
            memory_ready_rebuilt: AtomicBool::new(false),
            active_collab_sessions: RwLock::new(HashMap::new()),
            explicit_task_tag: RwLock::new(None),
            active_collab_generations: RwLock::new(std::collections::HashMap::new()),
        })
    }

    /// Mark `id` as the active collab session for metrics attribution in one
    /// repository-and-branch scope.
    pub fn set_active_collab_session_for_scope(&self, id: &str, repo_path: &str, branch: &str) {
        self.active_collab_sessions
            .write()
            .expect("active_collab_sessions lock poisoned")
            .insert((repo_path.to_string(), branch.to_string()), id.to_string());
    }

    /// Return the active session bound to exactly this repository-and-branch
    /// scope, if any.
    pub fn active_collab_session_snapshot_for_scope(
        &self,
        repo_path: &str,
        branch: &str,
    ) -> Option<String> {
        self.active_collab_sessions
            .read()
            .expect("active_collab_sessions lock poisoned")
            .get(&(repo_path.to_string(), branch.to_string()))
            .cloned()
    }

    /// Remove a scope binding only when it still refers to `id`. This prevents
    /// ending or self-healing an older session from erasing a newer binding.
    pub fn clear_active_collab_session_for_scope_if_matches(
        &self,
        id: &str,
        repo_path: &str,
        branch: &str,
    ) {
        let mut sessions = self
            .active_collab_sessions
            .write()
            .expect("active_collab_sessions lock poisoned");
        let key = (repo_path.to_string(), branch.to_string());
        if sessions.get(&key).is_some_and(|bound| bound == id) {
            sessions.remove(&key);
        }
    }

    /// Return the sole active binding, including its scope. `None` means no
    /// binding or more than one binding, both of which are intentionally
    /// ineligible for implicit attribution.
    pub fn sole_active_collab_session_snapshot(&self) -> Option<CollabAttributionBinding> {
        self.collab_attribution_snapshot().1
    }

    pub fn active_collab_session_count(&self) -> usize {
        self.collab_attribution_snapshot().0
    }

    /// Binding count plus the sole binding (when there is exactly one), from a
    /// SINGLE map read. Attribution branches on both, and taking two separate
    /// read locks can observe different map states — a concurrent bind between
    /// them flips a row between "ambiguous, leave unstamped" and "no bindings,
    /// use the task tag". Callers that need both values must use this.
    pub fn collab_attribution_snapshot(&self) -> (usize, Option<CollabAttributionBinding>) {
        let sessions = self
            .active_collab_sessions
            .read()
            .expect("active_collab_sessions lock poisoned");
        let sole = (sessions.len() == 1).then(|| {
            let (scope, id) = sessions.iter().next().expect("len checked");
            (scope.clone(), id.clone())
        });
        (sessions.len(), sole)
    }

    /// Return the scope `id` is bound to in THIS process, if any.
    ///
    /// Attribution uses this to decide whether a session id carried on a
    /// request may be honoured. An id this process holds no binding for names a
    /// session belonging to some other workspace — `collab_status` exists
    /// precisely to inspect foreign and stale sessions — and must not have this
    /// process's tokens stamped onto it.
    pub fn scope_of_active_collab_session(&self, id: &str) -> Option<CollabScope> {
        self.active_collab_sessions
            .read()
            .expect("active_collab_sessions lock poisoned")
            .iter()
            .find(|(_, bound)| bound.as_str() == id)
            .map(|(scope, _)| scope.clone())
    }

    /// Return every active collab binding from one map read, in a stable order
    /// for status output. Each tuple is `(repo_path, branch, session_id)`.
    pub fn active_collab_sessions_snapshot(&self) -> Vec<(String, String, String)> {
        let mut sessions: Vec<_> = self
            .active_collab_sessions
            .read()
            .expect("active_collab_sessions lock poisoned")
            .iter()
            .map(|((repo_path, branch), session_id)| {
                (repo_path.clone(), branch.clone(), session_id.clone())
            })
            .collect();
        sessions.sort_unstable();
        sessions
    }

    /// Compatibility helper for internal callers that have only a session id;
    /// it resolves the scope from the session record. Production collab
    /// handlers already know their scope and must use
    /// `set_active_collab_session_for_scope`.
    ///
    /// On a lookup failure this binds NOTHING and warns. Inventing a sentinel
    /// scope would be worse than not binding: no production clear path passes
    /// an empty repo/branch (`require_str` rejects empty strings at the MCP
    /// boundary), so the entry could never be removed, and a permanent extra
    /// binding suppresses implicit attribution and the task-tag fallback for
    /// the life of the process.
    pub fn set_active_collab_session(&self, id: &str) {
        match self.db.collab_load_session_record(id) {
            Ok(record) => {
                self.set_active_collab_session_for_scope(id, &record.repo_path, &record.branch);
            }
            Err(e) => {
                tracing::warn!(
                    session_id = %id,
                    error = %e,
                    "cannot resolve collab scope — attribution binding skipped"
                );
            }
        }
    }

    /// Clear all active collab bindings. Production lifecycle paths must use
    /// `clear_active_collab_session_for_scope_if_matches`.
    pub fn clear_active_collab_session(&self) {
        self.active_collab_sessions
            .write()
            .expect("active_collab_sessions lock poisoned")
            .clear();
    }

    /// Return the sole active session. Multiple scopes deliberately report no
    /// single active id to status and other unscoped callers.
    pub fn active_collab_session_snapshot(&self) -> Option<String> {
        self.sole_active_collab_session_snapshot().map(|(_, id)| id)
    }

    pub fn set_explicit_task_tag(&self, tag: &str) {
        *self
            .explicit_task_tag
            .write()
            .expect("explicit_task_tag lock poisoned") = Some(tag.to_string());
    }

    pub fn clear_explicit_task_tag(&self) {
        *self
            .explicit_task_tag
            .write()
            .expect("explicit_task_tag lock poisoned") = None;
    }

    pub fn explicit_task_tag_snapshot(&self) -> Option<String> {
        self.explicit_task_tag
            .read()
            .expect("explicit_task_tag lock poisoned")
            .clone()
    }

    /// Returns true while the embedder is not usable — which covers BOTH an
    /// in-progress warm-up and a startup that failed outright.
    ///
    /// Use this only to decide whether the embedder can be touched. Anything
    /// that reports state back to a client must use
    /// [`App::readiness_snapshot`] instead: answering "warming up, try again
    /// shortly" to a client whose server failed at startup is a lie the client
    /// will poll on forever. See [`ReadinessState`].
    pub fn is_warming_up(&self) -> bool {
        !self.memory_ready.is_ready()
    }

    /// Tri-state readiness, for tools that report warm-up state to a client.
    pub fn readiness_snapshot(&self) -> ReadinessState {
        self.memory_ready.snapshot()
    }

    /// Blocks (bounded) until background memory init resolves, for write-shaped
    /// tool handlers that must never silently no-op during warm-up. Returns
    /// `Err(MemoryError::NotReady(_))` if readiness resolves as failed or the
    /// fail-safe timeout (`Config::write_readiness_timeout`) expires — see
    /// `ReadinessGate::wait_for_write`. Called from `tools::call_tool` for
    /// every `WRITE_SHAPED_TOOLS` entry — not from individual handlers.
    ///
    /// Read-shaped tools do NOT use this: they branch on
    /// `App::readiness_snapshot`, returning a soft `warming_up` body while
    /// `Pending` and an error on `Failed`.
    pub fn wait_for_write_ready(&self) -> Result<(), MemoryError> {
        self.memory_ready
            .wait_for_write(self.config.write_readiness_timeout())
    }

    /// Create an App with an in-memory DB and noop embedder for testing.
    /// No ONNX model required — suitable for unit and integration tests.
    pub fn open_for_test() -> Result<Self, MemoryError> {
        Self::open_for_test_with_mode(crate::config::McpAccessMode::Trusted)
    }

    /// Like `open_for_test` but with a configurable access mode.
    pub fn open_for_test_with_mode(
        mode: crate::config::McpAccessMode,
    ) -> Result<Self, MemoryError> {
        let db = crate::db::schema::Database::open_in_memory()?;
        Self::open_for_test_with_db(db, std::path::PathBuf::from(":memory:"), mode)
    }

    /// Like `open_for_test_with_mode`, but opens a caller-provided on-disk DB.
    /// Useful for tests that need multiple App instances to share state.
    #[cfg(test)]
    pub fn open_for_test_at_path_with_mode(
        db_path: &std::path::Path,
        mode: crate::config::McpAccessMode,
    ) -> Result<Self, MemoryError> {
        let db = crate::db::schema::Database::open(db_path)?;
        db.migrate()?;
        Self::open_for_test_with_db(db, db_path.to_path_buf(), mode)
    }

    fn open_for_test_with_db(
        db: crate::db::schema::Database,
        db_path: std::path::PathBuf,
        mode: crate::config::McpAccessMode,
    ) -> Result<Self, MemoryError> {
        let state_dir = std::env::temp_dir().join(format!(
            "ironmem-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos(),
        ));
        std::fs::create_dir_all(&state_dir).map_err(MemoryError::Io)?;
        let config = crate::config::Config {
            db_path,
            model_dir: std::path::PathBuf::from("/nonexistent"),
            model_dir_explicit: true,
            state_dir,
            mcp_access_mode: mode,
            embed_mode: crate::config::EmbedMode::Noop,
        };
        let embedder = ironrace_embed::Embedder::new_noop();
        Ok(Self {
            config,
            db,
            embedder: RwLock::new(embedder),
            reranker: RwLock::new(None),
            pref_extractor_override: RwLock::new(None),
            force_rerank: false,
            force_prf: false,
            index_state: RwLock::new(IndexState {
                index: VectorIndex::build(&[], 100),
                id_map: Vec::new(),
                generation: -1,
                data_version: -1,
            }),
            dirty: AtomicBool::new(false),
            graph_cache: RwLock::new(None),
            graph_data_version: AtomicI64::new(-1),
            memory_ready: Arc::new(ReadinessGate::new_ready()),
            memory_ready_rebuilt: AtomicBool::new(true),
            active_collab_sessions: RwLock::new(HashMap::new()),
            explicit_task_tag: RwLock::new(None),
            active_collab_generations: RwLock::new(std::collections::HashMap::new()),
        })
    }

    /// Cached active generation for (session, agent), if this process bound one.
    pub(crate) fn cached_generation(
        &self,
        session_id: &str,
        agent: crate::collab::Agent,
    ) -> Option<u64> {
        self.active_collab_generations
            .read()
            .expect("active_collab_generations lock poisoned")
            .get(&(session_id.to_string(), agent))
            .copied()
    }

    /// Bind/refresh this process's cached active generation for (session, agent).
    pub(crate) fn set_cached_generation(
        &self,
        session_id: &str,
        agent: crate::collab::Agent,
        generation: u64,
    ) {
        self.active_collab_generations
            .write()
            .expect("active_collab_generations lock poisoned")
            .insert((session_id.to_string(), agent), generation);
    }

    /// Drop this process's cached active generation for (session, agent).
    ///
    /// Used when the cache is known to describe a DB state that never
    /// committed (a claim whose enclosing transaction rolled back). Removing
    /// the entry — rather than overwriting it with the DB value — returns the
    /// caller to the authoritative no-cache rules in
    /// `ensure_actor_generation_current`, which is the only answer that cannot
    /// admit a process at a generation it was never granted.
    pub(crate) fn clear_cached_generation(&self, session_id: &str, agent: crate::collab::Agent) {
        self.active_collab_generations
            .write()
            .expect("active_collab_generations lock poisoned")
            .remove(&(session_id.to_string(), agent));
    }

    /// Mark index as dirty after a write operation. The index will be
    /// rebuilt lazily on the next search via `ensure_index_fresh()`.
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        // Invalidate graph cache
        if let Ok(mut cache) = self.graph_cache.write() {
            *cache = None;
        }
    }

    /// Insert a single embedding into the live HNSW index without a full rebuild.
    /// Falls back to a full rebuild from DB if the index is at capacity.
    ///
    /// An embedding with no usable norm is not inserted, for the reason given
    /// on `Database::load_all_vectors`, which leaves the same rows out of
    /// every rebuild and classifies them the same way
    /// (`crate::db::drawers::embedding_norm`): an all-zero embedding is
    /// skipped at `debug`, any other unusable one with a `warn` naming the
    /// drawer (a rebuild counts them in one warning instead).
    pub fn insert_into_index(&self, drawer_id: &str, embedding: &[f32]) -> Result<(), MemoryError> {
        let mut state = self
            .index_state
            .write()
            .map_err(|e| MemoryError::Lock(format!("IndexState lock poisoned: {e}")))?;

        if state.id_map.iter().any(|id| id == drawer_id) {
            // An upsert replay may have changed the stored embedding (possibly
            // to a zero vector). Avoid appending the ID a second time; a lazy
            // rebuild refreshes the vector from SQLite before the next search.
            drop(state);
            self.mark_dirty();
            return Ok(());
        }

        let data_version = self.db.data_version()?;
        let generation = self.db.vector_generation()?;

        let usable = match crate::db::drawers::embedding_norm(embedding) {
            crate::db::drawers::EmbeddingNorm::Usable(_) => true,
            crate::db::drawers::EmbeddingNorm::Zero => {
                tracing::debug!(drawer_id = %drawer_id, "all-zero embedding left out of the vector index");
                false
            }
            crate::db::drawers::EmbeddingNorm::Unusable => {
                tracing::warn!(
                    drawer_id = %drawer_id,
                    "drawer {}",
                    crate::db::schema::UNUSABLE_NORM_LEFT_OUT
                );
                false
            }
        };
        if !usable {
            drop(state);
            // The drawer is new to the wing/room graph even though it has no
            // place in the vector index.
            if let Ok(mut cache) = self.graph_cache.write() {
                *cache = None;
            }
            return Ok(());
        }

        // A single generation change can be acknowledged if our inserted
        // vector accounts for it. If a peer committed, verify the stored row;
        // otherwise an unrelated peer vector change could be hidden.
        let one_change = state.generation.checked_add(1) == Some(generation);
        let can_acknowledge = if one_change && data_version != state.data_version {
            let bytes: Vec<u8> = embedding
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            self.db.with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM drawers WHERE id = ?1 AND embedding = ?2)",
                    rusqlite::params![drawer_id, bytes],
                    |row| row.get::<_, bool>(0),
                )?)
            })?
        } else {
            one_change
        };

        let pos = state.index.insert_one(embedding);
        if pos == usize::MAX {
            drop(state);
            tracing::info!("HNSW index at capacity; falling back to full rebuild");
            self.dirty.store(true, Ordering::Release);
            return self.rebuild_index_from_db();
        }

        // pos == id_map.len() is invariant: insert_one returns self.count before
        // incrementing, and id_map is kept in sync with the index on every insert.
        assert_eq!(
            pos,
            state.id_map.len(),
            "HNSW index position desync: pos={pos} id_map.len()={}",
            state.id_map.len()
        );
        state.id_map.push(drawer_id.to_string());
        if can_acknowledge {
            state.generation = generation;
            state.data_version = data_version;
        }

        if let Ok(mut cache) = self.graph_cache.write() {
            *cache = None;
        }

        Ok(())
    }

    /// Capture a clean index before a two-row transaction. A peer commit or a
    /// stale index disables the batch shortcut; ordinary lazy refresh remains.
    pub fn index_pair_checkpoint(&self, ids: [&str; 2]) -> Result<Option<(i64, i64)>, MemoryError> {
        let data_version = self.db.data_version()?;
        let generation = self.db.vector_generation()?;
        let state = self
            .index_state
            .read()
            .map_err(|e| MemoryError::Lock(format!("IndexState lock poisoned: {e}")))?;
        if ids[0] == ids[1]
            || self.dirty.load(Ordering::Acquire)
            || state.generation != generation
            || ids
                .iter()
                .any(|id| state.id_map.iter().any(|existing| existing == id))
        {
            return Ok(None);
        }
        Ok(Some((generation, data_version)))
    }

    /// Acknowledge both inserts only if no other connection committed and the
    /// transaction caused exactly two vector changes. Failures leave it stale.
    pub fn acknowledge_index_pair(
        &self,
        checkpoint: (i64, i64),
        ids: [&str; 2],
    ) -> Result<(), MemoryError> {
        let data_version = self.db.data_version()?;
        let generation = self.db.vector_generation()?;
        let mut state = self
            .index_state
            .write()
            .map_err(|e| MemoryError::Lock(format!("IndexState lock poisoned: {e}")))?;
        if data_version == checkpoint.1
            && checkpoint.0.checked_add(2) == Some(generation)
            && state.generation == checkpoint.0
            && !self.dirty.load(Ordering::Acquire)
            && ids
                .iter()
                .all(|id| state.id_map.iter().any(|existing| existing == id))
        {
            state.generation = generation;
            state.data_version = data_version;
        }
        Ok(())
    }

    /// If background init just completed, swap in the real embedder.
    /// Must be called before any embed operation (add, diary write, search).
    /// Idempotent: the swap happens at most once per server lifetime.
    ///
    /// Ordering note: this used to load the old `Arc<AtomicBool>` with
    /// `Ordering::Acquire`, pairing with a `Release` store in
    /// `bootstrap::run_background_memory_init`. `ReadinessGate::is_ready()`
    /// (Task 3) is documented as a plain `Relaxed` load — matching
    /// `is_warming_up()`'s existing semantics — and `resolve_ready()` stores
    /// its fast-path flag with `Relaxed` too, so there was never a `Release`
    /// counterpart on the `ReadinessGate` side to pair with an `Acquire` load
    /// in the first place; an `Acquire` load here would be acquire-in-name
    /// only, with no matching release to synchronize against. The real data
    /// this method depends on (drawers written by the background bootstrap)
    /// lives in SQLite, reached through a *separate* DB connection owned by
    /// the background thread's own `App`; cross-connection visibility is
    /// provided by SQLite's own file-level locking/WAL protocol (a syscall
    /// boundary, which is already a full barrier), not by Rust's atomic
    /// ordering on this flag. So downgrading this check to `is_ready()`
    /// (`Relaxed`) does not remove a real happens-before guarantee.
    /// Failure handling: the latch is claimed up front so the reload is
    /// single-flight, but RELEASED again if the reload fails, so the next
    /// caller retries. Leaving it claimed on failure would be permanent — the
    /// noop embedder stays installed and every later write persists an
    /// all-zero vector that no search can ever match, with each individual
    /// call returning `Ok(())`.
    pub fn ensure_embedder_ready(&self) -> Result<(), MemoryError> {
        // Fail CLOSED. Returning `Ok(())` while the gate is unresolved used to
        // leave the caller embedding through the noop embedder installed by
        // `new_server_ready`, persisting an all-zero vector that no search can
        // ever match — a silent, permanent data loss reported as success.
        //
        // That made `tools::WRITE_SHAPED_TOOLS` a *correctness* invariant: a
        // tool that embedded but was missing from the list would corrupt data
        // silently. With this check the list is only an optimization (park on
        // the gate and then succeed, rather than erroring), and the failure
        // mode of forgetting it is a loud error instead of unsearchable rows.
        if !self.memory_ready.is_ready() {
            return Err(match self.memory_ready.snapshot() {
                ReadinessState::Failed(reason) => MemoryError::NotReady(reason),
                _ => MemoryError::NotReady(
                    "server memory initialization is still in progress; the embedder \
                     is not loaded yet"
                        .to_string(),
                ),
            });
        }
        if !self.memory_ready_rebuilt.swap(true, Ordering::AcqRel) {
            if let Err(e) = self.reload_embedder() {
                self.memory_ready_rebuilt.store(false, Ordering::Release);
                return Err(e);
            }
            // Mark dirty so the HNSW index is rebuilt on the next search, picking
            // up all drawers written by the background bootstrap.
            self.dirty.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Test-only: whether a write has left the HNSW index to be rebuilt.
    #[cfg(test)]
    pub(crate) fn index_is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Rebuild the HNSW index if dirty. Called before search.
    pub fn ensure_index_fresh(&self) -> Result<(), MemoryError> {
        self.ensure_embedder_ready()?;
        let generation = self.db.vector_generation()?;
        let indexed = self
            .index_state
            .read()
            .map_err(|e| MemoryError::Lock(format!("IndexState lock poisoned: {e}")))?
            .generation;
        if self.dirty.load(Ordering::Acquire) || generation != indexed {
            self.rebuild_index_from_db()?;
        }
        Ok(())
    }

    /// Lazy-construct the production LLM reranker. Called from the pipeline on
    /// the first search where `tunables::rerank_enabled()` is true AND the field
    /// is `None`. Construction itself cannot fail — subprocess errors only
    /// surface on first `score_pairs` call, where the rerank module degrades
    /// gracefully (logs a `WARN`, returns the un-reranked candidates).
    ///
    /// Wired in from the search pipeline (step 9).
    pub(crate) fn ensure_reranker_loaded(&self) {
        {
            let r = self.reranker.read().unwrap();
            if r.is_some() {
                return;
            }
        }
        let mut w = self.reranker.write().unwrap();
        if w.is_some() {
            return; // raced — another thread loaded it
        }
        let model = crate::search::tunables::llm_rerank_model();
        let timeout =
            std::time::Duration::from_millis(crate::search::tunables::llm_rerank_timeout_ms());
        let backend = crate::search::tunables::llm_rerank_backend();

        // Backend selection: "api" → direct Anthropic Messages API (billed,
        // requires a key); anything else → local `claude` CLI via subscription
        // auth (free per call, ~1-3s subprocess startup).
        match backend {
            "api" => {
                let key = crate::search::tunables::anthropic_api_key().unwrap_or_else(|| {
                    panic!(
                        "IRONMEM_LLM_RERANK_BACKEND=api requires ANTHROPIC_API_KEY or \
                         IRONMEM_ANTHROPIC_API_KEY to be set"
                    );
                });
                let max_tokens = crate::search::tunables::llm_rerank_max_tokens();
                let client = ironrace_rerank::AnthropicApiClient::new(key, model.clone(), timeout)
                    .with_max_tokens(max_tokens);
                let reranker = ironrace_rerank::LlmReranker::new(client);
                *w = Some(Arc::new(reranker));
                tracing::info!(model = %model, backend = "api", max_tokens, "LLM reranker loaded");
            }
            _ => {
                let client = ironrace_rerank::ClaudeCliClient::new(model.clone(), timeout);
                let reranker = ironrace_rerank::LlmReranker::new(client);
                *w = Some(Arc::new(reranker));
                tracing::info!(model = %model, backend = "cli", "LLM reranker loaded");
            }
        }
    }

    /// Test-only — production code should use `ensure_reranker_loaded`.
    ///
    /// Constructs a test `App` (in-memory DB, noop embedder) and installs a
    /// pre-built `RerankerScorer` so integration tests can exercise the
    /// rerank path without booting ONNX. Mirrors `open_for_test`.
    pub fn with_reranker(
        scorer: Arc<dyn ironrace_rerank::RerankerScorer>,
    ) -> Result<Self, MemoryError> {
        let app = Self::open_for_test()?;
        *app.reranker.write().unwrap() = Some(scorer);
        Ok(app)
    }

    /// Test-only — like `with_reranker` but also sets `force_rerank` so the
    /// rerank stage runs even when the OnceLock-cached `IRONMEM_RERANK` gate is
    /// unset. Kept separate from `with_reranker` so callers that install a
    /// scorer purely to assert the env gate keeps it dormant (e.g. the
    /// rerank-disabled passthrough test) are unaffected.
    pub fn with_reranker_forced(
        scorer: Arc<dyn ironrace_rerank::RerankerScorer>,
    ) -> Result<Self, MemoryError> {
        let mut app = Self::open_for_test()?;
        app.force_rerank = true;
        *app.reranker.write().unwrap() = Some(scorer);
        Ok(app)
    }

    /// Test-only — install a concrete `LlmPreferenceExtractor` that bypasses
    /// the OnceLock-cached `tunables::pref_extractor()` selection so the
    /// pref-extract usage path is exercisable deterministically. Mirrors
    /// `with_reranker`: builds the base test `App` (in-memory DB, noop
    /// embedder) and installs the override.
    pub fn with_pref_extractor(
        extractor: Arc<crate::search::pref_extract_llm::LlmPreferenceExtractor>,
    ) -> Result<Self, MemoryError> {
        let app = Self::open_for_test()?;
        *app.pref_extractor_override.write().unwrap() = Some(extractor);
        Ok(app)
    }

    /// Swap the real embedder into this App. Called once after background init completes.
    fn reload_embedder(&self) -> Result<(), MemoryError> {
        let new_embedder = match self.config.embed_mode {
            EmbedMode::Noop => Embedder::new_noop(),
            EmbedMode::Real => {
                let model_dir = ironrace_embed::embedder::ensure_model_in_dir(
                    &self.config.model_dir,
                    !self.config.model_dir_explicit,
                )
                .map_err(MemoryError::Embed)?;
                Embedder::new(&model_dir).map_err(MemoryError::Embed)?
            }
        };
        let mut emb = self
            .embedder
            .write()
            .map_err(|e| MemoryError::Lock(format!("Embedder lock poisoned: {e}")))?;
        *emb = new_embedder;
        tracing::info!("Embedder reloaded after background init");
        Ok(())
    }

    /// Capture a conservative generation before loading vectors so commits
    /// racing the snapshot or build remain visible to the next search.
    fn rebuild_index_from_db(&self) -> Result<(), MemoryError> {
        let mut state = self
            .index_state
            .write()
            .map_err(|e| MemoryError::Lock(format!("IndexState lock poisoned: {e}")))?;
        // Clear before loading; marks arriving during the build survive it.
        let was_dirty = self.dirty.swap(false, Ordering::AcqRel);
        let result = (|| {
            let data_version = self.db.data_version()?;
            let generation = self.db.vector_generation()?;
            // Another caller may have refreshed while we waited for the lock.
            if !was_dirty && generation == state.generation {
                return Ok(());
            }
            let vectors_with_ids = self.db.load_all_vectors()?;
            let vectors: Vec<Vec<f32>> = vectors_with_ids.iter().map(|(_, v)| v.clone()).collect();
            let id_map = vectors_with_ids.into_iter().map(|(id, _)| id).collect();
            state.index = VectorIndex::build(&vectors, 100);
            state.id_map = id_map;
            state.generation = generation;
            state.data_version = data_version;
            Ok(())
        })();
        if result.is_err() {
            self.dirty.store(true, Ordering::Release);
        }
        result
    }
}

fn normalize_session_id(value: &str) -> Option<String> {
    let sanitized = crate::sanitize::sanitize_session_id(value);
    if sanitized == "unknown" {
        None
    } else {
        Some(sanitized)
    }
}

/// Extract a harness session id from MCP `initialize` params. Checks the
/// spec-sanctioned `_meta` key first (an optionally vendor-prefixed field
/// per spec; this reads the bare, unprefixed `sessionId`/`session_id`
/// form), then falls back to the legacy top-level
/// `sessionId`/`session_id` so already-released clients keep attributing
/// correctly. Each candidate is fully extracted and normalized before
/// precedence is decided, so a candidate that is merely *present* but
/// unusable (not a string, or sanitizes to `"unknown"`) falls through to the
/// next one instead of defeating it. Returns `None` if no candidate yields a
/// usable value.
///
/// Pure and connection-agnostic: callers (e.g. `mcp::server::ConnectionContext`)
/// own the "set once per connection" semantics — this function only extracts
/// and normalizes, it never mutates any state.
pub(crate) fn session_id_from_params(params: &serde_json::Value) -> Option<String> {
    let meta = params.get("_meta");
    [
        meta.and_then(|m| m.get("sessionId")),
        meta.and_then(|m| m.get("session_id")),
        params.get("sessionId"),
        params.get("session_id"),
    ]
    .into_iter()
    .flatten()
    .find_map(|v| v.as_str().and_then(normalize_session_id))
}

/// Extract a metrics harness id from MCP `initialize.clientInfo` (or
/// `_meta.clientInfo`). Pure and connection-agnostic — see
/// `session_id_from_params`.
pub(crate) fn harness_from_client_info(params: &serde_json::Value) -> Option<String> {
    let client_info = params
        .get("clientInfo")
        .or_else(|| params.get("client_info"))
        .or_else(|| params.get("_meta").and_then(|m| m.get("clientInfo")))
        .or_else(|| params.get("_meta").and_then(|m| m.get("client_info")))?;
    let name = client_info
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    crate::harness::classify_client_info(&name, crate::harness::REGISTRY).map(|id| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{HarnessSpec, TranscriptParserKind};

    // ---- ensure_embedder_ready failure handling ----------------------------

    /// `ensure_embedder_ready` swaps a one-shot latch to guarantee the real
    /// embedder is loaded at most once. If that latch is claimed *before*
    /// `reload_embedder()` is known to have succeeded, a failed load is
    /// permanent: no later call retries it, and every subsequent write embeds
    /// through the still-installed noop embedder, persisting all-zero vectors
    /// that are silently unsearchable forever.
    ///
    /// A failure must therefore leave the latch unclaimed, so the next call
    /// tries again and — until it succeeds — keeps reporting the error rather
    /// than returning `Ok(())` against a noop embedder.
    /// `ensure_embedder_ready` must FAIL rather than return `Ok(())` while the
    /// gate is unresolved. Returning `Ok` let the caller embed through the noop
    /// embedder and persist an all-zero vector that no search can ever match —
    /// silent, permanent data loss reported as success. `tools::WRITE_SHAPED_TOOLS`
    /// is documented as only an optimization *because* of this check, so the
    /// check has to be pinned.
    #[test]
    fn ensure_embedder_ready_fails_closed_while_not_ready() {
        let mut app = App::open_for_test().unwrap();

        app.memory_ready = Arc::new(ReadinessGate::new_pending());
        let pending = app.ensure_embedder_ready();
        assert!(
            matches!(pending, Err(MemoryError::NotReady(_))),
            "a Pending gate must fail closed, got {pending:?}"
        );

        let gate = ReadinessGate::new_pending();
        gate.resolve_failed("model load exploded".to_string());
        app.memory_ready = Arc::new(gate);
        let failed = app.ensure_embedder_ready();
        assert!(
            matches!(&failed, Err(MemoryError::NotReady(reason))
                if reason.contains("model load exploded")),
            "a Failed gate must surface its reason, got {failed:?}"
        );
    }

    #[test]
    fn ensure_embedder_ready_retries_after_a_failed_reload() {
        let mut app = App::open_for_test().unwrap();
        // Point at a model dir that does not exist, marked explicit so the
        // loader fails outright instead of trying to fetch a model.
        app.config.embed_mode = EmbedMode::Real;
        app.config.model_dir = std::path::PathBuf::from("/nonexistent/ironmem-test-model");
        app.config.model_dir_explicit = true;
        // `open_for_test` starts with the reload already accounted for; clear
        // it so this exercises the real post-warm-up reload path.
        app.memory_ready_rebuilt.store(false, Ordering::Release);

        let first = app.ensure_embedder_ready();
        assert!(
            first.is_err(),
            "a model dir that cannot be loaded must surface as an error"
        );

        let second = app.ensure_embedder_ready();
        assert!(
            second.is_err(),
            "a failed embedder load must be retried, not latched as done — \
             returning Ok() here would leave the noop embedder installed and \
             every later write would persist all-zero vectors"
        );
    }

    // ---- harness_from_client_info wiring -----------------------------------

    #[test]
    fn harness_from_client_info_codex_cli() {
        let params = serde_json::json!({ "clientInfo": { "name": "codex-cli", "version": "1.0" } });
        assert_eq!(harness_from_client_info(&params).as_deref(), Some("codex"));
    }

    #[test]
    fn harness_from_client_info_claude() {
        let params = serde_json::json!({ "clientInfo": { "name": "claude", "version": "1.0" } });
        assert_eq!(harness_from_client_info(&params).as_deref(), Some("claude"));
    }

    #[test]
    fn harness_from_client_info_unknown() {
        let params = serde_json::json!({ "clientInfo": { "name": "unknown-tool" } });
        assert!(harness_from_client_info(&params).is_none());
    }

    // ---- IRONMEM_HARNESS env resolution ------------------------------------
    //
    // `mcp::server::mcp_harness` reads IRONMEM_HARNESS and passes it to
    // canonicalize_input. Manipulating a process-global env var in parallel
    // tests is racy, so we test the delegate directly, which covers the same
    // logical path without shared-state races.

    #[test]
    fn env_metrics_harness_delegate_accepts_claude_code_alias() {
        // "claude-code" is an env_alias for claude; confirm canonicalize_input
        // returns "claude", which is what `mcp_harness` produces when
        // IRONMEM_HARNESS="claude-code".
        let result = crate::harness::canonicalize_input("claude-code", crate::harness::REGISTRY);
        assert_eq!(result, Some("claude"));
    }

    #[test]
    fn env_metrics_harness_delegate_unknown_returns_none() {
        // An unregistered value produces None, so `mcp_harness` also falls
        // back to its default for unknown IRONMEM_HARNESS values. "gemini"
        // cannot play this role (it is a deprecated alias of agy), so use a
        // placeholder id that is genuinely absent from REGISTRY.
        let result =
            crate::harness::canonicalize_input("not-a-real-harness", crate::harness::REGISTRY);
        assert!(result.is_none());
    }

    /// Gemini CLI is deprecated in favour of Antigravity, so its clientInfo
    /// name attributes MCP traffic to agy, as does agy's own client name. A
    /// name that merely contains the letters "agy" is not agy.
    #[test]
    fn client_info_names_for_gemini_and_antigravity_classify_as_agy() {
        let harness = |name: &str| {
            harness_from_client_info(&serde_json::json!({ "clientInfo": { "name": name } }))
        };
        assert_eq!(harness("gemini-cli").as_deref(), Some("agy"));
        assert_eq!(harness("antigravity-client").as_deref(), Some("agy"));
        assert_eq!(harness("legacy-tool"), None);
    }

    // ---- third-harness classification via injected registry -----------------

    const GEMINI_SPEC: HarnessSpec = HarnessSpec {
        id: "gemini",
        display_name: "Gemini CLI",
        binary: "gemini",
        rules_file: "GEMINI.md",
        rules_strategy: crate::harness::RulesStrategy::Import {
            directive: "@./AGENTS.md",
        },
        write_rules_default: false,
        client_info_aliases: &["gemini"],
        env_aliases: &["gemini"],
        additional_context_support: false,
        occupancy_support: false,
        transcript_parser: TranscriptParserKind::None,
        hook_output: crate::harness::HookOutputFormat::HookResponse,
        prompt_flag: None,
        deprecated_aliases: &[],
        plugin_ships_hooks: true,
        installer_registers: false,
    };

    #[test]
    fn classify_client_info_gemini_in_injected_registry() {
        // Verify that a third registered harness attributes correctly through
        // the registry-slice helper — same code path as harness_from_client_info.
        let reg = [
            crate::harness::REGISTRY[0],
            crate::harness::REGISTRY[1],
            GEMINI_SPEC,
        ];
        let result = crate::harness::classify_client_info("gemini-cli", &reg);
        assert_eq!(result, Some("gemini"));
    }

    #[test]
    fn session_id_from_params_prefers_meta_over_top_level() {
        let params = serde_json::json!({
            "sessionId": "legacy-session",
            "_meta": { "sessionId": "meta-session" }
        });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("meta-session")
        );
    }

    #[test]
    fn session_id_from_params_falls_back_to_top_level_sessionid_when_meta_absent() {
        let params = serde_json::json!({ "sessionId": "legacy-session" });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("legacy-session")
        );
    }

    #[test]
    fn session_id_from_params_falls_back_to_top_level_session_id_snake_case() {
        let params = serde_json::json!({ "session_id": "legacy-snake-session" });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("legacy-snake-session")
        );
    }

    #[test]
    fn session_id_from_params_reads_meta_session_id_snake_case() {
        let params = serde_json::json!({ "_meta": { "session_id": "meta-snake-session" } });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("meta-snake-session")
        );
    }

    #[test]
    fn session_id_from_params_falls_through_when_meta_sessionid_is_not_a_string() {
        // A real client can send `_meta: { sessionId: cfg.sessionId ?? null }`.
        // A present-but-unusable `_meta.sessionId` must not defeat a valid
        // top-level id — it should fall through to the next candidate rather
        // than committing to `_meta` on presence alone.
        let params = serde_json::json!({
            "sessionId": "legacy-session",
            "_meta": { "sessionId": null }
        });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("legacy-session")
        );
    }

    #[test]
    fn session_id_from_params_falls_through_when_meta_sessionid_is_empty_string() {
        // A real client can send `_meta: { sessionId: "" }` before it has a
        // session id populated. An empty string sanitizes to "unknown" via
        // normalize_session_id, so it must fall through rather than committing
        // to an unusable value and defeating a valid top-level id.
        let params = serde_json::json!({
            "sessionId": "legacy-session",
            "_meta": { "sessionId": "" }
        });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("legacy-session")
        );
    }

    #[test]
    fn session_id_from_params_falls_through_meta_camel_to_meta_snake_before_legacy() {
        // Top-priority candidate (_meta.sessionId) present but unusable must
        // check the SECOND-priority candidate (_meta.session_id) before
        // falling all the way to the legacy top-level fields.
        let params = serde_json::json!({
            "sessionId": "legacy-session",
            "_meta": { "sessionId": "", "session_id": "meta-snake-session" }
        });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("meta-snake-session")
        );
    }

    // ---- zero vectors stay out of the vector index (#377) ------------------

    fn unit_axis(axis: usize) -> Vec<f32> {
        let mut v = vec![0.0; ironrace_embed::EMBED_DIM];
        v[axis] = 1.0;
        v
    }

    fn zero_vector() -> Vec<f32> {
        vec![0.0; ironrace_embed::EMBED_DIM]
    }

    fn store(app: &App, id: &str, embedding: &[f32]) {
        app.db
            .insert_drawer(
                id,
                &format!("content {id}"),
                embedding,
                "w",
                "r",
                "",
                "test",
            )
            .unwrap();
    }

    /// The drawer ids in the index, sorted. Also checks that the index and
    /// `id_map` agree on the size.
    fn indexed_ids(app: &App) -> Vec<String> {
        let state = app.index_state.read().unwrap();
        assert_eq!(state.index.len(), state.id_map.len());
        let mut ids = state.id_map.clone();
        ids.sort();
        ids
    }

    #[test]
    fn rebuild_indexes_only_nonzero_vectors_and_stays_fresh_after_a_search() {
        let app = App::open_for_test().unwrap();
        store(&app, "n1", &unit_axis(1));
        store(&app, "z1", &zero_vector());
        store(&app, "n2", &unit_axis(2));
        store(&app, "z2", &zero_vector());
        app.mark_dirty();
        app.ensure_index_fresh().unwrap();
        assert_eq!(indexed_ids(&app), ["n1", "n2"]);

        // Zero vectors make the index smaller than the table but do not make
        // it stale. An unchanged search must retain the existing index.
        let before = app.index_state.read().unwrap().id_map.as_ptr();
        let filters = crate::db::SearchFilters {
            wing: None,
            room: None,
            limit: 10,
            include_superseded: false,
        };
        crate::search::pipeline::search(&app, "content", &filters).unwrap();
        assert!(!app.dirty.load(Ordering::Acquire));
        assert_eq!(before, app.index_state.read().unwrap().id_map.as_ptr());
        assert_eq!(indexed_ids(&app), ["n1", "n2"]);

        // Even a write without a local dirty mark must be observed.
        store(&app, "n3", &unit_axis(3));
        crate::search::pipeline::search(&app, "content", &filters).unwrap();
        assert_eq!(indexed_ids(&app), ["n1", "n2", "n3"]);
    }

    /// A damaged embedding is a warning naming the drawer; a deliberate zero
    /// vector is not. Neither is indexed.
    #[test]
    fn insert_into_index_warns_for_a_damaged_embedding_but_not_a_zero_one() {
        use crate::autopilot::worktree::testing::with_captured_log;

        let app = App::open_for_test().unwrap();
        store(&app, "z1", &zero_vector());
        let ((), log) = with_captured_log(|| app.insert_into_index("z1", &zero_vector()).unwrap());
        assert!(!log.contains("WARN"), "{log}");

        let mut nan = unit_axis(4);
        nan[0] = f32::NAN;
        store(&app, "nan1", &nan);
        let ((), log) = with_captured_log(|| app.insert_into_index("nan1", &nan).unwrap());
        let warnings: Vec<&str> = log.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{log}");
        assert!(warnings[0].contains("drawer_id=nan1"), "{log}");
        assert!(indexed_ids(&app).is_empty());
    }

    #[test]
    fn insert_into_index_skips_a_zero_vector_and_keeps_positions_in_step() {
        let app = App::open_for_test().unwrap();
        store(&app, "n1", &unit_axis(1));
        app.insert_into_index("n1", &unit_axis(1)).unwrap();
        store(&app, "z1", &zero_vector());

        // The skipped drawer is still new to the wing/room graph.
        *app.graph_cache.write().unwrap() = Some(MemoryGraph {
            wing_rooms: HashMap::new(),
            room_wings: HashMap::new(),
        });
        app.insert_into_index("z1", &zero_vector()).unwrap();
        assert!(app.graph_cache.read().unwrap().is_none());
        assert_eq!(indexed_ids(&app), ["n1"]);
        assert!(!app.dirty.load(Ordering::Acquire));

        // A later insert lands at the position `id_map` gives it.
        store(&app, "n2", &unit_axis(2));
        app.insert_into_index("n2", &unit_axis(2)).unwrap();
        assert_eq!(indexed_ids(&app), ["n1", "n2"]);
        let state = app.index_state.read().unwrap();
        let top = state.index.search(&unit_axis(2), 1);
        assert_eq!(state.id_map[top[0].0], "n2");
    }

    #[test]
    fn a_drawer_whose_embedding_turns_zero_or_nonzero_follows_it_in_and_out() {
        let app = App::open_for_test().unwrap();

        // Zero, then re-stored with a real vector: it enters the index.
        store(&app, "x", &zero_vector());
        app.insert_into_index("x", &zero_vector()).unwrap();
        assert!(indexed_ids(&app).is_empty());
        store(&app, "x", &unit_axis(3));
        app.insert_into_index("x", &unit_axis(3)).unwrap();
        assert_eq!(indexed_ids(&app), ["x"]);

        // Re-stored as a zero vector: the next rebuild drops it.
        store(&app, "x", &zero_vector());
        app.insert_into_index("x", &zero_vector()).unwrap();
        app.ensure_index_fresh().unwrap();
        assert!(indexed_ids(&app).is_empty());
    }

    /// A zero-vector drawer is not in the vector index but is in the
    /// wing/room graph, so deleting it through the `delete_drawer` tool must
    /// still refresh what it was part of, and leave the indexed drawer be.
    #[test]
    fn deleting_a_drawer_that_is_not_in_the_index_rebuilds_cleanly() {
        let app = App::open_for_test().unwrap();
        store(&app, "n1", &unit_axis(1));
        app.db
            .insert_drawer("z1", "content z1", &zero_vector(), "zw", "zr", "", "test")
            .unwrap();
        app.mark_dirty();
        app.ensure_index_fresh().unwrap();
        assert_eq!(indexed_ids(&app), ["n1"]);
        // Caches the graph, which holds z1's wing.
        let before = crate::search::graph::graph_stats(&app).unwrap();
        assert_eq!(before.total_wings, 2);

        let out =
            crate::mcp::tools::call_tool(&app, "delete_drawer", &serde_json::json!({ "id": "z1" }))
                .unwrap();
        assert_eq!(out["success"], true, "{out}");
        assert!(app.db.get_drawer("z1").unwrap().is_none());
        let after = crate::search::graph::graph_stats(&app).unwrap();
        assert_eq!(after.total_wings, 1, "the graph still holds z1's wing");

        app.ensure_index_fresh().unwrap();
        assert_eq!(indexed_ids(&app), ["n1"]);
        assert!(!app.dirty.load(Ordering::Acquire));
        let state = app.index_state.read().unwrap();
        let top = state.index.search(&unit_axis(1), 1);
        assert_eq!(state.id_map[top[0].0], "n1");
    }

    #[test]
    fn session_id_from_params_meta_camel_case_wins_over_meta_snake_case() {
        let params = serde_json::json!({
            "_meta": { "sessionId": "meta-camel", "session_id": "meta-snake" }
        });
        assert_eq!(
            session_id_from_params(&params).as_deref(),
            Some("meta-camel")
        );
    }
}
