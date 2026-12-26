use std::path::PathBuf;
use std::process::Command;

use ironmem::config::{Config, EmbedMode, McpAccessMode};
use ironmem::mcp::app::App;

#[test]
fn external_writer() {
    let Ok(path) = std::env::var("IRONMEM_INDEX_TEST_DB") else {
        return;
    };
    let conn = rusqlite::Connection::open(path).unwrap();
    match std::env::var("IRONMEM_INDEX_TEST_ACTION").unwrap().as_str() {
        "insert" => {
            let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
            vector[0] = 1.0;
            let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
            conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('external', 'external', ?1, 'test')", [&bytes]).unwrap();
        }
        "move" => {
            conn.execute(
                "UPDATE drawers SET room = 'moved' WHERE id = 'external'",
                [],
            )
            .unwrap();
        }
        "delete" => {
            conn.execute("DELETE FROM drawers WHERE id='external'", [])
                .unwrap();
        }
        _ => panic!("unexpected action"),
    }
}

#[test]
fn index_observes_external_insert_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let app = App::new(Config {
        db_path: path.clone(),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    app.ensure_index_fresh().unwrap();
    let run = |action: &str| {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "external_writer", "--nocapture"])
            .env("IRONMEM_INDEX_TEST_DB", &path)
            .env("IRONMEM_INDEX_TEST_ACTION", action)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let mut query = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    query[0] = 1.0;
    run("insert");
    app.ensure_index_fresh().unwrap();
    {
        let state = app.index_state.read().unwrap();
        let hits = state.index.search(&query, 1);
        assert_eq!(hits.len(), 1, "external insert must be searchable");
        assert_eq!(state.id_map[hits[0].0], "external");
    }
    // A graph cached before a peer changes room metadata must also refresh.
    ironmem::search::graph::traverse(&app, "general", 1).unwrap();
    run("move");
    let graph = app.graph_cache.read().unwrap().clone();
    assert!(graph.unwrap().room_wings.contains_key("general"));
    ironmem::search::graph::traverse(&app, "moved", 1).unwrap();
    assert!(
        app.graph_cache
            .read()
            .unwrap()
            .as_ref()
            .unwrap()
            .room_wings
            .contains_key("moved"),
        "external metadata changes must invalidate the graph"
    );

    // Metadata and unrelated writes must not rebuild the live index.
    let before = app.index_state.read().unwrap().id_map.as_ptr();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE drawers SET content = 'changed' WHERE id = 'external'",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO wal_log (operation, params, result) VALUES ('test', '', '')",
        [],
    )
    .unwrap();
    app.ensure_index_fresh().unwrap();
    assert_eq!(
        before,
        app.index_state.read().unwrap().id_map.as_ptr(),
        "unrelated writes must not rebuild the index"
    );
    drop(conn);
    run("delete");
    app.ensure_index_fresh().unwrap();
    let state = app.index_state.read().unwrap();
    assert!(
        state.index.search(&query, 1).is_empty(),
        "external deletion must remove vector"
    );
}

#[test]
fn local_insert_keeps_incrementally_updated_index() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(Config {
        db_path: dir.path().join("db.sqlite"),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    app.db.with_connection(|conn| {
        conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('local', 'local', ?1, 'test')", [&bytes])?;
        Ok(())
    }).unwrap();
    app.insert_into_index("local", &vector).unwrap();
    let before = app.index_state.read().unwrap().id_map.as_ptr();
    app.ensure_index_fresh().unwrap();
    let state = app.index_state.read().unwrap();
    assert_eq!(
        before,
        state.id_map.as_ptr(),
        "local incremental insertion must not trigger a rebuild"
    );
    assert_eq!(state.id_map[state.index.search(&vector, 1)[0].0], "local");
}

#[test]
fn vector_generation_tracks_committed_changes_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = ironmem::db::schema::Database::open(&path).unwrap();
    db.migrate().unwrap();
    assert_eq!(db.schema_version().unwrap(), 24);
    db.migrate().unwrap();
    assert_eq!(db.vector_generation().unwrap(), 0);
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("BEGIN; INSERT INTO drawers (id, content, embedding, wing) VALUES ('x', 'x', x'01', 'w'); ROLLBACK;").unwrap();
    assert_eq!(db.vector_generation().unwrap(), 0);
    conn.execute(
        "INSERT INTO drawers (id, content, embedding, wing) VALUES ('x', 'x', x'01', 'w')",
        [],
    )
    .unwrap();
    assert_eq!(db.vector_generation().unwrap(), 1);
    conn.execute(
        "UPDATE drawers SET content = 'changed', embedding = x'01' WHERE id = 'x'",
        [],
    )
    .unwrap();
    assert_eq!(db.vector_generation().unwrap(), 1);
    conn.execute("UPDATE drawers SET embedding = x'02' WHERE id = 'x'", [])
        .unwrap();
    assert_eq!(db.vector_generation().unwrap(), 2);
    conn.execute("DELETE FROM drawers WHERE id = 'x'", [])
        .unwrap();
    assert_eq!(db.vector_generation().unwrap(), 3);
}

