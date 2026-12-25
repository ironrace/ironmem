use serde_json::{json, Value};

use crate::db::SearchFilters;
use crate::error::MemoryError;
use crate::sanitize;
use crate::search;

use super::shared::{
    drawer_id_miss_hint, optional_bool, render_search_excerpt, render_sensitive_text, sha256_hex,
    MAX_DRAWER_CONTENT_CHARS, MAX_SEARCH_EXCERPT_CHARS, MAX_SEARCH_LIMIT,
    MAX_SEARCH_RESPONSE_CHARS, MAX_SENSITIVE_FIELD_CHARS,
};
use crate::mcp::app::App;
use crate::mcp::readiness::ReadinessState;

/// Visible to the rest of the crate (see the `pub(crate) use` re-export in
/// `mcp/tools/mod.rs`) so `crate::autopilot` can compute the exact same
/// logical-key-derived drawer id/source-file this module does, instead of
/// hardcoding its own copy of these literals that could silently drift out
/// of sync.
pub(crate) const LOGICAL_KEY_SOURCE_PREFIX: &str = "logical:";
pub(crate) const LOGICAL_KEY_ID_PREFIX: &str = "logical-key:";

/// `add_drawer`'s arguments after validation. Borrows `content` from the
/// request (`sanitize_content` returns a borrowed slice).
pub(super) struct AddDrawerArgs<'a> {
    content: &'a str,
    wing: String,
    room: String,
    logical_key: Option<String>,
    supersedes: Option<String>,
}

/// Readiness-independent validation for `add_drawer`.
///
/// Split out from the handler so the daemon can reject a malformed call
/// *before* parking it on the readiness gate — none of this depends on the
/// embedder or index being up. The handler calls it too, so there is exactly
/// one definition of what a valid `add_drawer` is.
pub(super) fn validate_add_drawer_args(args: &Value) -> Result<AddDrawerArgs<'_>, MemoryError> {
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MemoryError::Validation("content is required".into()))?;
    let wing = args
        .get("wing")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MemoryError::Validation("wing is required".into()))?;
    let room = args
        .get("room")
        .and_then(|v| v.as_str())
        .unwrap_or("general");
    let logical_key = args
        .get("logical_key")
        .and_then(|v| v.as_str())
        .map(|v| sanitize::sanitize_logical_key(v, "logical_key"))
        .transpose()?;
    let supersedes = match args.get("supersedes") {
        Some(value) => {
            // Any string, as `get_drawer` takes: a ChromaDB-imported drawer keeps
            // its source id, and that is the id recall and `search` show for it
            // (#376). One that names no drawer fails below as not found, with
            // `drawer_id_miss_hint` in the error when the id is no native shape.
            let value = value.as_str().ok_or_else(|| {
                MemoryError::Validation("supersedes must be a drawer id string".into())
            })?;
            Some(value.to_string())
        }
        None => None,
    };

    Ok(AddDrawerArgs {
        content: sanitize::sanitize_content(content, MAX_DRAWER_CONTENT_CHARS)?,
        wing: sanitize::sanitize_name(wing, "wing")?,
        room: sanitize::sanitize_name(room, "room")?,
        logical_key,
        supersedes,
    })
}

pub(super) fn handle_add_drawer(app: &App, args: &Value) -> Result<Value, MemoryError> {
    // Readiness is already resolved by the time this runs (see
    // `tools::WRITE_SHAPED_TOOLS`); validation is split out so
    // `precheck_write_request` can reject a malformed call BEFORE the wait.
    let add_args = validate_add_drawer_args(args)?;

    app.ensure_embedder_ready()?;

    let embedding = {
        let mut emb = app
            .embedder
            .write()
            .map_err(|e| MemoryError::Lock(format!("Embedder lock poisoned: {e}")))?;
        emb.embed_one(add_args.content)
            .map_err(MemoryError::Embed)?
    };

    handle_add_drawer_with_embedding(app, add_args, embedding)
}

/// `supersedes` named no drawer. That is an error, not a `found: false`, because
/// nothing can be filed as the successor of a drawer that is not there; but with
/// no shape rule on the id (#376) a shortened or padded id lands here too, so the
/// error carries the hint `get_drawer` and `delete_drawer` put on the same miss.
/// It stays a `NotFound`, and every other error passes through untouched.
fn explain_supersedes_miss(error: MemoryError, predecessor_id: &str) -> MemoryError {
    match (error, drawer_id_miss_hint(predecessor_id)) {
        (MemoryError::NotFound(message), Some(hint))
            if message == crate::db::drawers::PREDECESSOR_NOT_FOUND =>
        {
            MemoryError::NotFound(format!("{message}. {hint}"))
        }
        (error, _) => error,
    }
}

/// Finish an `add_drawer` after its primary content has been embedded.
///
/// Keeping the storage half separate makes the transaction and post-write
/// advisory behavior testable with a real, non-zero vector without changing
/// production embedding semantics.
fn handle_add_drawer_with_embedding(
    app: &App,
    add_args: AddDrawerArgs<'_>,
    embedding: Vec<f32>,
) -> Result<Value, MemoryError> {
    let AddDrawerArgs {
        content,
        wing,
        room,
        logical_key,
        supersedes,
    } = add_args;
    let id_basis = logical_key
        .as_ref()
        .map(|key| format!("{LOGICAL_KEY_ID_PREFIX}{key}"))
        .unwrap_or_else(|| content.to_string());
    let id = crate::db::drawers::generate_id(&id_basis, &wing, &room);
    if supersedes.as_deref() == Some(id.as_str()) {
        return Err(MemoryError::Validation(
            "successor drawer must differ from predecessor drawer".into(),
        ));
    }
    let source_file = logical_key
        .as_ref()
        .map(|key| format!("{LOGICAL_KEY_SOURCE_PREFIX}{key}"))
        .unwrap_or_default();

    // Compute synthetic sibling, if enrichment is enabled and content qualifies.
    let synth: Option<(String, String, Vec<f32>)> =
        build_synthetic(app, content, &wing, &room, &id)?;

    let pair_checkpoint =
        synth
            .as_ref()
            .and_then(|(sid, _, _)| match app.index_pair_checkpoint([&id, sid]) {
                Ok(checkpoint) => checkpoint,
                Err(e) => {
                    tracing::warn!(error = %e, "index pair checkpoint failed");
                    None
                }
            });

    app.db.with_transaction(|tx| {
        crate::db::schema::Database::insert_drawer_tx(
            tx,
            &id,
            content,
            &embedding,
            &wing,
            &room,
            &source_file,
            "mcp",
        )?;
        if let Some(predecessor_id) = supersedes.as_deref() {
            // Mirror the delete path's guard: protocol-internal collab state and
            // synthetic enrichment siblings are addressable by id, so without
            // this any client could hide an accepted plan (or strip a parent's
            // enrichment) by naming it as a predecessor.
            if crate::db::schema::Database::is_referenced_collab_drawer_tx(tx, predecessor_id)? {
                return Err(MemoryError::Validation(
                    "cannot supersede a drawer referenced by a collab session".into(),
                ));
            }
            if is_synthetic_drawer_tx(tx, predecessor_id)? {
                return Err(MemoryError::Validation(
                    "cannot supersede a synthetic enrichment drawer".into(),
                ));
            }
            crate::db::schema::Database::mark_drawer_superseded_tx(
                tx,
                predecessor_id,
                &id,
                &wing,
                &room,
            )
            .map_err(|error| explain_supersedes_miss(error, predecessor_id))?;
        }
        if let Some((sid, scontent, semb)) = synth.as_ref() {
            let parent_ref = format!("{}{id}", crate::db::drawers::PREF_SENTINEL);
            crate::db::schema::Database::insert_drawer_tx(
                tx,
                sid,
                scontent,
                semb,
                &wing,
                &room,
                &parent_ref,
                "mcp",
            )?;
        }
        crate::db::schema::Database::wal_log_tx(
            tx,
            "add_drawer",
            &json!({
                "id": &id,
                "wing": &wing,
                "room": &room,
                "synth": synth.is_some(),
                "logical_key": logical_key.as_deref(),
                "supersedes": supersedes.as_deref(),
            }),
            None,
        )?;
        Ok(())
    })?;

    // The transaction has committed, so a failure here must not be reported as
    // a write failure: the predecessor is already marked, and a client that
    // retried with revised wording would be hard-rejected as "already
    // superseded by a different successor" — unable to ever complete the write.
    let mut index_deferred = false;
    if let Err(e) = app.insert_into_index(&id, &embedding) {
        tracing::warn!(
            error = %e,
            drawer_id = %id,
            "index insert failed after commit; marking dirty for rebuild"
        );
        app.mark_dirty();
        index_deferred = true;
    }
    if let Some((sid, _, semb)) = synth.as_ref() {
        if let Err(e) = app.insert_into_index(sid, semb) {
            tracing::warn!(
                error = %e,
                parent = %id,
                synth = %sid,
                "pref_enrich index insert failed; marking dirty for rebuild"
            );
            app.mark_dirty();
        } else if !index_deferred {
            if let Some(checkpoint) = pair_checkpoint {
                if let Err(e) = app.acknowledge_index_pair(checkpoint, [&id, sid]) {
                    tracing::warn!(error = %e, "index pair acknowledgement failed; marking dirty");
                    app.mark_dirty();
                }
            }
        }
    }

    let mut out = json!({
        "success": true,
        "id": &id,
        "wing": &wing,
        "room": &room,
        "synth": synth.is_some(),
        "id_strategy": if logical_key.is_some() { "logical_key" } else { "content" },
    });
    if let Some(key) = logical_key {
        out["logical_key"] = json!(key);
    }
    if let Some(predecessor_id) = supersedes {
        out["supersedes"] = json!(predecessor_id);
    }
    if index_deferred {
        out["index"] = json!("deferred");
    }

    // A duplicate is an advisory relationship only: the durable add has already
    // committed (and is either indexed or queued for the lazy rebuild), so a
    // read-side failure must not turn it into a client-visible write failure or
    // imply any destructive action. It is still reported, because "check
    // failed" and "no duplicate" are different answers to the caller.
    match app.db.find_near_duplicate(&embedding, &wing, &room, &id) {
        Ok(Some((candidate_id, score))) => {
            out["dedup_hint"] = json!({ "id": candidate_id, "score": score });
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(error = %error, drawer_id = %id, "add_drawer near-duplicate advisory check failed");
            out["dedup_hint_status"] = json!("unavailable");
        }
    }
    Ok(out)
}

