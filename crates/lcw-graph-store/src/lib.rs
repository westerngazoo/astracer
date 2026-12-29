//! # lcw-graph-store
//!
//! Persists a [`GraphSnapshot`] in an embedded **SQLite** database (`graph.sqlite`)
//! beside the fragment cache. Analysis still runs entirely in RAM; this store is
//! for durable inspection, tooling, and future incremental loads.

use std::path::Path;

use lcw_core::{EdgeExport, EdgeKind, GraphSnapshot, Node, NodeKind, ReExport, SourceSpan};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// On-disk file name inside the per-repo cache directory.
pub const DB_FILENAME: &str = "graph.sqlite";

/// Bump when table layout or serialization changes. Stores of another
/// version are refused on read (the engine re-analyzes) and rebuilt on write.
pub const STORE_VERSION: u32 = 5;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("unsupported store version {found} (expected {STORE_VERSION})")]
    VersionMismatch { found: u32 },
    #[error("corrupt store: {0}")]
    Corrupt(String),
}

/// Lightweight metadata without loading the full graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSummary {
    pub nodes: usize,
    pub edges: usize,
    pub files: usize,
}

/// `meta` key: when the graph was produced, in Unix milliseconds. Callers that
/// check freshness against source mtimes should pass the time the analysis
/// *started* (via [`write_with_meta`]) so edits made mid-run read as stale.
pub const META_WRITTEN_AT_MS: &str = "written_at_ms";

/// Write `snapshot` to `path`, replacing any previous contents. Records
/// [`META_WRITTEN_AT_MS`] as the current time.
pub fn write(path: &Path, snapshot: &GraphSnapshot) -> Result<(), StoreError> {
    write_with_meta(path, snapshot, &[])
}

