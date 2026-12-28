use std::sync::{
    Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
use tokio::sync::{
    MappedMutexGuard as AsyncMappedMutexGuard, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard,
};
use turso::{Builder, Connection, Database};

static DB: OnceLock<Mutex<Option<Database>>> = OnceLock::new();
static DB_CONNECTION: OnceLock<AsyncMutex<Option<Connection>>> = OnceLock::new();
static MAINTENANCE_TASK: OnceLock<Mutex<Option<tokio::task::JoinHandle<()>>>> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static LOG_INSERTS_SINCE_CLEANUP: AtomicUsize = AtomicUsize::new(0);

const DB_BUSY_TIMEOUT_MS: u64 = 5_000;
const SHUTDOWN_CHECKPOINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_LOG_ROWS: i64 = 10_000;
const LOG_CLEANUP_INTERVAL: usize = 64;
const LATEST_SCHEMA_VERSION: i64 = 2;
/// Steady-state SQLite/Turso page-cache budget for the app connection: 2 MiB.
const DB_CACHE_SIZE_KIB: i64 = 2_048;
/// Transient page-cache budget used by [`shrink_memory`] to force eviction.
/// Turso clamps anything below its 200-page floor (~800 KiB at 4 KiB pages).
const DB_SHRINK_CACHE_SIZE_KIB: i64 = 512;
/// How long [`shrink_memory`] may wait for the single connection before
/// skipping (the database is busy with a foreground query).
const DB_SHRINK_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// Connection-level memory tuning applied by [`init_db`].
///
/// * `temp_store = FILE` keeps sorts and temporary B-trees out of RAM (Turso
///   falls back to its in-memory temp store only when built without `fs`).
/// * `cache_size = -2048` bounds the pager page cache to 2 MiB.
/// * `mmap_size = 0` disables file-backed mappings on SQLite; Turso 0.7 never
///   maps database pages and silently ignores unknown pragma names.
fn memory_pragmas_sql() -> String {
    format!(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = FILE;
         PRAGMA cache_size = -{DB_CACHE_SIZE_KIB};
         PRAGMA mmap_size = 0;"
    )
}

/// Pragmas executed by [`shrink_memory`]: SQLite releases its lookaside/page
/// buffers on `PRAGMA shrink_memory`; Turso ignores that unknown pragma, so
/// resizing `cache_size` down (which evicts pages immediately) and back up
/// gives the same effect on both engines.
fn shrink_memory_pragmas_sql() -> String {
    format!(
        "PRAGMA shrink_memory;
         PRAGMA cache_size = -{DB_SHRINK_CACHE_SIZE_KIB};
         PRAGMA cache_size = -{DB_CACHE_SIZE_KIB};"
    )
}

#[tracing::instrument(skip(database_path))]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn init_db(database_path: &Path) -> anyhow::Result<()> {
    let start = std::time::Instant::now();
    create_pre_migration_backup(database_path)?;
    let db_path = database_path.to_string_lossy().into_owned();
    tracing::info!(path = %db_path, "Initializing Turso local database...");
    let db = Builder::new_local(&db_path).build().await?;

    let mut conn = db.connect()?;
    conn.execute_batch(&format!("PRAGMA busy_timeout = {DB_BUSY_TIMEOUT_MS};"))
        .await?;

    // `journal_mode` returns the selected mode, so it must use the query path;
    // Turso's no-row executor rejects it with "unexpected row during execution".
    // Keep the remaining no-row pragmas and schema in one batch, and keep all
    // of this work after the first window is already being serviced.
    let mut journal_mode_rows = conn.query("PRAGMA journal_mode = WAL", ()).await?;
    let journal_mode = journal_mode_rows
        .next()
        .await?
        .map(|row| row.get::<String>(0))
        .transpose()?;
    if !matches!(journal_mode.as_deref(), Some(mode) if mode.eq_ignore_ascii_case("wal")) {
        tracing::warn!(
            journal_mode = journal_mode.as_deref().unwrap_or("unknown"),
            "database did not enable WAL journal mode"
        );
    }
    drop(journal_mode_rows);

    conn.execute_batch(&memory_pragmas_sql()).await?;
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp INTEGER NOT NULL,
            level TEXT NOT NULL,
            message TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS core_storage (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS http_cache (
            cache_key TEXT PRIMARY KEY,
            resource_kind TEXT NOT NULL,
            status INTEGER NOT NULL,
            body BLOB NOT NULL,
            etag TEXT,
            last_modified TEXT,
            stored_at INTEGER NOT NULL,
            validated_at INTEGER NOT NULL,
            accessed_at INTEGER NOT NULL,
            size_bytes INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS http_cache_accessed_idx
            ON http_cache(accessed_at);
        CREATE INDEX IF NOT EXISTS http_cache_validated_idx
            ON http_cache(validated_at);
        ",
    )
    .await?;

    run_migrations(&mut conn).await?;
    mark_profile_migration_initialized(database_path)?;

    let core_database = db.clone();
    DB.set(Mutex::new(Some(db)))
        .map_err(|_| anyhow::anyhow!("DB already initialized"))?;
    DB_CONNECTION
        .set(AsyncMutex::new(Some(conn)))
        .map_err(|_| anyhow::anyhow!("DB connection already initialized"))?;
    if let Err(error) = core_env::install_database(core_database) {
        tracing::debug!(%error, "core storage database was initialized before app storage");
    }

    tracing::info!(
        elapsed_ms = start.elapsed().as_millis(),
        "Turso database schemas created/verified and optimizations applied"
    );

    let maintenance = tokio::spawn(async {
        // Keep cleanup I/O out of the cold-start and first-frame window.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if SHUTTING_DOWN.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) = run_startup_maintenance().await
            && !SHUTTING_DOWN.load(Ordering::Acquire)
        {
            tracing::warn!(%error, "deferred database maintenance failed");
        }
    });
    let _ = MAINTENANCE_TASK.set(Mutex::new(Some(maintenance)));

    Ok(())
}

fn mark_profile_migration_initialized(database_path: &Path) -> anyhow::Result<()> {
    let Some(parent) = database_path.parent() else {
        return Ok(());
    };
    let marker = parent.join(".profile-migration-v1-backup-complete");
    if !marker.exists() {
        fs::write(marker, b"fresh-install")?;
    }
    Ok(())
}

fn create_pre_migration_backup(database_path: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !database_path.is_file() {
        return Ok(None);
    }
    let parent = database_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("database path has no parent"))?;
    let marker = parent.join(".profile-migration-v1-backup-complete");
    if marker.exists() {
        return Ok(None);
    }

    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let backup_directory = parent.join("database-backups").join(timestamp.to_string());
    fs::create_dir_all(&backup_directory)?;
    let filename = database_path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("database path has no filename"))?;
    let backup_path = backup_directory.join(filename);
    fs::copy(database_path, &backup_path)?;

    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", database_path.display()));
        if sidecar.is_file()
            && let Some(sidecar_name) = sidecar.file_name()
        {
            fs::copy(&sidecar, backup_directory.join(sidecar_name))?;
        }
    }
    fs::write(&marker, backup_path.to_string_lossy().as_bytes())?;
    tracing::info!(path = %backup_path.display(), "created pre-migration database backup");
    Ok(Some(backup_path))
}