#[test]
fn local_insert_cannot_acknowledge_an_external_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let app = App::new(Config {
        db_path: path.clone(),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "external_writer"])
        .env("IRONMEM_INDEX_TEST_DB", &path)
        .env("IRONMEM_INDEX_TEST_ACTION", "insert")
        .output()
        .unwrap();
    assert!(output.status.success());
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    app.db.with_connection(|conn| {
        conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('local', 'local', ?1, 'test')", [&bytes])?;
        Ok(())
    }).unwrap();
    app.insert_into_index("local", &vector).unwrap();
    app.ensure_index_fresh().unwrap();
    let state = app.index_state.read().unwrap();
    assert!(state.id_map.contains(&"external".to_string()));
    assert!(state.id_map.contains(&"local".to_string()));
}

#[test]
fn zero_vectors_do_not_invalidate_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let app = App::new(Config {
        db_path: path.clone(),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA trusted_schema=OFF").unwrap();
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let blob: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    conn.execute(
        "INSERT INTO drawers (id, content, embedding, wing) VALUES ('real', 'real', ?1, 'w')",
        [&blob],
    )
    .unwrap();
    app.ensure_index_fresh().unwrap();
    let pointer = app.index_state.read().unwrap().id_map.as_ptr();
    let generation = app.db.vector_generation().unwrap();
    conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('zero', 'zero', zeroblob(?1), 'w')", [blob.len() as i64]).unwrap();
    assert_eq!(
        app.db.vector_generation().unwrap(),
        generation,
        "zero insertion must not change index generation"
    );
    app.ensure_index_fresh().unwrap();
    assert_eq!(pointer, app.index_state.read().unwrap().id_map.as_ptr());
    conn.execute("DELETE FROM drawers WHERE id='zero'", [])
        .unwrap();
    assert_eq!(
        app.db.vector_generation().unwrap(),
        generation,
        "zero deletion must not change index generation"
    );
    app.ensure_index_fresh().unwrap();
    assert_eq!(pointer, app.index_state.read().unwrap().id_map.as_ptr());
    conn.execute(
        "UPDATE drawers SET embedding=zeroblob(?1) WHERE id='real'",
        [blob.len() as i64],
    )
    .unwrap();
    app.ensure_index_fresh().unwrap();
    assert!(app.index_state.read().unwrap().index.is_empty());
    conn.execute("UPDATE drawers SET embedding=?1 WHERE id='real'", [&blob])
        .unwrap();
    app.ensure_index_fresh().unwrap();
    assert_eq!(app.index_state.read().unwrap().index.len(), 1);
}

#[test]
fn peer_metadata_does_not_force_rebuild_after_local_insert() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let app = App::new(Config {
        db_path: path.clone(),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        "INSERT INTO wal_log (operation, params, result) VALUES ('test', '', '')",
        [],
    )
    .unwrap();
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    app.db.with_connection(|conn| { conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('local', 'local', ?1, 'w')", [&bytes])?; Ok(()) }).unwrap();
    app.insert_into_index("local", &vector).unwrap();
    let before = app.index_state.read().unwrap().id_map.as_ptr();
    app.ensure_index_fresh().unwrap();
    assert_eq!(
        before,
        app.index_state.read().unwrap().id_map.as_ptr(),
        "peer metadata must not force a rebuild"
    );
}

#[test]
fn migration_and_vector_triggers_work_with_untrusted_schema() {
    let dir = tempfile::tempdir().unwrap();
    let db = ironmem::db::schema::Database::open(&dir.path().join("db.sqlite")).unwrap();
    db.with_connection(|conn| {
        conn.execute_batch("PRAGMA trusted_schema=OFF")?;
        Ok(())
    })
    .unwrap();
    db.migrate().unwrap();
    db.with_connection(|conn| {
        conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('z', 'z', zeroblob(3072), 'w')", [])?;
        conn.execute("UPDATE drawers SET embedding=x'01' WHERE id='z'", [])?;
        conn.execute("DELETE FROM drawers WHERE id='z'", [])?;
        Ok(())
    }).unwrap();
    assert_eq!(db.vector_generation().unwrap(), 2);
}

#[test]
fn zero_local_insert_does_not_acknowledge_a_peer_vector() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let app = App::new(Config {
        db_path: path.clone(),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "external_writer"])
        .env("IRONMEM_INDEX_TEST_DB", &path)
        .env("IRONMEM_INDEX_TEST_ACTION", "insert")
        .output()
        .unwrap();
    assert!(output.status.success());
    let zero = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    let bytes: Vec<u8> = zero.iter().flat_map(|v| v.to_le_bytes()).collect();
    app.db.with_connection(|conn| { conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('local-zero', 'zero', ?1, 'w')", [&bytes])?; Ok(()) }).unwrap();
    app.insert_into_index("local-zero", &zero).unwrap();
    app.ensure_index_fresh().unwrap();
    assert!(app
        .index_state
        .read()
        .unwrap()
        .id_map
        .contains(&"external".to_string()));
}

#[test]
fn replacement_of_indexed_rows_by_zero_vectors_refreshes_index() {
    let mut stale = Vec::new();
    for operation in ["replace_id", "replace_rowid", "update_id", "update_rowid"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let app = App::new(Config {
            db_path: path.clone(),
            model_dir: PathBuf::from("/nonexistent"),
            model_dir_explicit: true,
            state_dir: dir.path().join("state"),
            mcp_access_mode: McpAccessMode::Trusted,
            embed_mode: EmbedMode::Noop,
        })
        .unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA recursive_triggers=OFF; PRAGMA trusted_schema=OFF;")
            .unwrap();
        let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
        vector[0] = 1.0;
        let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
        conn.execute("INSERT INTO drawers (rowid, id, content, embedding, wing) VALUES (10, 'real', 'real', ?1, 'w')", [&bytes]).unwrap();
        if operation.starts_with("update") {
            conn.execute("INSERT INTO drawers (rowid, id, content, embedding, wing) VALUES (20, 'zero', 'zero', zeroblob(?1), 'w')", [bytes.len() as i64]).unwrap();
        }
        app.ensure_index_fresh().unwrap();
        assert_eq!(app.index_state.read().unwrap().id_map, ["real"]);
        let generation = app.db.vector_generation().unwrap();
        match operation {
            "replace_id" => conn.execute("INSERT OR REPLACE INTO drawers (id, content, embedding, wing) VALUES ('real', 'zero', zeroblob(?1), 'w')", [bytes.len() as i64]).unwrap(),
            "replace_rowid" => conn.execute("INSERT OR REPLACE INTO drawers (rowid, id, content, embedding, wing) VALUES (10, 'zero', 'zero', zeroblob(?1), 'w')", [bytes.len() as i64]).unwrap(),
            "update_id" => conn.execute("UPDATE OR REPLACE drawers SET id = 'real' WHERE id = 'zero'", []).unwrap(),
            "update_rowid" => conn.execute("UPDATE OR REPLACE drawers SET rowid = 10 WHERE id = 'zero'", []).unwrap(),
            _ => unreachable!(),
        };
        let changed = app.db.vector_generation().unwrap() > generation;
        app.ensure_index_fresh().unwrap();
        if !changed || !app.index_state.read().unwrap().index.is_empty() {
            stale.push(operation);
        }
    }
    assert!(
        stale.is_empty(),
        "replacement left an indexed vector stale: {stale:?}"
    );
}

#[test]
fn local_replacement_cannot_acknowledge_displaced_indexed_vector() {
    for operation in ["insert", "update", "rename"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        let app = App::new(Config {
            db_path: path,
            model_dir: PathBuf::from("/nonexistent"),
            model_dir_explicit: true,
            state_dir: dir.path().join("state"),
            mcp_access_mode: McpAccessMode::Trusted,
            embed_mode: EmbedMode::Noop,
        })
        .unwrap();
        let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
        vector[0] = 1.0;
        let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
        app.db.with_connection(|conn| {
            conn.execute_batch("PRAGMA recursive_triggers=OFF; PRAGMA trusted_schema=OFF;")?;
            conn.execute("INSERT INTO drawers (rowid, id, content, embedding, wing) VALUES (10, 'old', 'old', ?1, 'w')", [&bytes])?;
            if operation == "update" {
                conn.execute("INSERT INTO drawers (rowid, id, content, embedding, wing) VALUES (20, 'new', 'new', zeroblob(?1), 'w')", [bytes.len() as i64])?;
            }
            Ok(())
        }).unwrap();
        app.ensure_index_fresh().unwrap();
        app.db.with_connection(|conn| {
            if operation == "insert" {
                conn.execute("INSERT OR REPLACE INTO drawers (rowid, id, content, embedding, wing) VALUES (10, 'new', 'new', ?1, 'w')", [&bytes])?;
            } else if operation == "update" {
                conn.execute("UPDATE OR REPLACE drawers SET rowid=10, embedding=?1 WHERE id='new'", [&bytes])?;
            } else {
                conn.execute("UPDATE drawers SET id='new' WHERE id='old'", [])?;
            }
            Ok(())
        }).unwrap();
        app.insert_into_index("new", &vector).unwrap();
        app.ensure_index_fresh().unwrap();
        assert_eq!(
            app.index_state.read().unwrap().id_map,
            ["new"],
            "{operation} lost displacement"
        );
    }
}

#[test]
fn zero_row_identity_changes_are_invalidated() {
    let dir = tempfile::tempdir().unwrap();
    let db = ironmem::db::schema::Database::open(&dir.path().join("db.sqlite")).unwrap();
    db.migrate().unwrap();
    db.with_connection(|conn| {
        conn.execute("INSERT INTO drawers (id, content, embedding, wing) VALUES ('zero', 'zero', zeroblob(3072), 'w')", [])?;
        Ok(())
    }).unwrap();
    let before = db.vector_generation().unwrap();
    db.with_connection(|conn| {
        conn.execute("UPDATE drawers SET id='renamed' WHERE id='zero'", [])?;
        Ok(())
    })
    .unwrap();
    assert!(db.vector_generation().unwrap() > before);
}

#[test]
fn paired_local_inserts_do_not_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(Config {
        db_path: dir.path().join("db"),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    let checkpoint = app
        .index_pair_checkpoint(["parent", "synth"])
        .unwrap()
        .unwrap();
    app.db
        .with_transaction(|tx| {
            for id in ["parent", "synth"] {
                tx.execute(
                    "INSERT INTO drawers (id, content, embedding, wing) VALUES (?1, ?1, ?2, 'w')",
                    rusqlite::params![id, bytes],
                )?;
            }
            Ok(())
        })
        .unwrap();
    app.insert_into_index("parent", &vector).unwrap();
    app.insert_into_index("synth", &vector).unwrap();
    app.acknowledge_index_pair(checkpoint, ["parent", "synth"])
        .unwrap();
    let before = app.index_state.read().unwrap().id_map.as_ptr();
    app.ensure_index_fresh().unwrap();
    assert_eq!(
        before,
        app.index_state.read().unwrap().id_map.as_ptr(),
        "paired insert must not rebuild"
    );
}

#[test]
fn paired_inserts_do_not_hide_peer_write() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(Config {
        db_path: dir.path().join("db"),
        model_dir: PathBuf::from("/nonexistent"),
        model_dir_explicit: true,
        state_dir: dir.path().join("state"),
        mcp_access_mode: McpAccessMode::Trusted,
        embed_mode: EmbedMode::Noop,
    })
    .unwrap();
    let mut vector = vec![0f32; ironrace_embed::embedder::EMBED_DIM];
    vector[0] = 1.0;
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    let checkpoint = app
        .index_pair_checkpoint(["parent", "synth"])
        .unwrap()
        .unwrap();
    app.db
        .with_transaction(|tx| {
            for id in ["parent", "synth"] {
                tx.execute(
                    "INSERT INTO drawers (id, content, embedding, wing) VALUES (?1, ?1, ?2, 'w')",
                    rusqlite::params![id, bytes],
                )?;
            }
            Ok(())
        })
        .unwrap();
    app.insert_into_index("parent", &vector).unwrap();
    app.insert_into_index("synth", &vector).unwrap();
    let peer = rusqlite::Connection::open(&app.config.db_path).unwrap();
    peer.execute(
        "INSERT INTO drawers (id, content, embedding, wing) VALUES ('peer', 'peer', ?1, 'w')",
        [&bytes],
    )
    .unwrap();
    app.acknowledge_index_pair(checkpoint, ["parent", "synth"])
        .unwrap();
    app.ensure_index_fresh().unwrap();
    let state = app.index_state.read().unwrap();
    assert!(state.id_map.iter().any(|id| id == "peer"));
}