/// [`write`] plus extra `meta` rows. An entry for [`META_WRITTEN_AT_MS`]
/// overrides the default timestamp; `version` cannot be overridden.
pub fn write_with_meta(
    path: &Path,
    snapshot: &GraphSnapshot,
    extra: &[(&str, String)],
) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = match open_for_write(path) {
        Ok(conn) => conn,
        // Not a database at all (a damaged or foreign file): the store is a
        // cache lcw owns, so replace it rather than fail on every analyze.
        Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == rusqlite::ErrorCode::NotADatabase =>
        {
            for suffix in ["", "-wal", "-shm"] {
                let mut p = path.as_os_str().to_owned();
                p.push(suffix);
                match std::fs::remove_file(&p) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
            open_for_write(path)?
        }
        Err(e) => return Err(e),
    };
    let tx = conn.transaction()?;
    // Recreate rather than clear, so a store with an older layout is upgraded.
    tx.execute_batch(
        "DROP TABLE IF EXISTS exports; DROP TABLE IF EXISTS edges;
         DROP TABLE IF EXISTS nodes; DROP TABLE IF EXISTS files;
         DROP TABLE IF EXISTS meta;",
    )?;
    init_schema(&tx)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        params!["version", STORE_VERSION.to_string()],
    )?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        params![META_WRITTEN_AT_MS, now_ms().to_string()],
    )?;
    for (key, value) in extra.iter().filter(|(k, _)| *k != "version") {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
    }
    for (i, file) in snapshot.files.iter().enumerate() {
        tx.execute(
            "INSERT INTO files (id, path) VALUES (?1, ?2)",
            params![i as i64, file.to_string_lossy()],
        )?;
    }
    for node in &snapshot.nodes {
        let (flags_json, stats_json) = node_payload(node)?;
        let span = &node.span;
        tx.execute(
            "INSERT INTO nodes (
                id, name, qualified_name, module_path, kind,
                file_id, start_line, start_col, end_line, end_col,
                flags_json, stats_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                node.id.0 as i64,
                node.name,
                node.qualified_name,
                node.module_path,
                kind_tag(node.kind),
                span.file as i64,
                span.start_line as i64,
                span.start_col as i64,
                span.end_line as i64,
                span.end_col as i64,
                flags_json,
                stats_json,
            ],
        )?;
    }
    for e in &snapshot.edges {
        let span = &e.call_site;
        let extra_sites = if e.extra_sites.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&e.extra_sites)?)
        };
        let loop_site = e.loop_site.map(|s| serde_json::to_string(&s)).transpose()?;
        tx.execute(
            "INSERT INTO edges (
                from_id, to_id, kind,
                file_id, start_line, start_col, end_line, end_col,
                count, extra_sites_json, loop_site_json, blocking_ok, awaited
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                e.from.0 as i64,
                e.to.0 as i64,
                edge_kind_tag(e.kind),
                span.file as i64,
                span.start_line as i64,
                span.start_col as i64,
                span.end_line as i64,
                span.end_col as i64,
                e.count as i64,
                extra_sites,
                loop_site,
                e.blocking_ok as i64,
                e.awaited as i64,
            ],
        )?;
    }
    for x in &snapshot.exports {
        let span = &x.span;
        tx.execute(
            "INSERT INTO exports (
                module, name, target, file_id, start_line, start_col, end_line, end_col
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                x.module,
                x.name,
                x.target,
                span.file as i64,
                span.start_line as i64,
                span.start_col as i64,
                span.end_line as i64,
                span.end_col as i64,
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Open `path` for writing in WAL mode; the pragma is the first statement, so
/// a file that is not a database fails here.
fn open_for_write(path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open(path)?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    Ok(conn)
}

/// Load a full snapshot from `path`.
pub fn load_graph(path: &Path) -> Result<GraphSnapshot, StoreError> {
    read(path)
}

/// Load a full snapshot from `path`.
pub fn read(path: &Path) -> Result<GraphSnapshot, StoreError> {
    let conn = Connection::open(path)?;
    check_version(&conn)?;
    let files = load_files(&conn)?;
    let nodes = load_nodes(&conn)?;
    let edges = load_edges(&conn)?;
    let exports = load_exports(&conn)?;
    Ok(GraphSnapshot {
        files,
        nodes,
        edges,
        exports,
    })
}

/// Count rows without deserializing node bodies.
pub fn summary(path: &Path) -> Result<GraphSummary, StoreError> {
    let conn = Connection::open(path)?;
    check_version(&conn)?;
    let nodes: i64 = conn.query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get(0))?;
    let edges: i64 = conn.query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))?;
    let files: i64 = conn.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
    Ok(GraphSummary {
        nodes: nodes as usize,
        edges: edges as usize,
        files: files as usize,
    })
}

/// Read one `meta` value (e.g. [`META_WRITTEN_AT_MS`]) without loading the graph.
pub fn read_meta(path: &Path, key: &str) -> Result<Option<String>, StoreError> {
    let conn = Connection::open(path)?;
    check_version(&conn)?;
    let v = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?;
    Ok(v)
}

/// The store's [`META_WRITTEN_AT_MS`], or `None` for stores written before it
/// was recorded.
pub fn written_at_ms(path: &Path) -> Result<Option<u64>, StoreError> {
    Ok(read_meta(path, META_WRITTEN_AT_MS)?.and_then(|v| v.parse().ok()))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn init_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS files (
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS nodes (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            qualified_name TEXT NOT NULL,
            module_path TEXT NOT NULL,
            kind TEXT NOT NULL,
            file_id INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            start_col INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            end_col INTEGER NOT NULL,
            flags_json TEXT NOT NULL,
            stats_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS edges (
            from_id INTEGER NOT NULL,
            to_id INTEGER NOT NULL,
            kind TEXT NOT NULL,
            file_id INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            start_col INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            end_col INTEGER NOT NULL,
            count INTEGER NOT NULL,
            extra_sites_json TEXT,
            loop_site_json TEXT,
            blocking_ok INTEGER NOT NULL DEFAULT 0,
            awaited INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (from_id, to_id, kind)
        );
        CREATE TABLE IF NOT EXISTS exports (
            module TEXT NOT NULL,
            name TEXT NOT NULL,
            target TEXT NOT NULL,
            file_id INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            start_col INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            end_col INTEGER NOT NULL
        );
        ",
    )?;
    Ok(())
}

fn check_version(conn: &Connection) -> Result<(), StoreError> {
    init_schema(conn)?;
    let version: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get(0)
        })
        .optional()?;
    match version {
        Some(v) => {
            let found = v
                .parse::<u32>()
                .map_err(|_| StoreError::Corrupt(format!("meta.version is not a number: {v}")))?;
            if found != STORE_VERSION {
                return Err(StoreError::VersionMismatch { found });
            }
        }
        None => return Err(StoreError::Corrupt("missing meta.version".into())),
    }
    Ok(())
}