async fn run_migrations(conn: &mut Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )
    .await?;
    let mut rows = conn
        .query(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            (),
        )
        .await?;
    let current_version = rows
        .next()
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or_default();
    drop(rows);

    for version in (current_version + 1)..=LATEST_SCHEMA_VERSION {
        let transaction = conn.transaction().await?;
        match version {
            1 => migrate_profiles(&transaction).await?,
            2 => migrate_downloads_and_local_media(&transaction).await?,
            unsupported => {
                return Err(anyhow::anyhow!(
                    "no database migration is registered for version {unsupported}"
                ));
            }
        }
        transaction
            .execute(
                "INSERT INTO schema_migrations(version, applied_at) VALUES (?, ?)",
                (version, chrono::Utc::now().timestamp()),
            )
            .await?;
        transaction.commit().await?;
        tracing::info!(version, "database migration applied");
    }
    Ok(())
}

async fn migrate_downloads_and_local_media(
    transaction: &turso::transaction::Transaction<'_>,
) -> anyhow::Result<()> {
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS download_jobs (
                id TEXT PRIMARY KEY,
                profile_id TEXT NOT NULL REFERENCES local_profiles(id) ON DELETE CASCADE,
                title TEXT NOT NULL,
                filename TEXT NOT NULL,
                destination TEXT NOT NULL,
                state TEXT NOT NULL,
                source_kind TEXT NOT NULL,
                credential_ref TEXT NOT NULL,
                bytes_downloaded INTEGER NOT NULL DEFAULT 0,
                bytes_total INTEGER,
                error_code TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                completed_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS download_jobs_profile_state
                ON download_jobs(profile_id, state, created_at);
            CREATE TABLE IF NOT EXISTS local_roots (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL UNIQUE,
                enabled INTEGER NOT NULL DEFAULT 1,
                recursive INTEGER NOT NULL DEFAULT 1,
                last_scan_at INTEGER,
                last_error TEXT
            );
            CREATE TABLE IF NOT EXISTS local_media_items (
                id TEXT PRIMARY KEY,
                root_id TEXT NOT NULL REFERENCES local_roots(id) ON DELETE CASCADE,
                path TEXT NOT NULL UNIQUE,
                size_bytes INTEGER NOT NULL,
                modified_at INTEGER NOT NULL,
                fingerprint TEXT NOT NULL,
                media_type TEXT NOT NULL,
                title TEXT NOT NULL,
                season INTEGER,
                episode INTEGER,
                metadata_json TEXT NOT NULL DEFAULT '{}'
            );
            CREATE INDEX IF NOT EXISTS local_media_fingerprint
                ON local_media_items(fingerprint);",
        )
        .await?;
    Ok(())
}