/// Build a synthetic preference-enrichment drawer, or return Ok(None) if the
/// tunable is off, the content doesn't look conversational, or the extractor
/// produced no phrases. A failure to embed the synthetic body logs at warn
/// and returns Ok(None) — the parent insert continues unaffected.
fn build_synthetic(
    app: &App,
    content: &str,
    wing: &str,
    room: &str,
    parent_id: &str,
) -> Result<Option<(String, String, Vec<f32>)>, MemoryError> {
    use ironrace_pref_extract::{
        looks_conversational, synthesize_doc, PreferenceExtractor, RegexPreferenceExtractor,
    };
    use std::time::Duration;

    if !crate::search::tunables::pref_enrich_enabled() {
        return Ok(None);
    }
    if !looks_conversational(content) {
        return Ok(None);
    }
    // Record a `pref_extract` token_usage row from an LLM response (non-fatal:
    // a failed insert logs at warn and is dropped — pref-enrich is best-effort).
    let record_pref_usage = |resp: &ironrace_rerank::LlmResponse| {
        let ctx = crate::metrics::MetricsContext::resolve(app, None);
        let row = crate::db::metrics::new_token_usage_from_llm(
            "pref_extract",
            resp,
            chrono::Utc::now().to_rfc3339(),
        )
        .with_context(&ctx);
        if let Err(e) = app.db.insert_token_usage(&row) {
            tracing::warn!(
                error = %e,
                source = %row.source,
                model = ?row.model,
                "pref_extract token_usage insert failed"
            );
        }
    };

    // Test-only seam: a concrete `LlmPreferenceExtractor` override bypasses the
    // OnceLock-cached tunable selection so the usage path is deterministic.
    let override_extractor = app.pref_extractor_override.read().unwrap().clone();

    let phrases: Vec<String> = if let Some(extractor) = override_extractor {
        let (phrases, response) = extractor.extract_with_response(content);
        if let Some(resp) = response {
            record_pref_usage(&resp);
        }
        phrases
    } else {
        match crate::search::tunables::pref_extractor() {
            "llm" => {
                let timeout = Duration::from_millis(crate::search::tunables::pref_llm_timeout_ms());
                let model = crate::search::tunables::pref_llm_model();
                let extractor = match crate::search::tunables::pref_llm_backend() {
                    "api" => crate::search::pref_extract_llm::api_extractor(
                        model,
                        crate::search::tunables::pref_llm_max_tokens(),
                        timeout,
                    ),
                    _ => crate::search::pref_extract_llm::cli_extractor(model, timeout),
                };
                let (phrases, response) = extractor.extract_with_response(content);
                if let Some(resp) = response {
                    record_pref_usage(&resp);
                }
                phrases
            }
            _ => RegexPreferenceExtractor.extract(content),
        }
    };
    let synth_body = match synthesize_doc(&phrases) {
        Some(s) => s,
        None => return Ok(None),
    };
    let synth_id = crate::db::drawers::generate_id(&synth_body, wing, room);
    let synth_emb = {
        let mut emb = app
            .embedder
            .write()
            .map_err(|e| MemoryError::Lock(format!("Embedder lock poisoned: {e}")))?;
        match emb.embed_one(&synth_body) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, parent = parent_id, "pref_enrich embed failed; skipping synth");
                return Ok(None);
            }
        }
    };
    tracing::debug!(
        parent = parent_id,
        synth = %synth_id,
        phrases = phrases.len(),
        "pref_enrich"
    );
    Ok(Some((synth_id, synth_body, synth_emb)))
}

/// Fetch a single drawer by its exact id or logical key. This is the deterministic
/// counterpart to `add_drawer`: `search` ranks semantically and cannot reliably
/// return a specific freshly-written staging drawer, so any flow that stages an
/// artifact under a known ID or stable logical key (e.g. a collab checkpoint)
/// needs this to read it back. By default it returns the full body
/// (subject only to access-mode redaction); callers that only need identity or
/// freshness checks can pass `include_content:false`, `max_chars`, or
/// `hash_only:true`.
pub(super) fn handle_get_drawer(app: &App, args: &Value) -> Result<Value, MemoryError> {
    let id = match (
        args.get("id").and_then(|v| v.as_str()),
        args.get("logical_key").and_then(|v| v.as_str()),
    ) {
        (Some(_), Some(_)) => {
            return Err(MemoryError::Validation(
                "id and logical_key are mutually exclusive".into(),
            ));
        }
        (Some(id), None) => {
            // No shape check (unlike `validate_hex_id`): the ChromaDB migration keeps
            // source ids verbatim, with no charset or length limit, and prompt recall
            // hands a recalled row's id out as a pointer that must open here
            // (#376). The id is only ever an exact-match bound SQL parameter, so any
            // string is safe; one that matches no row is a miss, not an error, and
            // the miss carries `drawer_id_miss_hint` when the id is no native shape.
            id.to_string()
        }
        (None, Some(logical_key)) => {
            let wing = args.get("wing").and_then(|v| v.as_str()).ok_or_else(|| {
                MemoryError::Validation("wing is required with logical_key".into())
            })?;
            let room = args
                .get("room")
                .and_then(|v| v.as_str())
                .unwrap_or("general");
            let wing = sanitize::sanitize_name(wing, "wing")?;
            let room = sanitize::sanitize_name(room, "room")?;
            let logical_key = sanitize::sanitize_logical_key(logical_key, "logical_key")?;
            crate::db::drawers::generate_id(
                &format!("{LOGICAL_KEY_ID_PREFIX}{logical_key}"),
                &wing,
                &room,
            )
        }
        (None, None) => {
            return Err(MemoryError::Validation(
                "id or logical_key with wing is required".into(),
            ));
        }
    };
    let hash_only = args
        .get("hash_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_content = !hash_only
        && args
            .get("include_content")
            .and_then(Value::as_bool)
            .unwrap_or(true);
    let max_chars = match args.get("max_chars") {
        Some(value) => {
            let raw = value.as_u64().ok_or_else(|| {
                MemoryError::Validation("max_chars must be a non-negative integer".into())
            })?;
            usize::try_from(raw)
                .unwrap_or(MAX_DRAWER_CONTENT_CHARS)
                .min(MAX_DRAWER_CONTENT_CHARS)
        }
        None => MAX_DRAWER_CONTENT_CHARS,
    };

    let drawer = match app.db.get_drawer(&id)? {
        Some(d) => d,
        None => {
            let mut miss = json!({ "found": false, "id": id });
            if let Some(hint) = drawer_id_miss_hint(&id) {
                miss["hint"] = json!(hint);
            }
            return Ok(miss);
        }
    };

    let redact_content = app.config.mcp_access_mode.redacts_sensitive_content();
    let content_chars = drawer.content.chars().count();
    let (content, truncated, redacted) = if include_content {
        let (content, truncated, redacted, _consumed) =
            render_sensitive_text(&drawer.content, max_chars, redact_content);
        (Some(content), Some(truncated), redacted)
    } else {
        (None, None, redact_content)
    };

    // Parity: when the body is redacted, also withhold source_file (a filesystem
    // path) and added_by — both are potentially sensitive metadata. wing/room/
    // filed_at/date are structural locators and are always returned.
    let source_file = if redact_content {
        Value::Null
    } else {
        json!(drawer.source_file)
    };
    let added_by = if redact_content {
        Value::Null
    } else {
        json!(drawer.added_by)
    };

    let mut out = json!({
        "found": true,
        "id": drawer.id,
        "content_included": include_content && !redacted,
        "content_redacted": redacted,
        "content_chars": content_chars,
        "wing": drawer.wing,
        "room": drawer.room,
        "source_file": source_file,
        "added_by": added_by,
        "filed_at": drawer.filed_at,
        "date": drawer.date,
        "superseded_by": drawer.superseded_by,
    });
    if let Some(content) = content {
        out["content"] = content;
    }
    if let Some(truncated) = truncated {
        out["content_truncated"] = json!(truncated);
    }
    if hash_only && !redacted {
        out["content_hash"] = json!(sha256_hex(&drawer.content));
        out["hash_only"] = json!(true);
    } else if hash_only {
        out["hash_only"] = json!(true);
        out["content_hash_redacted"] = json!(true);
    }
    Ok(out)
}

pub(super) fn handle_delete_drawer(app: &App, args: &Value) -> Result<Value, MemoryError> {
    let id = args
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MemoryError::Validation("id is required".into()))?;
    // No shape check, for the reason `get_drawer` has none: recall and `search`
    // show a ChromaDB-imported drawer under its source id, and a drawer an agent
    // can open it must be able to remove (#376). The id is an exact-match bound
    // SQL parameter here and in the sibling cascade, whose `pref:` prefix keeps
    // it to synthetic rows whatever the id is.
    let deleted = app.db.with_transaction(|tx| {
        if crate::db::schema::Database::is_referenced_collab_drawer_tx(tx, id)? {
            return Err(MemoryError::Validation(
                "cannot delete a drawer referenced by collab state".to_string(),
            ));
        }
        let deleted = crate::db::schema::Database::delete_drawer_tx(tx, id)?;
        crate::db::schema::Database::wal_log_tx(tx, "delete_drawer", &json!({"id": id}), None)?;
        Ok(deleted)
    })?;

    if deleted {
        app.mark_dirty();
    }

    let mut out = json!({ "success": deleted, "id": id });
    if !deleted {
        if let Some(hint) = drawer_id_miss_hint(id) {
            out["hint"] = json!(hint);
        }
    }
    Ok(out)
}