/// `pub use` items in insertion order (`rowid`), which is source order.
fn load_exports(conn: &Connection) -> Result<Vec<ReExport>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT module, name, target, file_id, start_line, start_col, end_line, end_col
         FROM exports ORDER BY rowid ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(ReExport {
            module: r.get(0)?,
            name: r.get(1)?,
            target: r.get(2)?,
            span: SourceSpan {
                file: r.get::<_, i64>(3)? as u32,
                start_line: r.get::<_, i64>(4)? as u32,
                start_col: r.get::<_, i64>(5)? as u32,
                end_line: r.get::<_, i64>(6)? as u32,
                end_col: r.get::<_, i64>(7)? as u32,
            },
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

fn load_files(conn: &Connection) -> Result<Vec<std::path::PathBuf>, StoreError> {
    let mut stmt = conn.prepare("SELECT path FROM files ORDER BY id ASC")?;
    let rows = stmt.query_map([], |r| {
        let p: String = r.get(0)?;
        Ok(std::path::PathBuf::from(p))
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

fn load_nodes(conn: &Connection) -> Result<Vec<Node>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, qualified_name, module_path, kind,
                file_id, start_line, start_col, end_line, end_col,
                flags_json, stats_json
         FROM nodes ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let id: i64 = r.get(0)?;
        let kind: String = r.get(4)?;
        let flags_json: String = r.get(10)?;
        let stats_json: String = r.get(11)?;
        Ok((
            lcw_core::NodeId(id as u32),
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            parse_node_kind(&kind)?,
            SourceSpan {
                file: r.get::<_, i64>(5)? as u32,
                start_line: r.get::<_, i64>(6)? as u32,
                start_col: r.get::<_, i64>(7)? as u32,
                end_line: r.get::<_, i64>(8)? as u32,
                end_col: r.get::<_, i64>(9)? as u32,
            },
            flags_json,
            stats_json,
        ))
    })?;
    let mut nodes = Vec::new();
    for row in rows {
        let (id, name, qualified_name, module_path, kind, span, flags_json, stats_json) =
            row.map_err(StoreError::from)?;
        nodes.push(Node {
            id,
            name,
            qualified_name,
            module_path,
            kind,
            span,
            flags: serde_json::from_str(&flags_json)?,
            stats: serde_json::from_str(&stats_json)?,
        });
    }
    Ok(nodes)
}

fn load_edges(conn: &Connection) -> Result<Vec<EdgeExport>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT from_id, to_id, kind, file_id, start_line, start_col, end_line, end_col, count,
                extra_sites_json, loop_site_json, blocking_ok, awaited
         FROM edges",
    )?;
    let rows = stmt.query_map([], |r| {
        let kind: String = r.get(2)?;
        let extra_sites: Option<String> = r.get(9)?;
        let loop_site: Option<String> = r.get(10)?;
        let edge = EdgeExport {
            from: lcw_core::NodeId(r.get::<_, i64>(0)? as u32),
            to: lcw_core::NodeId(r.get::<_, i64>(1)? as u32),
            kind: parse_edge_kind(&kind)?,
            call_site: SourceSpan {
                file: r.get::<_, i64>(3)? as u32,
                start_line: r.get::<_, i64>(4)? as u32,
                start_col: r.get::<_, i64>(5)? as u32,
                end_line: r.get::<_, i64>(6)? as u32,
                end_col: r.get::<_, i64>(7)? as u32,
            },
            count: r.get::<_, i64>(8)? as u32,
            extra_sites: Vec::new(),
            loop_site: None,
            blocking_ok: r.get::<_, i64>(11)? != 0,
            awaited: r.get::<_, i64>(12)? != 0,
        };
        Ok((edge, extra_sites, loop_site))
    })?;
    let mut edges = Vec::new();
    for row in rows {
        let (mut edge, extra_sites, loop_site) = row?;
        if let Some(json) = extra_sites {
            edge.extra_sites = serde_json::from_str(&json)?;
        }
        if let Some(json) = loop_site {
            edge.loop_site = Some(serde_json::from_str(&json)?);
        }
        edges.push(edge);
    }
    Ok(edges)
}