async fn migrate_profiles(transaction: &turso::transaction::Transaction<'_>) -> anyhow::Result<()> {
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS local_profiles (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                avatar TEXT,
                role TEXT NOT NULL CHECK(role IN ('owner', 'standard', 'kids')),
                pin_hash TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS app_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS profile_settings (
                profile_id TEXT NOT NULL REFERENCES local_profiles(id) ON DELETE CASCADE,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY(profile_id, key)
            );
            CREATE TABLE IF NOT EXISTS profile_core_storage (
                profile_id TEXT NOT NULL REFERENCES local_profiles(id) ON DELETE CASCADE,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY(profile_id, key)
            );
            CREATE TABLE IF NOT EXISTS profile_integrations (
                profile_id TEXT NOT NULL REFERENCES local_profiles(id) ON DELETE CASCADE,
                provider TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 0,
                credential_ref TEXT,
                metadata_json TEXT NOT NULL DEFAULT '{}',
                PRIMARY KEY(profile_id, provider)
            );",
        )
        .await?;

    let mut rows = transaction
        .query(
            "SELECT id FROM local_profiles ORDER BY created_at LIMIT 1",
            (),
        )
        .await?;
    let existing_profile = rows
        .next()
        .await?
        .map(|row| row.get::<String>(0))
        .transpose()?;
    drop(rows);
    if existing_profile.is_some() {
        return Ok(());
    }

    let profile_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    transaction
        .execute(
            "INSERT INTO local_profiles(id, name, role, created_at, updated_at)
             VALUES (?, 'Owner', 'owner', ?, ?)",
            (profile_id.clone(), now, now),
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO app_state(key, value) VALUES ('active_profile_id', ?)",
            [profile_id.clone()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO profile_settings(profile_id, key, value)
             SELECT ?, key, value FROM settings",
            [profile_id.clone()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO profile_core_storage(profile_id, key, value)
             SELECT ?, key, value FROM core_storage",
            [profile_id],
        )
        .await?;
    Ok(())
}

async fn run_startup_maintenance() -> anyhow::Result<()> {
    let conn = get_conn().await?;
    // The active image pipeline uses the bounded memory and filesystem caches.
    conn.execute("DROP TABLE IF EXISTS image_cache", ()).await?;
    prune_logs(&conn).await?;
    drop(conn);
    core_env::maintain_http_cache()
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    insert_log("INFO", "Embedded Turso database initialized successfully.").await
}

pub type ConnectionGuard<'a> = AsyncMappedMutexGuard<'a, Connection>;

pub async fn get_conn() -> anyhow::Result<ConnectionGuard<'static>> {
    let slot = DB_CONNECTION
        .get()
        .ok_or_else(|| anyhow::anyhow!("DB not initialized"))?;
    active_connection(slot.lock().await)
}

fn active_connection(
    guard: AsyncMutexGuard<'_, Option<Connection>>,
) -> anyhow::Result<ConnectionGuard<'_>> {
    AsyncMutexGuard::try_map(guard, Option::as_mut)
        .map_err(|_| anyhow::anyhow!("DB is shutting down"))
}