pub(super) fn handle_list_wings(app: &App) -> Result<Value, MemoryError> {
    let wings = app.db.wing_counts()?;
    Ok(json!({
        "wings": wings.into_iter().collect::<std::collections::HashMap<_, _>>()
    }))
}

pub(super) fn handle_list_rooms(app: &App, args: &Value) -> Result<Value, MemoryError> {
    let wing = match args.get("wing").and_then(|v| v.as_str()) {
        Some(w) => Some(sanitize::sanitize_name(w, "wing")?),
        None => None,
    };
    let rooms = app.db.room_counts(wing.as_deref())?;
    Ok(json!({
        "wing": wing.as_deref().unwrap_or("all"),
        "rooms": rooms.into_iter().collect::<std::collections::HashMap<_, _>>()
    }))
}

pub(super) fn handle_get_taxonomy(app: &App) -> Result<Value, MemoryError> {
    let taxonomy = app.db.taxonomy()?;
    Ok(json!({ "taxonomy": taxonomy }))
}

pub(super) fn handle_search(app: &App, args: &Value) -> Result<Value, MemoryError> {
    // Validate request options before readiness can return a soft or terminal
    // response.
    let full = optional_bool(args, "full", false)?;
    let include_superseded = optional_bool(args, "include_superseded", false)?;

    match app.readiness_snapshot() {
        ReadinessState::Ready => {}
        // Non-terminal: the soft body is honest — the caller should retry.
        ReadinessState::Pending => {
            return Ok(json!({
                "warming_up": true,
                "message": "Memory server is initializing. Search will be available shortly.",
                "results": [],
            }));
        }
        // Terminal: nothing will resolve this short of a restart, so
        // "available shortly" would be a promise the server cannot keep, and
        // an empty result set would read as "no matches" rather than "no
        // search". Fail loudly instead.
        ReadinessState::Failed(reason) => return Err(MemoryError::NotReady(reason)),
    }
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MemoryError::Validation("query is required".into()))?;

    let filters = SearchFilters {
        wing: args.get("wing").and_then(|v| v.as_str()).map(String::from),
        room: args.get("room").and_then(|v| v.as_str()).map(String::from),
        limit: (args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize)
            .min(MAX_SEARCH_LIMIT),
        include_superseded,
    };

    let result = search::pipeline::search(app, query, &filters)?;

    let mut remaining_content_budget = MAX_SEARCH_RESPONSE_CHARS;
    let redact_content = app.config.mcp_access_mode.redacts_sensitive_content();

    let results: Vec<Value> = result
        .results
        .iter()
        .map(|sd| {
            if full {
                let (content, truncated, redacted, consumed_chars) = render_sensitive_text(
                    &sd.drawer.content,
                    remaining_content_budget.min(MAX_SENSITIVE_FIELD_CHARS),
                    redact_content,
                );
                remaining_content_budget = remaining_content_budget.saturating_sub(consumed_chars);
                let mut row = json!({
                    "id": sd.drawer.id,
                    "content": content,
                    "content_truncated": truncated,
                    "content_redacted": redacted,
                    "wing": sd.drawer.wing,
                    "room": sd.drawer.room,
                    "score": sd.score,
                    "date": sd.drawer.date,
                });
                label_superseded(&mut row, sd);
                row
            } else {
                let (excerpt, truncated, redacted, consumed_chars) = render_search_excerpt(
                    &sd.drawer.content,
                    &result.sanitizer_info.clean_query,
                    remaining_content_budget.min(MAX_SEARCH_EXCERPT_CHARS),
                    redact_content,
                );
                remaining_content_budget = remaining_content_budget.saturating_sub(consumed_chars);
                let mut row = json!({
                    "id": sd.drawer.id,
                    "excerpt": excerpt,
                    "excerpt_truncated": truncated,
                    "content_redacted": redacted,
                    "wing": sd.drawer.wing,
                    "room": sd.drawer.room,
                    "score": sd.score,
                    "date": sd.drawer.date,
                });
                label_superseded(&mut row, sd);
                row
            }
        })
        .collect();

    let mut response = json!({
        "results": results,
        "total_candidates": result.total_candidates,
        "query_sanitized": result.sanitizer_info.was_sanitized,
        "sanitizer_method": result.sanitizer_info.method,
    });
    response["content_mode"] = json!(if full { "full" } else { "excerpt" });
    Ok(response)
}