fn node_payload(node: &Node) -> Result<(String, String), StoreError> {
    Ok((
        serde_json::to_string(&node.flags)?,
        serde_json::to_string(&node.stats)?,
    ))
}

fn kind_tag(k: NodeKind) -> &'static str {
    match k {
        NodeKind::Function => "function",
        NodeKind::Method => "method",
        NodeKind::Closure => "closure",
        NodeKind::External => "external",
    }
}

fn edge_kind_tag(k: EdgeKind) -> &'static str {
    match k {
        EdgeKind::DirectCall => "direct_call",
        EdgeKind::MethodCall => "method_call",
        EdgeKind::AssociatedCall => "associated_call",
        EdgeKind::MacroCall => "macro_call",
        EdgeKind::TraitDispatch => "trait_dispatch",
        EdgeKind::Unresolved => "unresolved",
        EdgeKind::Spawn => "spawn",
    }
}

fn parse_node_kind(s: &str) -> Result<NodeKind, rusqlite::Error> {
    match s {
        "function" => Ok(NodeKind::Function),
        "method" => Ok(NodeKind::Method),
        "closure" => Ok(NodeKind::Closure),
        "external" => Ok(NodeKind::External),
        _ => Err(rusqlite::Error::InvalidColumnType(
            4,
            "kind".into(),
            rusqlite::types::Type::Text,
        )),
    }
}