fn lock_slot<T>(slot: &Mutex<Option<T>>) -> MutexGuard<'_, Option<T>> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// === Settings Helpers ===

#[tracing::instrument(skip(key))]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn get_setting(key: &str) -> anyhow::Result<Option<String>> {
    let start = std::time::Instant::now();
    let conn = get_conn().await?;
    let mut rows = conn
        .query("SELECT value FROM settings WHERE key = ?", [key])
        .await?;
    let res = if let Some(row) = rows.next().await? {
        let val: String = row.get(0)?;
        Ok(Some(val))
    } else {
        Ok(None)
    };
    tracing::info!(
        key = %key,
        elapsed_ms = start.elapsed().as_millis(),
        success = res.is_ok(),
        found = res.as_ref().map(|opt| opt.is_some()).unwrap_or(false),
        "DB: get_setting"
    );
    res
}

#[tracing::instrument(skip(keys))]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn get_settings(keys: &[&str]) -> anyhow::Result<HashMap<String, String>> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let conn = get_conn().await?;
    let placeholders = std::iter::repeat_n("?", keys.len())
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!("SELECT key, value FROM settings WHERE key IN ({placeholders})");
    let mut rows = conn.query(&query, keys.to_vec()).await?;
    let mut settings = HashMap::with_capacity(keys.len());
    while let Some(row) = rows.next().await? {
        settings.insert(row.get(0)?, row.get(1)?);
    }
    Ok(settings)
}

#[tracing::instrument(skip(key, value))]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn set_setting(key: &str, value: &str) -> anyhow::Result<()> {
    let start = std::time::Instant::now();
    let conn = get_conn().await?;
    let res = conn
        .execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)",
            [key, value],
        )
        .await;
    tracing::info!(
        key = %key,
        elapsed_ms = start.elapsed().as_millis(),
        success = res.is_ok(),
        "DB: set_setting"
    );
    res.map(|_| ()).map_err(Into::into)
}

#[tracing::instrument(skip(values))]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn set_settings(values: &[(&str, &str)]) -> anyhow::Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let mut conn = get_conn().await?;
    let transaction = conn.transaction().await?;
    for &(key, value) in values {
        transaction
            .execute(
                "INSERT INTO settings (key, value) VALUES (?, ?) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (key, value),
            )
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

// === Logs Helpers ===

#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn insert_log(level: &str, message: &str) -> anyhow::Result<()> {
    let conn = get_conn().await?;
    let now = chrono::Utc::now().timestamp();
    conn.execute(
        "INSERT INTO logs (timestamp, level, message) VALUES (?, ?, ?)",
        (now, level.to_owned(), message.to_owned()),
    )
    .await?;
    drop(conn);
    let previous_insert_count = LOG_INSERTS_SINCE_CLEANUP.fetch_add(1, Ordering::Relaxed);
    if previous_insert_count % LOG_CLEANUP_INTERVAL == LOG_CLEANUP_INTERVAL - 1 {
        // Retention maintenance is best-effort and must not add a large DELETE
        // to the latency of the log write that happened to cross the threshold.
        tokio::spawn(async move {
            let result = async {
                let conn = get_conn().await?;
                prune_logs(&conn).await
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "background log retention maintenance failed");
            }
        });
    }
    Ok(())
}