/// True when the drawer is a synthetic preference-enrichment sibling, which is
/// identified by the `pref:` sentinel in its `source_file`.
fn is_synthetic_drawer_tx(
    tx: &rusqlite::Transaction<'_>,
    drawer_id: &str,
) -> Result<bool, MemoryError> {
    use rusqlite::OptionalExtension;
    let source_file: Option<String> = tx
        .query_row(
            "SELECT source_file FROM drawers WHERE id = ?1",
            rusqlite::params![drawer_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(source_file.is_some_and(|source| source.starts_with(crate::db::drawers::PREF_SENTINEL)))
}

/// Tag a search result that is retained history rather than current state.
///
/// Only emitted when set, so the common all-current response keeps its existing
/// size. Without it an `include_superseded: true` response is an unlabelled mix
/// of current and historical rows — and a predecessor often outscores its own
/// successor, since their embeddings are near-identical and the older phrasing
/// may match the query better.
fn label_superseded(row: &mut Value, sd: &crate::db::ScoredDrawer) {
    if let Some(successor) = sd.drawer.superseded_by.as_deref() {
        row["superseded_by"] = json!(successor);
    }
}

/// Build both collab status fields from one App snapshot. Keeping the legacy
/// id derivation here prevents a second map read from contradicting the list
/// when a concurrent handler changes scoped bindings.
fn active_collab_status_fields_from_snapshot(
    snapshot: Vec<(String, String, String)>,
) -> (Value, Value) {
    let active_collab_session_id = match snapshot.as_slice() {
        [(_, _, session_id)] => Value::String(session_id.clone()),
        _ => Value::Null,
    };
    let active_collab_sessions = Value::Array(
        snapshot
            .into_iter()
            .map(|(repo_path, branch, session_id)| {
                json!({
                    "repo_path": repo_path,
                    "branch": branch,
                    "session_id": session_id,
                })
            })
            .collect(),
    );
    (active_collab_sessions, active_collab_session_id)
}

pub(super) fn handle_status(app: &App, args: &Value) -> Result<Value, MemoryError> {
    let set_tag = args.get("set_task_tag").and_then(Value::as_str);
    let clear_tag = args
        .get("clear_task_tag")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if set_tag.is_some() && clear_tag {
        return Err(MemoryError::Validation(
            "set_task_tag and clear_task_tag are mutually exclusive".into(),
        ));
    }
    if let Some(tag) = set_tag {
        // sanitize_name allows hyphens in the middle (e.g. "issue-85") and
        // enforces a safe character set; round-trips unchanged for normal slugs.
        let tag = sanitize::sanitize_name(tag, "task_tag")?;
        app.set_explicit_task_tag(&tag);
    } else if clear_tag {
        app.clear_explicit_task_tag();
    }

    let total = app.db.count_drawers(None)?;
    let wings = app.db.wing_counts()?;
    let kg = crate::db::knowledge_graph::KnowledgeGraph::new(&app.db);
    let kg_stats = kg.stats()?;

    // `status` deliberately reports a failed gate rather than erroring on it:
    // it is the endpoint clients are told to poll to diagnose the server, so
    // it has to stay answerable when the server is broken.
    let (readiness_label, readiness_error) = match app.readiness_snapshot() {
        ReadinessState::Ready => ("ready", None),
        ReadinessState::Pending => ("warming_up", None),
        ReadinessState::Failed(reason) => ("failed", Some(reason)),
    };
    let (active_collab_sessions, active_collab_session_id) =
        active_collab_status_fields_from_snapshot(app.active_collab_sessions_snapshot());

    Ok(json!({
        "total_drawers": total,
        "wings": wings.into_iter().collect::<std::collections::HashMap<_, _>>(),
        "knowledge_graph": kg_stats,
        "memory_protocol": crate::bootstrap::MEMORY_PROTOCOL,
        // `warming_up` stays a bool for compatibility with existing clients
        // (and the README's poll-until-false instruction). `readiness` is what
        // distinguishes "keep polling" from "this server is not coming up" —
        // without it a client told to poll `warming_up` would loop forever
        // against a server that failed at startup.
        "warming_up": app.is_warming_up(),
        "readiness": readiness_label,
        "readiness_error": readiness_error,
        "task_tag": app.explicit_task_tag_snapshot(),
        "active_collab_sessions": active_collab_sessions,
        "active_collab_session_id": active_collab_session_id,
        "metrics": crate::report::one_line_summary(&app.db),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, EmbedMode, McpAccessMode};
    use crate::mcp::readiness::ReadinessGate;
    use serde_json::json;
    use std::sync::Arc;

    fn test_app() -> Arc<App> {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            db_path: dir.path().join("mem.sqlite3"),
            model_dir: dir.path().join("model"),
            model_dir_explicit: true,
            state_dir: dir.path().join("state"),
            mcp_access_mode: McpAccessMode::Trusted,
            embed_mode: EmbedMode::Noop,
        };
        // Leak the tempdir so the DB file outlives the test.
        std::mem::forget(dir);
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(App::new(config).unwrap())
    }

    fn test_app_readonly() -> Arc<App> {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            db_path: dir.path().join("mem.sqlite3"),
            model_dir: dir.path().join("model"),
            model_dir_explicit: true,
            state_dir: dir.path().join("state"),
            mcp_access_mode: McpAccessMode::ReadOnly,
            embed_mode: EmbedMode::Noop,
        };
        std::mem::forget(dir);
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(App::new(config).unwrap())
    }

    #[test]
    fn status_sets_clears_and_echoes_task_tag() {
        let app = test_app();

        // set_task_tag stores the tag and echoes it in the response
        let out = handle_status(&app, &json!({"set_task_tag": "issue-85"})).unwrap();
        assert_eq!(out["task_tag"].as_str(), Some("issue-85"));
        assert_eq!(
            app.explicit_task_tag_snapshot().as_deref(),
            Some("issue-85")
        );

        // Existing structural keys must still be present
        assert!(out.get("total_drawers").is_some(), "total_drawers missing");
        assert!(out.get("wings").is_some(), "wings missing");
        assert!(
            out.get("knowledge_graph").is_some(),
            "knowledge_graph missing"
        );
        assert!(
            out.get("memory_protocol").is_some(),
            "memory_protocol missing"
        );
        assert!(out.get("warming_up").is_some(), "warming_up missing");

        // The replacement collection makes an idle status explicit.
        assert_eq!(out["active_collab_sessions"], json!([]));
        // active_collab_session_id is echoed for the legacy single-session case.
        assert!(
            out["active_collab_session_id"].is_null(),
            "active_collab_session_id must be null when unset"
        );

        // plain status call (no args) echoes current tag
        let out = handle_status(&app, &json!({})).unwrap();
        assert_eq!(
            out["task_tag"].as_str(),
            Some("issue-85"),
            "plain status echoes current tag"
        );

        // clear_task_tag removes the tag
        let out = handle_status(&app, &json!({"clear_task_tag": true})).unwrap();
        assert!(out["task_tag"].is_null());
        assert!(app.explicit_task_tag_snapshot().is_none());
    }

    #[test]
    fn status_reports_one_active_collab_scope() {
        let app = test_app();
        app.set_active_collab_session_for_scope("session-main", "/repo", "main");

        let out = handle_status(&app, &json!({})).unwrap();

        assert_eq!(out["active_collab_session_id"], json!("session-main"));
        assert_eq!(
            out["active_collab_sessions"],
            json!([{
                "repo_path": "/repo",
                "branch": "main",
                "session_id": "session-main",
            }])
        );
    }

    #[test]
    fn status_reports_all_active_collab_scopes_in_stable_order() {
        let app = test_app();
        app.set_active_collab_session_for_scope("session-z", "/z-repo", "main");
        app.set_active_collab_session_for_scope("session-feature", "/a-repo", "feature");
        app.set_active_collab_session_for_scope("session-main", "/a-repo", "main");

        let out = handle_status(&app, &json!({})).unwrap();

        assert!(
            out["active_collab_session_id"].is_null(),
            "legacy single-session field must remain null when scopes are ambiguous"
        );
        assert_eq!(
            out["active_collab_sessions"],
            json!([
                {
                    "repo_path": "/a-repo",
                    "branch": "feature",
                    "session_id": "session-feature",
                },
                {
                    "repo_path": "/a-repo",
                    "branch": "main",
                    "session_id": "session-main",
                },
                {
                    "repo_path": "/z-repo",
                    "branch": "main",
                    "session_id": "session-z",
                },
            ])
        );
    }

    #[test]
    fn active_collab_status_fields_use_one_snapshot_for_list_and_legacy_id() {
        let snapshot = vec![
            (
                "/repo-a".to_string(),
                "main".to_string(),
                "session-a".to_string(),
            ),
            (
                "/repo-b".to_string(),
                "main".to_string(),
                "session-b".to_string(),
            ),
        ];

        let (sessions, legacy_id) = active_collab_status_fields_from_snapshot(snapshot);

        assert!(legacy_id.is_null());
        assert_eq!(
            sessions,
            json!([
                {"repo_path": "/repo-a", "branch": "main", "session_id": "session-a"},
                {"repo_path": "/repo-b", "branch": "main", "session_id": "session-b"},
            ])
        );
    }

    #[test]
    fn status_includes_one_line_metrics_summary() {
        let app = test_app();
        let out = handle_status(&app, &json!({})).unwrap();
        assert_eq!(
            out["metrics"].as_str(),
            Some("no metrics recorded yet"),
            "empty DB status summary"
        );

        app.db
            .upsert_task_outcome(&crate::db::TaskOutcome {
                task_tag: "issue-status".into(),
                collab_session_id: Some("sess-status".into()),
                started_at: Some("2026-06-01T00:00:00Z".into()),
                done_at: Some("2026-06-02T00:00:00Z".into()),
                outcome: Some("merged".into()),
                review_rounds: 0,
                fix_commits: 0,
                handoffs: 0,
                pr_url: None,
            })
            .unwrap();
        app.db
            .insert_token_usage(&crate::db::NewTokenUsage {
                ts: "2026-06-01T01:00:00Z".into(),
                source: "llm_rerank".into(),
                harness: "claude".into(),
                model: Some("claude-opus-4-8".into()),
                tool_name: None,
                session_id: None,
                collab_session_id: Some("sess-status".into()),
                collab_phase: Some("impl".into()),
                task_tag: None,
                input_tokens: 1_000_000,
                output_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                estimated: false,
                chars: 0,
                cost_usd: None,
                map_status: None,
                turn_id: None,
                area: None,
                original_response_bytes: None,
                compacted_response_bytes: None,
            })
            .unwrap();

        let out = handle_status(&app, &json!({})).unwrap();
        assert_eq!(
            out["metrics"].as_str(),
            Some("1 tasks · 1000000 measured tokens · $5.00 (§7) · baseline 1/10")
        );
        // existing keys preserved
        assert!(out.get("total_drawers").is_some());
        assert!(out.get("active_collab_session_id").is_some());
    }

    #[test]
    fn status_rejects_set_and_clear_together() {
        let app = test_app();
        assert!(
            handle_status(&app, &json!({"set_task_tag": "x", "clear_task_tag": true})).is_err()
        );
    }

    #[test]
    fn status_tag_set_writes_no_db_rows_in_read_only_mode() {
        let app = test_app_readonly();

        // Before: no token_usage rows
        let rows_before = app
            .db
            .query_token_usage(&crate::db::metrics::TokenUsageQuery::default())
            .unwrap();

        // set_task_tag must succeed (it's process-local state, not a DB write)
        let out = handle_status(&app, &json!({"set_task_tag": "issue-85"})).unwrap();
        assert_eq!(out["task_tag"].as_str(), Some("issue-85"));
        assert_eq!(
            app.explicit_task_tag_snapshot().as_deref(),
            Some("issue-85")
        );

        // After: still no token_usage rows (tag is process-local only)
        let rows_after = app
            .db
            .query_token_usage(&crate::db::metrics::TokenUsageQuery::default())
            .unwrap();
        assert_eq!(
            rows_before.len(),
            rows_after.len(),
            "set_task_tag must not write any DB rows"
        );

        // Also check task_outcomes is untouched
        let task_outcome = app.db.get_task_outcome("issue-85").unwrap();
        assert!(
            task_outcome.is_none(),
            "set_task_tag must not create a task_outcomes row"
        );
    }

    // ── get_drawer: deterministic read-by-id ─────────────────────────────────

    #[test]
    fn get_drawer_returns_full_content_for_existing_id() {
        let app = test_app();
        // A body larger than MAX_SENSITIVE_FIELD_CHARS (4_000): this exercises
        // full-body round-trip and fixes excerpt truncation, one of the two
        // failure modes get_drawer addresses (the other being that semantic
        // search cannot deterministically return a known-id drawer).
        let big = "x".repeat(4_500);
        let added = handle_add_drawer(
            &app,
            &json!({"content": big, "wing": "ironrace-memory", "room": "collab-drafts"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();

        let out = handle_get_drawer(&app, &json!({"id": id})).unwrap();
        assert_eq!(out["found"].as_bool(), Some(true));
        assert_eq!(out["id"].as_str(), Some(id.as_str()));
        assert_eq!(out["wing"].as_str(), Some("ironrace-memory"));
        assert_eq!(out["room"].as_str(), Some("collab-drafts"));
        // Full body round-trips verbatim — not truncated at the excerpt cap.
        assert_eq!(out["content"].as_str(), Some(big.as_str()));
        assert_eq!(out["content_truncated"].as_bool(), Some(false));
        assert_eq!(out["content_redacted"].as_bool(), Some(false));
        // Provenance fields written by add_drawer are present and well-typed.
        assert_eq!(out["added_by"].as_str(), Some("mcp"));
        assert_eq!(out["source_file"].as_str(), Some(""));
        assert!(out.get("filed_at").is_some(), "filed_at must be present");
        assert!(out["filed_at"].is_string(), "filed_at must be a string");
        assert!(out.get("date").is_some(), "date must be present");
        assert!(out["date"].is_string(), "date must be a string");
    }

    #[test]
    fn add_drawer_logical_key_overwrites_current_context() {
        let app = test_app();
        let logical_key = "collab-checkpoint:test-session";
        let first = handle_add_drawer(
            &app,
            &json!({
                "content": "current context v1",
                "wing": "project",
                "room": "current",
                "logical_key": logical_key
            }),
        )
        .unwrap();
        let second = handle_add_drawer(
            &app,
            &json!({
                "content": "current context v2",
                "wing": "project",
                "room": "current",
                "logical_key": logical_key
            }),
        )
        .unwrap();

        let id = first["id"].as_str().unwrap();
        assert_eq!(second["id"].as_str(), Some(id));
        assert_eq!(second["id_strategy"].as_str(), Some("logical_key"));
        assert_eq!(second["logical_key"].as_str(), Some(logical_key));
        let out = handle_get_drawer(&app, &json!({"id": id})).unwrap();
        assert_eq!(out["content"].as_str(), Some("current context v2"));
        assert_eq!(
            out["source_file"].as_str(),
            Some("logical:collab-checkpoint:test-session")
        );
        assert_eq!(app.db.count_drawers(Some("project")).unwrap(), 1);
    }

    #[test]
    fn add_drawer_supersession_retains_history_and_logs_the_linkage() {
        let app = test_app();
        let predecessor = handle_add_drawer(
            &app,
            &json!({"content": "temporal memory v1", "wing": "project", "room": "state"}),
        )
        .unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();

        let successor = handle_add_drawer(
            &app,
            &json!({
                "content": "temporal memory v2",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap();
        let successor_id = successor["id"].as_str().unwrap().to_owned();

        assert_eq!(
            successor["supersedes"].as_str(),
            Some(predecessor_id.as_str())
        );
        assert_eq!(
            app.db.get_drawer(&predecessor_id).unwrap().unwrap().content,
            "temporal memory v1",
            "supersession must retain the predecessor body"
        );

        let old = handle_get_drawer(&app, &json!({"id": predecessor_id})).unwrap();
        let current = handle_get_drawer(&app, &json!({"id": successor_id})).unwrap();
        assert_eq!(old["superseded_by"].as_str(), Some(successor_id.as_str()));
        assert!(current["superseded_by"].is_null());

        let conn = rusqlite::Connection::open(&app.config.db_path).unwrap();
        let params: String = conn
            .query_row(
                "SELECT params FROM wal_log WHERE operation = 'add_drawer' ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let params: Value = serde_json::from_str(&params).unwrap();
        assert_eq!(params["supersedes"].as_str(), Some(predecessor_id.as_str()));
    }

    /// A unit vector along `axis`: a real embedding, so the drawer is indexed
    /// (the test app's noop embedder writes zero vectors, which are not).
    fn unit_vector(axis: usize) -> Vec<f32> {
        let mut vector = vec![0.0f32; ironrace_embed::EMBED_DIM];
        vector[axis] = 1.0;
        vector
    }

    #[test]
    fn replayed_add_drawer_supersession_keeps_one_index_visible_successor() {
        let app = test_app();
        let predecessor_args =
            json!({"content": "index replay predecessor", "wing": "project", "room": "state"});
        let predecessor = handle_add_drawer_with_embedding(
            &app,
            validate_add_drawer_args(&predecessor_args).unwrap(),
            unit_vector(6),
        )
        .unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();
        let replay = json!({
            "content": "index replay successor uniquely searchable",
            "wing": "project",
            "room": "state",
            "supersedes": predecessor_id,
        });

        let add_successor = || {
            handle_add_drawer_with_embedding(
                &app,
                validate_add_drawer_args(&replay).unwrap(),
                unit_vector(7),
            )
            .unwrap()
        };
        let first = add_successor();
        let second = add_successor();
        let successor_id = first["id"].as_str().unwrap();
        assert_eq!(second["id"].as_str(), Some(successor_id));

        let state = app.index_state.read().unwrap();
        assert_eq!(
            state
                .id_map
                .iter()
                .filter(|id| id.as_str() == successor_id)
                .count(),
            1,
            "a replayed upsert must not append a duplicate HNSW id"
        );
        assert_eq!(state.index.len(), state.id_map.len());
        // The predecessor is indexed too, so the search below has to drop it.
        assert!(state.id_map.contains(&predecessor_id));
        drop(state);

        // Unscoped, the vector leg reads the HNSW index; scoped, it scores the
        // scope's rows from SQLite. Either way the successor shows once and
        // the superseded predecessor not at all.
        for scope in [json!({}), json!({"wing": "project", "room": "state"})] {
            let mut args = json!({"query": "uniquely searchable", "limit": 10});
            args.as_object_mut()
                .unwrap()
                .extend(scope.as_object().unwrap().clone());
            let results = handle_search(&app, &args).unwrap();
            let ids: Vec<&str> = results["results"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|result| result["id"].as_str())
                .collect();
            assert_eq!(
                ids.iter().filter(|id| **id == successor_id).count(),
                1,
                "search must expose the replayed successor once: {args} -> {ids:?}"
            );
            assert!(!ids.contains(&predecessor_id.as_str()), "{args} -> {ids:?}");
        }
    }

    #[test]
    fn add_drawer_rejects_invalid_or_invalidly_scoped_supersession() {
        let app = test_app();
        let base = json!({"content": "original", "wing": "project", "room": "state"});
        let predecessor = handle_add_drawer(&app, &base).unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();

        let missing = "0".repeat(32);
        for supersedes in ["not-a-drawer-id", missing.as_str()] {
            let error = handle_add_drawer(
                &app,
                &json!({
                    "content": format!("candidate for {supersedes}"),
                    "wing": "project",
                    "room": "state",
                    "supersedes": supersedes,
                }),
            )
            .unwrap_err();
            assert!(matches!(
                error,
                MemoryError::Validation(_) | MemoryError::NotFound(_)
            ));
        }

        let self_reference = handle_add_drawer(
            &app,
            &json!({
                "content": "original",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap_err();
        assert!(matches!(self_reference, MemoryError::Validation(_)));

        let successor = handle_add_drawer(
            &app,
            &json!({
                "content": "replacement",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap();
        assert_eq!(
            successor["supersedes"].as_str(),
            Some(predecessor_id.as_str())
        );

        let already_superseded = handle_add_drawer(
            &app,
            &json!({
                "content": "conflicting replacement",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap_err();
        assert!(matches!(already_superseded, MemoryError::Validation(_)));

        let cross_scope = handle_add_drawer(
            &app,
            &json!({
                "content": "cross-scope replacement",
                "wing": "other-project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap_err();
        assert!(matches!(cross_scope, MemoryError::Validation(_)));
    }

    #[test]
    fn add_drawer_attaches_only_current_high_similarity_dedup_hints() {
        let app = test_app();
        let vector = {
            let mut vector = vec![0.0; ironrace_embed::EMBED_DIM];
            vector[0] = 1.0;
            vector
        };
        let candidate_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        app.db
            .insert_drawer(
                candidate_id,
                "similar current drawer",
                &vector,
                "project",
                "state",
                "",
                "test",
            )
            .unwrap();

        let args = json!({"content": "new similar drawer", "wing": "project", "room": "state"});
        let added = handle_add_drawer_with_embedding(
            &app,
            validate_add_drawer_args(&args).unwrap(),
            vector.clone(),
        )
        .unwrap();
        assert_eq!(added["dedup_hint"]["id"].as_str(), Some(candidate_id));
        assert!((added["dedup_hint"]["score"].as_f64().unwrap() - 1.0).abs() < f64::EPSILON);

        let lower_than_threshold = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let lower_similarity_vector = {
            let mut vector = vec![0.0; ironrace_embed::EMBED_DIM];
            vector[0] = 0.9;
            vector[1] = 1.0;
            vector
        };
        let cosine = lower_similarity_vector[0]
            / (lower_similarity_vector
                .iter()
                .map(|value| value * value)
                .sum::<f32>())
            .sqrt();
        assert_eq!(lower_similarity_vector.len(), vector.len());
        assert!(cosine < 0.92, "fixture must be below the dedup threshold");
        app.db
            .insert_drawer(
                lower_than_threshold,
                "not similar enough",
                &lower_similarity_vector,
                "project",
                "other-state",
                "",
                "test",
            )
            .unwrap();
        let args = json!({"content": "not close", "wing": "project", "room": "other-state"});
        let no_hint =
            handle_add_drawer_with_embedding(&app, validate_add_drawer_args(&args).unwrap(), {
                let mut vector = vec![0.0; ironrace_embed::EMBED_DIM];
                vector[0] = 1.0;
                vector
            })
            .unwrap();
        assert!(no_hint.get("dedup_hint").is_none());

        let replacement_id = "cccccccccccccccccccccccccccccccc";
        app.db
            .insert_drawer(
                replacement_id,
                "newer drawer",
                &vec![0.0; ironrace_embed::EMBED_DIM],
                "project",
                "retired-state",
                "",
                "test",
            )
            .unwrap();
        let retired_id = "dddddddddddddddddddddddddddddddd";
        app.db
            .insert_drawer(
                retired_id,
                "retired similar drawer",
                &vector,
                "project",
                "retired-state",
                "",
                "test",
            )
            .unwrap();
        app.db
            .with_transaction(|tx| {
                crate::db::schema::Database::mark_drawer_superseded_tx(
                    tx,
                    retired_id,
                    replacement_id,
                    "project",
                    "retired-state",
                )
            })
            .unwrap();
        let args =
            json!({"content": "replacement candidate", "wing": "project", "room": "retired-state"});
        let no_hint = handle_add_drawer_with_embedding(
            &app,
            validate_add_drawer_args(&args).unwrap(),
            vector,
        )
        .unwrap();
        assert!(no_hint.get("dedup_hint").is_none());
    }

    #[test]
    fn get_drawer_resolves_logical_key_without_a_prior_id() {
        let app = test_app();
        let logical_key = "collab-checkpoint:test-session";
        let added = handle_add_drawer(
            &app,
            &json!({
                "content": "current checkpoint",
                "wing": "ironrace-memory",
                "room": "collab-checkpoints",
                "logical_key": logical_key
            }),
        )
        .unwrap();

        let out = handle_get_drawer(
            &app,
            &json!({
                "wing": "ironrace-memory",
                "room": "collab-checkpoints",
                "logical_key": logical_key
            }),
        )
        .unwrap();
        assert_eq!(out["found"].as_bool(), Some(true));
        assert_eq!(out["id"].as_str(), added["id"].as_str());
        assert_eq!(out["content"].as_str(), Some("current checkpoint"));
    }

    #[test]
    fn get_drawer_can_omit_content_for_metadata_only() {
        let app = test_app();
        let body = "metadata-only body";
        let added = handle_add_drawer(
            &app,
            &json!({"content": body, "wing": "test", "room": "refs"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();

        let out = handle_get_drawer(&app, &json!({"id": id, "include_content": false})).unwrap();
        assert_eq!(out["found"].as_bool(), Some(true));
        assert_eq!(out["content_included"].as_bool(), Some(false));
        assert_eq!(out["content_redacted"].as_bool(), Some(false));
        assert_eq!(out["content_chars"].as_u64(), Some(body.len() as u64));
        assert!(out.get("content").is_none(), "body must be omitted");
        assert!(
            out.get("content_truncated").is_none(),
            "truncation flag only applies when content is returned"
        );
    }

    #[test]
    fn get_drawer_respects_max_chars() {
        let app = test_app();
        let body = "abcdef";
        let added = handle_add_drawer(
            &app,
            &json!({"content": body, "wing": "test", "room": "refs"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();

        let out = handle_get_drawer(&app, &json!({"id": id, "max_chars": 3})).unwrap();
        assert_eq!(out["content"].as_str(), Some("abc"));
        assert_eq!(out["content_truncated"].as_bool(), Some(true));
        assert_eq!(out["content_included"].as_bool(), Some(true));
    }

    #[test]
    fn get_drawer_hash_only_returns_hash_without_body() {
        let app = test_app();
        let body = "hash me";
        let added = handle_add_drawer(
            &app,
            &json!({"content": body, "wing": "test", "room": "refs"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();

        let out = handle_get_drawer(&app, &json!({"id": id, "hash_only": true})).unwrap();
        let expected_hash = super::super::shared::sha256_hex(body);
        assert_eq!(out["hash_only"].as_bool(), Some(true));
        assert_eq!(out["content_hash"].as_str(), Some(expected_hash.as_str()));
        assert_eq!(out["content_included"].as_bool(), Some(false));
        assert!(out.get("content").is_none(), "hash-only must omit body");
    }

    #[test]
    fn get_drawer_hash_only_redacts_hash_in_restricted_mode() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mem.sqlite3");
        let model_dir = dir.path().join("model");
        let state_dir = dir.path().join("state");

        let trusted = {
            let config = Config {
                db_path: db_path.clone(),
                model_dir: model_dir.clone(),
                model_dir_explicit: true,
                state_dir: state_dir.clone(),
                mcp_access_mode: McpAccessMode::Trusted,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };
        let added = handle_add_drawer(
            &trusted,
            &json!({"content": "secret hash body", "wing": "secrets", "room": "vault"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();
        drop(trusted);

        let restricted = {
            let config = Config {
                db_path,
                model_dir,
                model_dir_explicit: true,
                state_dir,
                mcp_access_mode: McpAccessMode::Restricted,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };

        let out = handle_get_drawer(&restricted, &json!({"id": id, "hash_only": true})).unwrap();
        assert_eq!(out["hash_only"].as_bool(), Some(true));
        assert_eq!(out["content_hash_redacted"].as_bool(), Some(true));
        assert_eq!(out["content_redacted"].as_bool(), Some(true));
        assert!(out.get("content_hash").is_none());
        assert!(out.get("content").is_none());
    }

    #[test]
    fn get_drawer_reports_not_found_for_unknown_id() {
        let app = test_app();
        // A well-formed (32-char hex) id that was never written.
        let missing = "0".repeat(32);
        let out = handle_get_drawer(&app, &json!({"id": missing})).unwrap();
        assert_eq!(out["found"].as_bool(), Some(false));
        assert_eq!(out["id"].as_str(), Some(missing.as_str()));
        assert!(out.get("content").is_none(), "no content on a miss");
    }

    /// Prompt recall hands out ChromaDB-imported ids verbatim (#376), and the
    /// migration puts no charset or length limit on them, so `get_drawer` must
    /// open any stored id: the usual `drawer_<wing>_<room>_<hex>` shape, and ones
    /// with punctuation, quotes, whitespace, non-ASCII text or over 128 bytes.
    #[test]
    fn get_drawer_opens_any_chromadb_imported_id() {
        let app = test_app();
        let long = format!("chroma/{}", "x".repeat(300));
        let ids = [
            "drawer_python-repos_general_0298432cfbef65c6d7922f02",
            "doc:2024/notes.md#L1?v=2",
            "has \"quotes\" and spaces\nand a newline",
            "ünïcode-ид-🔑",
            "",
            long.as_str(),
        ];
        let zero = vec![0.0f32; ironrace_embed::embedder::EMBED_DIM];
        for (i, id) in ids.iter().enumerate() {
            let body = format!("imported body {i}");
            app.db
                .insert_drawer(id, &body, &zero, "python-repos", "general", "", "mempalace")
                .unwrap();
            let out = handle_get_drawer(&app, &json!({ "id": id }))
                .unwrap_or_else(|e| panic!("get_drawer {id:?} failed: {e}"));
            assert_eq!(out["found"], true, "{id:?}: {out}");
            assert_eq!(out["content"], body, "{id:?}");
        }
    }

    #[test]
    fn get_drawer_reports_an_unknown_id_as_a_miss_and_rejects_bad_arguments() {
        let app = test_app();
        // Any string is a valid id (#376); one that matches no row is a miss.
        let out = handle_get_drawer(&app, &json!({"id": "not-a-hex-id!!"})).unwrap();
        assert_eq!(out["found"], false, "{out}");
        // Missing id is a validation error.
        assert!(handle_get_drawer(&app, &json!({})).is_err());
        assert!(handle_get_drawer(
            &app,
            &json!({"logical_key": "collab-checkpoint:test-session"}),
        )
        .is_err());
        assert!(handle_get_drawer(
            &app,
            &json!({
                "id": "0".repeat(32),
                "wing": "ironrace-memory",
                "logical_key": "collab-checkpoint:test-session"
            }),
        )
        .is_err());
    }

    /// Recall and `search` hand out ChromaDB-imported ids, and `get_drawer` opens
    /// them (#376), so the tool that removes a drawer must take the same ids: an
    /// agent that opens a stale imported drawer has to be able to delete it.
    #[test]
    fn delete_drawer_removes_any_chromadb_imported_id() {
        let app = test_app();
        let long = format!("chroma/{}", "x".repeat(300));
        let ids = [
            "drawer_python-repos_general_0298432cfbef65c6d7922f02",
            "doc:2024/notes.md#L1?v=2",
            "has \"quotes\" and spaces\nand a newline",
            "ünïcode-ид-🔑",
            "",
            long.as_str(),
        ];
        let zero = vec![0.0f32; ironrace_embed::embedder::EMBED_DIM];
        for (i, id) in ids.iter().enumerate() {
            let body = format!("imported body {i}");
            app.db
                .insert_drawer(id, &body, &zero, "python-repos", "general", "", "mempalace")
                .unwrap();
        }
        for id in ids {
            let out = handle_delete_drawer(&app, &json!({ "id": id }))
                .unwrap_or_else(|e| panic!("delete_drawer {id:?} failed: {e}"));
            assert_eq!(out["success"], true, "{id:?}: {out}");
            assert!(out.get("hint").is_none(), "{id:?}: {out}");
            let after = handle_get_drawer(&app, &json!({ "id": id })).unwrap();
            assert_eq!(after["found"], false, "{id:?} must be gone: {after}");
        }
        assert_eq!(app.db.count_drawers(None).unwrap(), 0);
    }

    /// `supersedes` names a drawer by the id `get_drawer` and recall show for it,
    /// so it takes a ChromaDB-imported id too (#376).
    #[test]
    fn add_drawer_supersedes_a_chromadb_imported_id() {
        let app = test_app();
        let imported = "drawer_python-repos_general_0298432cfbef65c6d7922f02";
        let zero = vec![0.0f32; ironrace_embed::embedder::EMBED_DIM];
        app.db
            .insert_drawer(
                imported,
                "imported and now stale",
                &zero,
                "python-repos",
                "general",
                "",
                "mempalace",
            )
            .unwrap();

        let successor = handle_add_drawer(
            &app,
            &json!({
                "content": "the current wording",
                "wing": "python-repos",
                "room": "general",
                "supersedes": imported,
            }),
        )
        .unwrap_or_else(|e| panic!("superseding {imported:?} failed: {e}"));
        assert_eq!(successor["supersedes"].as_str(), Some(imported));

        let retired = handle_get_drawer(&app, &json!({ "id": imported })).unwrap();
        assert_eq!(retired["found"], true, "{retired}");
        assert_eq!(
            retired["superseded_by"].as_str(),
            successor["id"].as_str(),
            "{retired}"
        );

        // A non-string is still refused, and the message no longer claims hex.
        let error = handle_add_drawer(
            &app,
            &json!({
                "content": "other wording",
                "wing": "python-repos",
                "room": "general",
                "supersedes": 7,
            }),
        )
        .unwrap_err();
        assert!(
            matches!(&error, MemoryError::Validation(m) if !m.contains("hex")),
            "{error}"
        );
    }

    /// With no shape rule left on `id`, a shortened or padded id is an ordinary
    /// miss, the same answer as a drawer that does not exist. The session-start
    /// line prints only the first 8 characters of the last diary id, so the miss
    /// has to say that ids match exactly or the agent concludes the entry is gone.
    #[test]
    fn a_miss_on_an_id_of_no_native_shape_says_ids_match_exactly() {
        let app = test_app();
        let added = handle_add_drawer(
            &app,
            &json!({"content": "opened by its full id only", "wing": "project"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_owned();

        // A 16-character or uppercase spelling is no id ironmem ever wrote
        // either, so it is explained the same way.
        let not_the_id = [
            id[..8].to_string(),
            format!("{id}\n"),
            format!(" {id}"),
            id[..16].to_string(),
            id.to_uppercase(),
        ];
        for not_the_id in not_the_id {
            let got = handle_get_drawer(&app, &json!({ "id": not_the_id })).unwrap();
            assert_eq!(got["found"], false, "{got}");
            let hint = got["hint"]
                .as_str()
                .unwrap_or_else(|| panic!("get_drawer {not_the_id:?} needs a hint: {got}"));
            assert!(hint.contains("exactly"), "{hint}");

            let deleted = handle_delete_drawer(&app, &json!({ "id": not_the_id })).unwrap();
            assert_eq!(deleted["success"], false, "{deleted}");
            assert_eq!(deleted["hint"].as_str(), Some(hint), "{deleted}");
        }
        // Nothing above removed the drawer.
        let got = handle_get_drawer(&app, &json!({ "id": id })).unwrap();
        assert_eq!(got["found"], true, "{got}");
        assert!(got.get("hint").is_none(), "{got}");

        // A well-formed id that matches no row is a plain miss: nothing to explain.
        let missing = "0".repeat(32);
        let got = handle_get_drawer(&app, &json!({ "id": missing })).unwrap();
        assert!(got.get("hint").is_none(), "{got}");
        let deleted = handle_delete_drawer(&app, &json!({ "id": missing })).unwrap();
        assert_eq!(deleted["success"], false, "{deleted}");
        assert!(deleted.get("hint").is_none(), "{deleted}");
    }

    /// `supersedes` takes any id string too (#376), so a shortened, padded or
    /// re-cased predecessor id is a miss, not a shape error. Here a miss is an
    /// error, since nothing can be filed as the successor of a drawer that is not
    /// there, and the error carries the hint `get_drawer` gives for the same id.
    #[test]
    fn a_supersedes_miss_on_an_id_of_no_native_shape_says_ids_match_exactly() {
        let app = test_app();
        let added = handle_add_drawer(
            &app,
            &json!({"content": "original", "wing": "project", "room": "state"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_owned();

        let not_the_id = [
            id[..8].to_string(),
            format!("{id}\n"),
            "drawer_project_state_0298432cfbef65c6d7922f02".to_string(),
            id[..16].to_string(),
            id.to_uppercase(),
        ];
        for (i, not_the_id) in not_the_id.iter().enumerate() {
            let error = handle_add_drawer(
                &app,
                &json!({
                    "content": format!("replacement {i}"),
                    "wing": "project",
                    "room": "state",
                    "supersedes": not_the_id,
                }),
            )
            .unwrap_err();
            let MemoryError::NotFound(message) = &error else {
                panic!("supersedes {not_the_id:?} must be a not-found error: {error}");
            };
            assert!(
                message.starts_with("predecessor drawer not found"),
                "{message}"
            );
            assert!(
                message.contains("exactly"),
                "supersedes {not_the_id:?} must say ids match exactly: {message}"
            );
            let got = handle_get_drawer(&app, &json!({ "id": not_the_id })).unwrap();
            let hint = got["hint"]
                .as_str()
                .unwrap_or_else(|| panic!("get_drawer {not_the_id:?} needs a hint: {got}"));
            assert!(
                message.ends_with(hint),
                "supersedes and get_drawer must give {not_the_id:?} one hint: {message}"
            );
        }
        // Each refused successor went with its transaction, and the drawer whose
        // id was misspelled is still current.
        assert_eq!(app.db.count_drawers(None).unwrap(), 1);
        let got = handle_get_drawer(&app, &json!({ "id": id })).unwrap();
        assert_eq!(got["found"], true, "{got}");
        assert!(got["superseded_by"].is_null(), "{got}");

        // A well-formed id that names no drawer is a plain miss: nothing to explain.
        let error = handle_add_drawer(
            &app,
            &json!({
                "content": "replacement for nothing",
                "wing": "project",
                "room": "state",
                "supersedes": "0".repeat(32),
            }),
        )
        .unwrap_err();
        assert!(
            matches!(&error, MemoryError::NotFound(m) if m == "predecessor drawer not found"),
            "{error}"
        );
    }

    #[test]
    fn get_drawer_returns_content_in_read_only_mode() {
        // ReadOnly does not redact sensitive content — confirm the full body is
        // returned unredacted. Write via a Trusted app (ReadOnly may block writes),
        // then read back via a ReadOnly app against the same database.
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mem.sqlite3");
        let model_dir = dir.path().join("model");
        let state_dir = dir.path().join("state");

        let trusted = {
            let config = Config {
                db_path: db_path.clone(),
                model_dir: model_dir.clone(),
                model_dir_explicit: true,
                state_dir: state_dir.clone(),
                mcp_access_mode: McpAccessMode::Trusted,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };
        let body = "read-only mode content body";
        let added = handle_add_drawer(
            &trusted,
            &json!({"content": body, "wing": "test", "room": "general"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();
        drop(trusted);

        let readonly = {
            let config = Config {
                db_path,
                model_dir,
                model_dir_explicit: true,
                state_dir,
                mcp_access_mode: McpAccessMode::ReadOnly,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };
        std::mem::forget(dir);

        let out = handle_get_drawer(&readonly, &json!({"id": id})).unwrap();
        assert_eq!(out["found"].as_bool(), Some(true));
        assert_eq!(out["content_redacted"].as_bool(), Some(false));
        assert_eq!(out["content"].as_str(), Some(body));
    }

    #[test]
    fn get_drawer_redacts_content_in_restricted_mode() {
        // Write in a trusted app, then read the same DB via a restricted app to
        // confirm by-id fetch honors access-mode redaction like search does.
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("mem.sqlite3");
        let model_dir = dir.path().join("model");
        let state_dir = dir.path().join("state");

        let trusted = {
            let config = Config {
                db_path: db_path.clone(),
                model_dir: model_dir.clone(),
                model_dir_explicit: true,
                state_dir: state_dir.clone(),
                mcp_access_mode: McpAccessMode::Trusted,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };
        let added = handle_add_drawer(
            &trusted,
            &json!({"content": "secret body", "wing": "secrets", "room": "vault"}),
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_string();
        drop(trusted);

        let restricted = {
            let config = Config {
                db_path,
                model_dir,
                model_dir_explicit: true,
                state_dir,
                mcp_access_mode: McpAccessMode::Restricted,
                embed_mode: EmbedMode::Noop,
            };
            #[allow(clippy::arc_with_non_send_sync)]
            Arc::new(App::new(config).unwrap())
        };
        let out = handle_get_drawer(&restricted, &json!({"id": id})).unwrap();
        assert_eq!(out["found"].as_bool(), Some(true));
        assert_eq!(out["content_redacted"].as_bool(), Some(true));
        assert!(
            out["content"].is_null(),
            "restricted mode must not leak the body"
        );
        // Parity: sensitive metadata is also withheld when the body is redacted.
        assert!(
            out["source_file"].is_null(),
            "restricted mode must not leak source_file"
        );
        assert!(
            out["added_by"].is_null(),
            "restricted mode must not leak added_by"
        );
    }

    #[test]
    fn search_default_returns_excerpt_without_content() {
        let app = test_app();
        handle_add_drawer(
            &app,
            &json!({
                "content": "A searchable memory about needle matching.",
                "wing": "test",
                "room": "search"
            }),
        )
        .unwrap();

        let out = handle_search(&app, &json!({"query": "needle", "limit": 1})).unwrap();
        let hit = out["results"]
            .as_array()
            .and_then(|results| results.first())
            .expect("search should return the inserted drawer");

        assert_eq!(out["content_mode"].as_str(), Some("excerpt"));
        assert!(
            hit["id"].as_str().is_some_and(|id| !id.is_empty()),
            "default search hit must include an id"
        );
        assert!(
            hit["excerpt"]
                .as_str()
                .is_some_and(|excerpt| !excerpt.is_empty()),
            "default search hit must include a non-empty excerpt"
        );
        assert!(hit.get("content").is_none());
        assert!(hit.get("content_truncated").is_none());
    }

    #[test]
    fn search_full_returns_bounded_content_without_excerpt() {
        let app = test_app();
        let body = format!("needle {}", "x".repeat(4_500));
        handle_add_drawer(
            &app,
            &json!({
                "content": body,
                "wing": "test",
                "room": "search"
            }),
        )
        .unwrap();

        let out = handle_search(&app, &json!({"query": "needle", "full": true})).unwrap();
        let hit = out["results"]
            .as_array()
            .and_then(|results| results.first())
            .expect("full search should return the inserted drawer");

        assert_eq!(out["content_mode"].as_str(), Some("full"));
        assert_eq!(hit["content_truncated"].as_bool(), Some(true));
        assert!(hit["content"].as_str().is_some());
        assert!(hit.get("excerpt").is_none());
    }

    #[test]
    fn search_rejects_non_boolean_full() {
        let app = test_app();

        let error = handle_search(&app, &json!({"query": "memory", "full": "true"})).unwrap_err();
        assert!(matches!(
            error,
            MemoryError::Validation(message) if message == "full must be a boolean"
        ));
    }

    #[test]
    fn search_rejects_non_boolean_full_before_readiness_handling() {
        let mut app = test_app();
        let args = json!({"query": "memory", "full": "true"});

        if let Some(app) = Arc::get_mut(&mut app) {
            app.memory_ready = Arc::new(ReadinessGate::new_pending());
        } else {
            panic!("test app unexpectedly shared");
        }
        let pending_error = handle_search(&app, &args).unwrap_err();
        assert!(matches!(
            pending_error,
            MemoryError::Validation(message) if message == "full must be a boolean"
        ));

        let failed_gate = ReadinessGate::new_pending();
        failed_gate.resolve_failed("startup failed".to_string());
        if let Some(app) = Arc::get_mut(&mut app) {
            app.memory_ready = Arc::new(failed_gate);
        } else {
            panic!("test app unexpectedly shared");
        }
        let failed_error = handle_search(&app, &args).unwrap_err();
        assert!(matches!(
            failed_error,
            MemoryError::Validation(message) if message == "full must be a boolean"
        ));
    }

    /// The whole point of retaining history is that the current value stays
    /// reachable. Re-filing a superseded fact must not report success for a
    /// write that no default search can return.
    #[test]
    fn re_adding_superseded_content_makes_it_searchable_again() {
        let app = test_app();
        let original = json!({
            "content": "deploy target is staging",
            "wing": "project",
            "room": "state",
        });
        let predecessor = handle_add_drawer(&app, &original).unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();
        handle_add_drawer(
            &app,
            &json!({
                "content": "deploy target is production",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap();

        // The team reverts: the identical original fact is filed again.
        let readded = handle_add_drawer(&app, &original).unwrap();
        assert_eq!(readded["id"].as_str(), Some(predecessor_id.as_str()));

        let fetched = handle_get_drawer(&app, &json!({"id": predecessor_id})).unwrap();
        assert!(
            fetched["superseded_by"].is_null(),
            "a re-filed drawer must be current again"
        );

        let results = handle_search(
            &app,
            &json!({
                "query": "deploy target is staging",
                "wing": "project",
                "room": "state",
                "limit": 10,
            }),
        )
        .unwrap();
        assert!(
            results["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"].as_str() == Some(predecessor_id.as_str())),
            "the resurrected drawer must be retrievable by default search"
        );
    }

    /// `include_superseded: true` is unusable if the caller cannot tell which
    /// rows are history — a predecessor often outscores its own successor.
    #[test]
    fn history_search_results_label_superseded_rows() {
        let app = test_app();
        let predecessor = handle_add_drawer(
            &app,
            &json!({"content": "labelled record one", "wing": "project", "room": "state"}),
        )
        .unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();
        let successor = handle_add_drawer(
            &app,
            &json!({
                "content": "labelled record two",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap();
        let successor_id = successor["id"].as_str().unwrap().to_owned();

        let results = handle_search(
            &app,
            &json!({
                "query": "labelled record",
                "wing": "project",
                "room": "state",
                "limit": 10,
                "include_superseded": true,
            }),
        )
        .unwrap();
        let rows = results["results"].as_array().unwrap();

        let old = rows
            .iter()
            .find(|r| r["id"].as_str() == Some(predecessor_id.as_str()))
            .expect("history row present");
        assert_eq!(old["superseded_by"].as_str(), Some(successor_id.as_str()));

        let current = rows
            .iter()
            .find(|r| r["id"].as_str() == Some(successor_id.as_str()))
            .expect("current row present");
        assert!(
            current.get("superseded_by").is_none(),
            "current rows must stay unlabelled so the field is not paid for on every response"
        );
    }

    /// Synthetic enrichment siblings are protocol-internal but addressable by
    /// id; superseding one would strip its parent's enrichment.
    #[test]
    fn add_drawer_refuses_to_supersede_a_synthetic_sibling() {
        let app = test_app();
        let parent = handle_add_drawer(
            &app,
            &json!({"content": "parent body", "wing": "project", "room": "state"}),
        )
        .unwrap();
        let parent_id = parent["id"].as_str().unwrap().to_owned();

        let synthetic_id = "a".repeat(32);
        app.db
            .insert_drawer(
                &synthetic_id,
                "User has mentioned: parent body",
                &vec![0.0; ironrace_embed::EMBED_DIM],
                "project",
                "state",
                &format!("{}{parent_id}", crate::db::drawers::PREF_SENTINEL),
                "mcp",
            )
            .unwrap();

        let rejected = handle_add_drawer(
            &app,
            &json!({
                "content": "replacement for a synth",
                "wing": "project",
                "room": "state",
                "supersedes": synthetic_id,
            }),
        )
        .unwrap_err();
        assert!(matches!(rejected, MemoryError::Validation(_)));
        assert!(rejected.to_string().contains("synthetic"));
        assert!(app
            .db
            .get_drawer(&synthetic_id)
            .unwrap()
            .unwrap()
            .superseded_by
            .is_none());
    }

    #[test]
    fn search_rejects_non_boolean_include_superseded_before_readiness_handling() {
        let mut app = test_app();
        let args = json!({"query": "memory", "include_superseded": "true"});

        if let Some(app) = Arc::get_mut(&mut app) {
            app.memory_ready = Arc::new(ReadinessGate::new_pending());
        } else {
            panic!("test app unexpectedly shared");
        }
        let pending_error = handle_search(&app, &args).unwrap_err();
        assert!(matches!(
            pending_error,
            MemoryError::Validation(message) if message == "include_superseded must be a boolean"
        ));

        let failed_gate = ReadinessGate::new_pending();
        failed_gate.resolve_failed("startup failed".to_string());
        if let Some(app) = Arc::get_mut(&mut app) {
            app.memory_ready = Arc::new(failed_gate);
        } else {
            panic!("test app unexpectedly shared");
        }
        let failed_error = handle_search(&app, &args).unwrap_err();
        assert!(matches!(
            failed_error,
            MemoryError::Validation(message) if message == "include_superseded must be a boolean"
        ));
    }

    #[test]
    fn search_omits_superseded_drawers_unless_history_is_requested() {
        let app = test_app();
        let predecessor = handle_add_drawer(
            &app,
            &json!({
                "content": "temporal search record version one",
                "wing": "project",
                "room": "state",
            }),
        )
        .unwrap();
        let predecessor_id = predecessor["id"].as_str().unwrap().to_owned();
        let successor = handle_add_drawer(
            &app,
            &json!({
                "content": "temporal search record version two",
                "wing": "project",
                "room": "state",
                "supersedes": predecessor_id,
            }),
        )
        .unwrap();
        let successor_id = successor["id"].as_str().unwrap();

        let default_results = handle_search(
            &app,
            &json!({
                "query": "temporal search record",
                "wing": "project",
                "room": "state",
                "limit": 10,
            }),
        )
        .unwrap();
        let default_ids: Vec<&str> = default_results["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|result| result["id"].as_str())
            .collect();
        assert_eq!(default_ids, vec![successor_id]);

        let history_results = handle_search(
            &app,
            &json!({
                "query": "temporal search record",
                "wing": "project",
                "room": "state",
                "limit": 10,
                "include_superseded": true,
            }),
        )
        .unwrap();
        let history_ids: Vec<&str> = history_results["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|result| result["id"].as_str())
            .collect();
        assert_eq!(history_ids.len(), 2);
        assert!(history_ids.contains(&predecessor_id.as_str()));
        assert!(history_ids.contains(&successor_id));
    }

    // ── G.6: status rejects invalid task_tag and leaves tag unset ────────────

    #[test]
    fn status_rejects_invalid_task_tag_and_leaves_tag_unset() {
        let app = test_app();

        // "../etc" contains ".." which is rejected by sanitize_name.
        let err = handle_status(&app, &json!({"set_task_tag": "../etc"})).unwrap_err();
        assert!(
            !err.to_string().is_empty(),
            "should have returned a validation error"
        );
        assert!(
            app.explicit_task_tag_snapshot().is_none(),
            "task tag must remain unset after a rejected set_task_tag"
        );
    }
}