fn parse_edge_kind(s: &str) -> Result<EdgeKind, rusqlite::Error> {
    match s {
        "direct_call" => Ok(EdgeKind::DirectCall),
        "method_call" => Ok(EdgeKind::MethodCall),
        "associated_call" => Ok(EdgeKind::AssociatedCall),
        "macro_call" => Ok(EdgeKind::MacroCall),
        "trait_dispatch" => Ok(EdgeKind::TraitDispatch),
        "unresolved" => Ok(EdgeKind::Unresolved),
        "spawn" => Ok(EdgeKind::Spawn),
        _ => Err(rusqlite::Error::InvalidColumnType(
            2,
            "kind".into(),
            rusqlite::types::Type::Text,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{CodeGraph, NodeFlags, NodeStats};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db() -> std::path::PathBuf {
        // Tests run in parallel and macOS clocks tick in microseconds, so the
        // time alone can hand two tests the same file.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("lcw-graph-db-{}-{nanos}-{n}", std::process::id()))
    }

    #[test]
    fn roundtrip_snapshot() {
        let mut g = CodeGraph::new();
        let f = g.intern_file("src/lib.rs");
        let a = g.add_node(Node {
            id: lcw_core::NodeId(0),
            name: "a".into(),
            qualified_name: "m::a".into(),
            module_path: "m".into(),
            kind: NodeKind::Function,
            span: SourceSpan::new(f, 1, 0, 3, 1),
            flags: NodeFlags::default(),
            stats: NodeStats::default(),
        });
        let b = g.add_node(Node {
            id: lcw_core::NodeId(0),
            name: "b".into(),
            qualified_name: "m::b".into(),
            module_path: "m".into(),
            kind: NodeKind::Function,
            span: SourceSpan::new(f, 5, 0, 6, 1),
            flags: NodeFlags::default(),
            stats: NodeStats::default(),
        });
        g.add_edge(
            a,
            b,
            lcw_core::Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 2, 4, 2, 5))
                .with_context(false, true)
                .with_awaited(true),
        );
        g.add_edge(
            a,
            b,
            lcw_core::Edge::new(EdgeKind::DirectCall, SourceSpan::new(f, 3, 4, 3, 5))
                .with_context(true, true)
                .with_awaited(true),
        );

        g.add_export(ReExport {
            module: "m".into(),
            name: "Thing".into(),
            target: "other::Thing".into(),
            span: SourceSpan::new(f, 9, 0, 9, 24),
        });
        g.add_export(ReExport {
            module: "m".into(),
            name: "*".into(),
            target: "other::prelude".into(),
            span: SourceSpan::new(f, 10, 0, 10, 26),
        });

        let snap = g.snapshot();
        let path = temp_db();
        write(&path, &snap).unwrap();
        let back = read(&path).unwrap();
        let also = load_graph(&path).unwrap();
        assert_eq!(also.nodes.len(), back.nodes.len());
        let g2 = CodeGraph::from_snapshot(back);
        assert_eq!(g2.exports(), g.exports());
        assert_eq!(g2.node_count(), 2);
        assert_eq!(g2.edge_count(), 1);
        let (_, e) = g2.edges_out(a).next().unwrap();
        let lines: Vec<u32> = e.sites().map(|s| s.start_line).collect();
        assert_eq!(lines, vec![2, 3]);
        assert_eq!(e.loop_site.map(|s| s.start_line), Some(3));
        assert!(e.blocking_ok);
        assert!(e.awaited);
        let sum = summary(&path).unwrap();
        assert_eq!(sum.nodes, 2);
        assert_eq!(sum.edges, 1);
        assert_eq!(sum.files, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn meta_records_write_time_and_extras() {
        let path = temp_db();
        write(&path, &GraphSnapshot::default()).unwrap();
        let t = written_at_ms(&path).unwrap().expect("written_at recorded");
        assert!(t > 1_600_000_000_000);

        write_with_meta(
            &path,
            &GraphSnapshot::default(),
            &[
                (META_WRITTEN_AT_MS, "42".into()),
                ("root", "/tmp/repo".into()),
                ("version", "999".into()),
            ],
        )
        .unwrap();
        assert_eq!(written_at_ms(&path).unwrap(), Some(42));
        assert_eq!(
            read_meta(&path, "root").unwrap().as_deref(),
            Some("/tmp/repo")
        );
        assert_eq!(read_meta(&path, "missing").unwrap(), None);
        // `version` is not overridable, so the store still opens.
        assert!(read(&path).is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn older_store_is_refused_then_rebuilt_on_write() {
        let path = temp_db();
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES ('version', '1');
                 CREATE TABLE edges (from_id INTEGER NOT NULL, to_id INTEGER NOT NULL,
                     kind TEXT NOT NULL, file_id INTEGER NOT NULL, start_line INTEGER NOT NULL,
                     start_col INTEGER NOT NULL, end_line INTEGER NOT NULL,
                     end_col INTEGER NOT NULL, count INTEGER NOT NULL,
                     PRIMARY KEY (from_id, to_id, kind));",
            )
            .unwrap();
        }
        assert!(matches!(
            read(&path),
            Err(StoreError::VersionMismatch { found: 1 })
        ));
        write(&path, &GraphSnapshot::default()).unwrap();
        assert!(read(&path).is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_file_that_is_not_a_store_is_refused_then_replaced_on_write() {
        let path = temp_db();
        std::fs::write(&path, b"not a graph store").unwrap();
        assert!(read(&path).is_err());
        write(&path, &CodeGraph::new().snapshot()).unwrap();
        assert_eq!(summary(&path).unwrap().nodes, 0);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn empty_graph_roundtrip() {
        let snap = GraphSnapshot::default();
        let path = temp_db();
        write(&path, &snap).unwrap();
        let back = read(&path).unwrap();
        assert!(back.nodes.is_empty());
        assert!(back.edges.is_empty());
        let _ = std::fs::remove_file(path);
    }
}