async fn prune_logs(conn: &Connection) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM logs
         WHERE id < COALESCE(
             (SELECT id FROM logs ORDER BY id DESC LIMIT 1 OFFSET ?),
             -1
         )",
        [MAX_LOG_ROWS - 1],
    )
    .await?;
    Ok(())
}

#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn get_logs(limit: usize) -> anyhow::Result<Vec<String>> {
    let conn = get_conn().await?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = conn
        .query(
            "SELECT timestamp, level, message FROM logs ORDER BY id DESC LIMIT ?",
            [limit],
        )
        .await?;

    let mut entries = Vec::new();
    while let Some(row) = rows.next().await? {
        let ts: i64 = row.get(0)?;
        let level: String = row.get(1)?;
        let msg: String = row.get(2)?;

        let time_str = chrono::DateTime::from_timestamp(ts, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();

        entries.push(format!("[{}] [{}] {}", time_str, level, msg));
    }
    Ok(entries)
}

/// Stops new app database work, performs a bounded WAL checkpoint, and releases
/// the database handles retained by the app and core storage environment.
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub async fn close_and_checkpoint_db() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    if let Some(handle) = MAINTENANCE_TASK
        .get()
        .and_then(|slot| lock_slot(slot).take())
    {
        handle.abort();
    }

    let connection = if let Some(slot) = DB_CONNECTION.get() {
        slot.lock().await.take()
    } else {
        None
    };

    if let Some(conn) = connection {
        tracing::info!("checkpointing the database WAL before shutdown");
        match tokio::time::timeout(SHUTDOWN_CHECKPOINT_TIMEOUT, checkpoint_wal(&conn)).await {
            Ok(Ok((0, log_frames, checkpointed_frames))) => tracing::info!(
                log_frames,
                checkpointed_frames,
                "database WAL checkpoint completed"
            ),
            Ok(Ok((busy, log_frames, checkpointed_frames))) => tracing::warn!(
                busy,
                log_frames,
                checkpointed_frames,
                "database WAL checkpoint remained busy during shutdown"
            ),
            Ok(Err(error)) => {
                tracing::warn!(%error, "database WAL checkpoint failed during shutdown");
            }
            Err(_) => {
                tracing::warn!(
                    timeout_ms = SHUTDOWN_CHECKPOINT_TIMEOUT.as_millis(),
                    "database WAL checkpoint timed out during shutdown"
                );
            }
        }
        drop(conn);
    }

    core_env::shutdown_database().await;
    if let Some(database) = DB.get().and_then(|slot| lock_slot(slot).take()) {
        drop(database);
    }
}

/// Releases page-cache memory held by the application database connection.
///
/// Intended for the fullscreen-playback transition, where the UI is hidden and
/// database work pauses for a long time. Best-effort: if the single connection
/// is busy with a foreground query, it gives up after
/// [`DB_SHRINK_LOCK_TIMEOUT`] instead of queueing behind or cancelling that
/// query. Call [`shrink_memory_in_background`] when the caller cannot await.
pub async fn shrink_memory() -> anyhow::Result<()> {
    let slot = DB_CONNECTION
        .get()
        .ok_or_else(|| anyhow::anyhow!("DB not initialized"))?;
    let guard = tokio::time::timeout(DB_SHRINK_LOCK_TIMEOUT, slot.lock())
        .await
        .map_err(|_| anyhow::anyhow!("database connection is busy"))?;
    let conn = active_connection(guard)?;
    conn.execute_batch(&shrink_memory_pragmas_sql()).await?;
    Ok(())
}

/// Spawns a best-effort [`shrink_memory`] on the current Tokio runtime without
/// blocking the caller. Safe to call from the player-open path; not yet wired
/// into `mpv_integration.rs` (see worker handoff report).
#[allow(dead_code)]
pub fn shrink_memory_in_background() {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async {
        match shrink_memory().await {
            Ok(()) => tracing::debug!("database page cache shrunk"),
            Err(error) => tracing::debug!(%error, "database page cache was not shrunk"),
        }
    });
}

