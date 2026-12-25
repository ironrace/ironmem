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