async fn checkpoint_wal(conn: &Connection) -> anyhow::Result<(i64, i64, i64)> {
    let mut rows = conn.query("PRAGMA wal_checkpoint(TRUNCATE);", ()).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("WAL checkpoint returned no status row"))?;
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    async fn memory_connection() -> Connection {
        Builder::new_local(":memory:")
            .build()
            .await
            .expect("build in-memory database")
            .connect()
            .expect("connect to in-memory database")
    }

    #[tokio::test]
    async fn connection_guard_waits_until_previous_operation_finishes() {
        let slot = Arc::new(AsyncMutex::new(Some(memory_connection().await)));
        let first = active_connection(slot.lock().await).expect("first connection guard");
        let second_slot = slot.clone();
        let mut second =
            tokio::spawn(
                async move { active_connection(second_slot.lock().await).map(|_guard| ()) },
            );

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut second)
                .await
                .is_err(),
            "a second database operation acquired the connection concurrently"
        );

        drop(first);
        tokio::time::timeout(std::time::Duration::from_secs(1), second)
            .await
            .expect("second operation should resume after guard release")
            .expect("second operation task should finish")
            .expect("second operation should acquire the connection");
    }

    #[tokio::test]
    async fn checkpoint_wal_consumes_the_status_row() {
        let conn = memory_connection().await;

        let (busy, _, _) = checkpoint_wal(&conn).await.expect("checkpoint WAL");

        assert_eq!(busy, 0);
    }

    async fn pragma_i64(conn: &Connection, pragma: &str) -> i64 {
        let mut rows = conn
            .query(pragma, ())
            .await
            .unwrap_or_else(|error| panic!("{pragma} failed: {error}"));
        let row = rows
            .next()
            .await
            .unwrap_or_else(|error| panic!("{pragma} row failed: {error}"))
            .unwrap_or_else(|| panic!("{pragma} returned no row"));
        row.get::<i64>(0)
            .unwrap_or_else(|error| panic!("{pragma} value failed: {error}"))
    }

    #[tokio::test]
    async fn memory_pragmas_bound_cache_and_keep_temp_tables_on_disk() {
        let conn = memory_connection().await;
        conn.execute_batch(&memory_pragmas_sql())
            .await
            .expect("production memory pragmas must execute");

        assert_eq!(
            pragma_i64(&conn, "PRAGMA cache_size").await,
            -DB_CACHE_SIZE_KIB
        );
        // temp_store = FILE is encoded as 1.
        assert_eq!(pragma_i64(&conn, "PRAGMA temp_store").await, 1);
        assert_eq!(pragma_i64(&conn, "PRAGMA synchronous").await, 1);
        assert_eq!(pragma_i64(&conn, "PRAGMA foreign_keys").await, 1);
        assert!(memory_pragmas_sql().contains("PRAGMA mmap_size = 0;"));
    }

    #[tokio::test]
    async fn shrink_memory_pragmas_evict_and_restore_the_page_cache_budget() {
        let conn = memory_connection().await;
        conn.execute_batch(&memory_pragmas_sql())
            .await
            .expect("production memory pragmas must execute");
        // Populate the page cache with a few rows so there is something to evict.
        conn.execute_batch(
            "CREATE TABLE shrink_probe (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
             INSERT INTO shrink_probe (body) VALUES ('a'), ('b'), ('c'), ('d');",
        )
        .await
        .expect("create probe table");
        let count = pragma_i64(&conn, "SELECT COUNT(*) FROM shrink_probe").await;
        assert_eq!(count, 4);

        let shrink_sql = shrink_memory_pragmas_sql();
        assert!(shrink_sql.contains("PRAGMA shrink_memory;"));
        conn.execute_batch(&shrink_sql)
            .await
            .expect("shrink pragmas must execute");

        // The cache budget is restored to the steady-state 2 MiB afterwards.
        assert_eq!(
            pragma_i64(&conn, "PRAGMA cache_size").await,
            -DB_CACHE_SIZE_KIB
        );
        // Data remains intact after the cache resize.
        assert_eq!(
            pragma_i64(&conn, "SELECT COUNT(*) FROM shrink_probe").await,
            4
        );
    }
}
