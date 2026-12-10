//! Operations: encrypted backups, YAML config export/import, privacy check
//! runs and a scheduler that runs them.
//!
//! ```text
//! api backup --dir /backups [--keep-days 14] [--unencrypted]
//! api restore FILE --yes
//! api config-export [--out config.yaml]
//! api config-import config.yaml [--dry-run]
//! api privacy-check [--backup-dir D] [--plan plan.json]
//! api schedule schedule.yaml [--once | --run NAME]
//! ```
//!
//! Backups are `pg_dump` custom-format dumps encrypted with AES-256-GCM in
//! the `MBK1` format shared across the stack (key in
//! `PYCUSTOMERHUB_BACKUP_KEY`, 32 bytes base64). Restoring an older backup
//! brings back people erased since it was taken, so a restore re-applies
//! every erasure tombstone held by the database it replaces. Reports carry
//! counts and outcome codes only.
//!
//! A check run reports what it measured. It does not make or certify
//! anything compliant.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, Context};
use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde_json::{json, Map, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use uuid::Uuid;

pub const MAGIC: &[u8; 4] = b"MBK1";
const CHUNK: usize = 1 << 20;
pub const CONFIG_SCHEMA: &str = "pycustomerhub-config.v1";
pub const SCHEDULE_SCHEMA: &str = "pycustomerhub-schedule.v1";
pub const REDACTED: &str = "<redacted>";
const PREFIX: &str = "pycustomerhub-";

/// Configuration tables, in import order. Every one has an `id` primary key.
pub const CONFIG_TABLES: &[&str] = &[
    "namespaces",
    "schemas",
    "mixins",
    "merge_policies",
    "policies",
    "contact_policies",
    "destinations",
    "channels",
    "message_templates",
    "audiences",
    "journeys",
];

// ---------------------------------------------------------------- crypto

pub fn load_backup_key(raw: Option<&str>) -> anyhow::Result<[u8; 32]> {
    let raw = match raw {
        Some(r) => r.to_string(),
        None => std::env::var("PYCUSTOMERHUB_BACKUP_KEY").unwrap_or_default(),
    };
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("PYCUSTOMERHUB_BACKUP_KEY is not set (32 bytes, base64); or pass --unencrypted");
    }
    let normalised: String = raw
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .filter(|c| *c != '=')
        .collect();
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(normalised)
        .context("PYCUSTOMERHUB_BACKUP_KEY is not valid base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("PYCUSTOMERHUB_BACKUP_KEY must decode to 32 bytes"))
}

fn aad(index: u64, last: bool) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&index.to_be_bytes());
    out.push(u8::from(last));
    out
}

fn read_full<R: Read>(src: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match src.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Chunked AES-256-GCM. Each chunk is bound to its position and the last is
/// marked final, so reordering or truncation fails to decrypt.
pub fn encrypt_stream<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    key: &[u8; 32],
) -> anyhow::Result<()> {
    let cipher = Aes256Gcm::new(key.into());
    dst.write_all(MAGIC)?;
    let mut current = vec![0u8; CHUNK];
    let mut n = read_full(src, &mut current)?;
    current.truncate(n);
    let mut index = 0u64;
    loop {
        let mut next = vec![0u8; CHUNK];
        n = read_full(src, &mut next)?;
        next.truncate(n);
        let last = next.is_empty();
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let sealed = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: &current,
                    aad: &aad(index, last),
                },
            )
            .map_err(|_| anyhow!("encryption failed"))?;
        dst.write_all(&(sealed.len() as u32).to_be_bytes())?;
        dst.write_all(&nonce)?;
        dst.write_all(&sealed)?;
        if last {
            return Ok(());
        }
        current = next;
        index += 1;
    }
}

pub fn decrypt_stream<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    key: &[u8; 32],
) -> anyhow::Result<()> {
    let cipher = Aes256Gcm::new(key.into());
    let mut magic = [0u8; 4];
    if read_full(src, &mut magic)? != 4 || &magic != MAGIC {
        bail!("not an MBK1 backup");
    }
    let mut head = [0u8; 4];
    let mut have = read_full(src, &mut head)?;
    let mut index = 0u64;
    loop {
        if have < 4 {
            bail!("backup is truncated");
        }
        let size = u32::from_be_bytes(head) as usize;
        let mut nonce = [0u8; 12];
        let mut sealed = vec![0u8; size];
        if read_full(src, &mut nonce)? < 12 || read_full(src, &mut sealed)? < size {
            bail!("backup is truncated");
        }
        have = read_full(src, &mut head)?;
        let last = have == 0;
        let plain = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &sealed,
                    aad: &aad(index, last),
                },
            )
            .map_err(|_| {
                anyhow!("backup does not decrypt: wrong key, damaged or truncated file")
            })?;
        dst.write_all(&plain)?;
        if last {
            return Ok(());
        }
        index += 1;
    }
}

// ------------------------------------------------------------------ runs

pub async fn ensure_tables(pool: &PgPool) -> anyhow::Result<()> {
    // Created here rather than in a migration so it stays independent of
    // migration numbering on other branches.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ops_runs (
            id uuid PRIMARY KEY,
            job text NOT NULL,
            outcome text NOT NULL,
            detail text,
            at timestamptz NOT NULL DEFAULT now()
        )",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS ops_runs_job_idx ON ops_runs (job, at)")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn record(pool: &PgPool, job: &str, outcome: &str, detail: &str) -> anyhow::Result<()> {
    let detail: String = detail.chars().take(300).collect();
    sqlx::query("INSERT INTO ops_runs (id, job, outcome, detail) VALUES ($1, $2, $3, $4)")
        .bind(Uuid::new_v4())
        .bind(job)
        .bind(outcome)
        .bind(detail)
        .execute(pool)
        .await?;
    Ok(())
}

// --------------------------------------------------------------- backups

/// libpq environment for `pg_dump`/`pg_restore`, so the password never
/// appears on a command line.
pub fn pg_env(database_url: &str) -> anyhow::Result<Vec<(String, String)>> {
    let url = url::Url::parse(database_url).context("DATABASE_URL is not a URL")?;
    let mut env = Vec::new();
    if let Some(host) = url.host_str() {
        env.push(("PGHOST".into(), host.to_string()));
    }
    if let Some(port) = url.port() {
        env.push(("PGPORT".into(), port.to_string()));
    }
    if !url.username().is_empty() {
        env.push(("PGUSER".into(), decode(url.username())));
    }
    if let Some(password) = url.password() {
        env.push(("PGPASSWORD".into(), decode(password)));
    }
    let db = url.path().trim_start_matches('/');
    if !db.is_empty() {
        env.push(("PGDATABASE".into(), decode(db)));
    }
    for (k, v) in url.query_pairs() {
        if k == "sslmode" {
            env.push(("PGSSLMODE".into(), v.to_string()));
        }
    }
    Ok(env)
}

fn decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.replace(' ', "+"))
        .unwrap_or_else(|| s.to_string())
}

fn run_tool(tool: &str, args: &[&str], env: &[(String, String)]) -> anyhow::Result<()> {
    let status = std::process::Command::new(tool)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(std::process::Stdio::null())
        .status()
        .with_context(|| format!("{tool} is not installed; it is needed for backups"))?;
    if !status.success() {
        bail!("{tool} failed with {status}");
    }
    Ok(())
}

pub fn backups_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    name.starts_with(PREFIX) && (name.ends_with(".mbk") || name.ends_with(".dump"))
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

pub fn taken_at(path: &Path) -> Option<DateTime<Utc>> {
    let stem = path.file_stem()?.to_str()?.strip_prefix(PREFIX)?;
    NaiveDateTime::parse_from_str(stem, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|n| Utc.from_utc_datetime(&n))
}

pub fn prune(dir: &Path, keep_days: i64, now: DateTime<Utc>) -> anyhow::Result<usize> {
    let files = backups_in(dir);
    let cutoff = now - chrono::Duration::days(keep_days);
    let mut removed = 0;
    for path in files.iter().take(files.len().saturating_sub(1)) {
        if taken_at(path).is_some_and(|t| t < cutoff) {
            std::fs::remove_file(path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub async fn backup(
    pool: &PgPool,
    database_url: &str,
    dir: &Path,
    key: Option<[u8; 32]>,
    keep_days: Option<i64>,
    now: DateTime<Utc>,
) -> anyhow::Result<Value> {
    std::fs::create_dir_all(dir)?;
    let name = format!(
        "{PREFIX}{}{}",
        now.format("%Y%m%dT%H%M%SZ"),
        if key.is_some() { ".mbk" } else { ".dump" }
    );
    let work = dir.join(format!(".work-{}", Uuid::new_v4()));
    std::fs::create_dir(&work)?;
    let result = (|| -> anyhow::Result<u64> {
        let raw = work.join("dump");
        run_tool(
            "pg_dump",
            &[
                "--format=custom",
                "--no-owner",
                "--file",
                raw.to_str().unwrap_or_default(),
            ],
            &pg_env(database_url)?,
        )?;
        let staged = work.join(&name);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)?;
        let mut input = std::fs::File::open(&raw)?;
        match key {
            Some(k) => encrypt_stream(&mut input, &mut out, &k)?,
            None => {
                std::io::copy(&mut input, &mut out)?;
            }
        }
        out.sync_all()?;
        std::fs::rename(&staged, dir.join(&name))?;
        Ok(std::fs::metadata(dir.join(&name))?.len())
    })();
    let _ = std::fs::remove_dir_all(&work);
    let bytes = result?;
    let pruned = match keep_days {
        Some(days) => prune(dir, days, now)?,
        None => 0,
    };
    record(
        pool,
        "backup",
        "done",
        &format!("bytes:{bytes} pruned:{pruned}"),
    )
    .await?;
    Ok(json!({
        "schema": "backup-run.v1",
        "system": "pycustomerhub",
        "file": name,
        "bytes": bytes,
        "encrypted": key.is_some(),
        "pruned": pruned,
        "at": now,
    }))
}

/// Replace the database with a backup, bring its schema up to date, then
/// re-apply every erasure tombstone the replaced database held.
pub async fn restore(
    pool: &PgPool,
    database_url: &str,
    file: &Path,
    key: Option<[u8; 32]>,
) -> anyhow::Result<Value> {
    let tombstones: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT tenant_id, namespace, value_hash, request_id FROM erased_identities",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let encrypted = file.extension().and_then(|e| e.to_str()) == Some("mbk");
    let work = std::env::temp_dir().join(format!("pch-restore-{}", Uuid::new_v4()));
    std::fs::create_dir(&work)?;
    let outcome = (|| -> anyhow::Result<()> {
        let raw = work.join("dump");
        let mut input = std::fs::File::open(file)?;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&raw)?;
        if encrypted {
            let k = match key {
                Some(k) => k,
                None => load_backup_key(None)?,
            };
            decrypt_stream(&mut input, &mut out, &k)?;
        } else {
            std::io::copy(&mut input, &mut out)?;
        }
        let env = pg_env(database_url)?;
        let db = env
            .iter()
            .find(|(k, _)| k == "PGDATABASE")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        run_tool(
            "pg_restore",
            &[
                "--clean",
                "--if-exists",
                "--no-owner",
                "--single-transaction",
                "--dbname",
                &db,
                raw.to_str().unwrap_or_default(),
            ],
            &env,
        )
    })();
    let _ = std::fs::remove_dir_all(&work);
    outcome?;
    // Pooled connections cache statements against the replaced tables;
    // finish on fresh connections.
    let pool = &PgPoolOptions::new()
        .max_connections(2)
        .connect(database_url)
        .await?;
    sqlx::migrate!("../../migrations").run(pool).await?;
    ensure_tables(pool).await?;
    let replay = replay_erasures(pool, &tombstones).await?;
    record(
        pool,
        "restore",
        "done",
        &format!("tombstones:{} erased:{}", tombstones.len(), replay),
    )
    .await?;
    Ok(json!({
        "schema": "restore-run.v1",
        "system": "pycustomerhub",
        "file": file.file_name().and_then(|n| n.to_str()),
        "encrypted": encrypted,
        "tombstones": tombstones.len(),
        "profiles_erased": replay,
    }))
}

pub async fn replay_erasures(
    pool: &PgPool,
    tombstones: &[(Uuid, String, String, String)],
) -> anyhow::Result<usize> {
    for (tenant, namespace, hash, request) in tombstones {
        sqlx::query(
            "INSERT INTO erased_identities (tenant_id, namespace, value_hash, request_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(namespace)
        .bind(hash)
        .bind(request)
        .execute(pool)
        .await?;
    }
    let mut total = 0;
    for (tenant, profiles) in resurfaced(pool).await? {
        total += profiles.len();
        crate::dsr::erase_profiles(pool, tenant, "restore-replay", &profiles).await?;
    }
    Ok(total)
}

/// Profiles holding an identity that matches an erasure tombstone.
pub async fn resurfaced(pool: &PgPool) -> anyhow::Result<BTreeMap<Uuid, Vec<Uuid>>> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT n.tenant_id, n.profile_id FROM identity_nodes n
           JOIN erased_identities e USING (tenant_id, namespace, value_hash)",
    )
    .fetch_all(pool)
    .await?;
    let mut out: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for (tenant, profile) in rows {
        out.entry(tenant).or_default().push(profile);
    }
    Ok(out)
}

// ---------------------------------------------------------- configuration

pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase().replace(['-', '_'], "");
    [
        "password",
        "passwd",
        "secret",
        "token",
        "apikey",
        "accesskey",
        "privatekey",
        "credential",
        "authorization",
    ]
    .iter()
    .any(|s| k.ends_with(s))
}

pub fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let out = if is_secret_key(k) && matches!(v, Value::String(s) if !s.is_empty())
                    {
                        Value::String(REDACTED.into())
                    } else {
                        redact(v)
                    };
                    (k.clone(), out)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

/// Resolve `<redacted>` from the stored value and `<field>_env` from the
/// environment.
pub fn merge_secrets(new: &Value, old: Option<&Value>, at: &str) -> anyhow::Result<Value> {
    match new {
        Value::Object(map) => {
            let old_map = old.and_then(Value::as_object);
            let mut out = Map::new();
            for (k, v) in map {
                if let (Some(field), Value::String(var)) = (k.strip_suffix("_env"), v) {
                    if is_secret_key(field) {
                        let value = std::env::var(var).map_err(|_| {
                            anyhow!("{at}.{k}: environment variable {var} is not set")
                        })?;
                        out.insert(field.to_string(), Value::String(value));
                        continue;
                    }
                }
                if v.as_str() == Some(REDACTED) {
                    let stored = old_map
                        .and_then(|m| m.get(k))
                        .filter(|s| s.as_str() != Some(REDACTED))
                        .ok_or_else(|| anyhow!("{at}.{k}: redacted and not stored; set {k}_env"))?;
                    out.insert(k.clone(), stored.clone());
                    continue;
                }
                out.insert(
                    k.clone(),
                    merge_secrets(v, old_map.and_then(|m| m.get(k)), &format!("{at}.{k}"))?,
                );
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let old_items = old.and_then(Value::as_array);
            Ok(Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(n, v)| {
                        merge_secrets(v, old_items.and_then(|o| o.get(n)), &format!("{at}[{n}]"))
                    })
                    .collect::<anyhow::Result<_>>()?,
            ))
        }
        other => Ok(other.clone()),
    }
}

pub async fn config_export(pool: &PgPool) -> anyhow::Result<Value> {
    let mut tables = Map::new();
    for table in CONFIG_TABLES {
        let rows: Vec<Value> =
            sqlx::query_scalar(&format!("SELECT to_jsonb(t) FROM {table} t ORDER BY id"))
                .fetch_all(pool)
                .await?;
        tables.insert(
            (*table).into(),
            Value::Array(rows.iter().map(redact).collect()),
        );
    }
    Ok(json!({
        "schema": CONFIG_SCHEMA,
        "exported_at": Utc::now(),
        "note": "Configuration only: no profiles, identities or events. Secrets are <redacted>; on import a redacted \
                 value keeps the stored one and <field>_env: NAME reads it from the environment.",
        "tables": tables,
    }))
}

async fn columns(pool: &PgPool, table: &str) -> anyhow::Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
          WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(pool)
    .await?)
}

pub async fn config_import(pool: &PgPool, doc: &Value, dry_run: bool) -> anyhow::Result<Value> {
    if doc.get("schema").and_then(Value::as_str) != Some(CONFIG_SCHEMA) {
        bail!("expected schema {CONFIG_SCHEMA}");
    }
    let tables = doc
        .get("tables")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for name in tables.keys() {
        if !CONFIG_TABLES.contains(&name.as_str()) {
            bail!("unknown config table {name:?}");
        }
    }
    let mut counts = Map::new();
    let mut tx = pool.begin().await?;
    for table in CONFIG_TABLES {
        let Some(items) = tables.get(*table).and_then(Value::as_array) else {
            continue;
        };
        let known = columns(pool, table).await?;
        let (mut created, mut updated) = (0u64, 0u64);
        for item in items {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("{table}: every entry needs an id"))?;
            let old: Option<Value> = sqlx::query_scalar(&format!(
                "SELECT to_jsonb(t) FROM {table} t WHERE id::text = $1"
            ))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            let merged = merge_secrets(item, old.as_ref(), &format!("{table}.{id}"))?;
            let present: Vec<&String> = known
                .iter()
                .filter(|c| merged.get(c.as_str()).is_some())
                .collect();
            if let Some(extra) = merged
                .as_object()
                .and_then(|m| m.keys().find(|k| !known.contains(k)))
            {
                bail!("{table}.{id}: unknown column {extra:?}");
            }
            let cols = present
                .iter()
                .map(|c| format!("\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let sets = present
                .iter()
                .filter(|c| c.as_str() != "id")
                .map(|c| format!("\"{c}\" = EXCLUDED.\"{c}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let conflict = if sets.is_empty() {
                "DO NOTHING".to_string()
            } else {
                format!("DO UPDATE SET {sets}")
            };
            let sql = format!(
                "INSERT INTO {table} ({cols}) SELECT {cols} FROM jsonb_populate_record(NULL::{table}, $1)
                 ON CONFLICT (id) {conflict} RETURNING (xmax = 0)"
            );
            let inserted: Option<bool> = sqlx::query_scalar(&sql)
                .bind(&merged)
                .fetch_optional(&mut *tx)
                .await?;
            if inserted.unwrap_or(false) {
                created += 1;
            } else {
                updated += 1;
            }
        }
        counts.insert(
            (*table).into(),
            json!({"created": created, "updated": updated}),
        );
    }
    if dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
        record(
            pool,
            "config-import",
            "done",
            &Value::Object(counts.clone()).to_string(),
        )
        .await?;
    }
    Ok(json!({"schema": "config-import.v1", "dry_run": dry_run, "tables": counts}))
}

// ---------------------------------------------------------- privacy check

pub struct CheckOptions {
    pub backup_dir: Option<PathBuf>,
    pub backup_max_age_hours: i64,
    pub backup_keep_days: Option<i64>,
    pub plan: Option<crate::retention::Plan>,
}

pub async fn privacy_check(
    pool: &PgPool,
    opts: &CheckOptions,
    now: DateTime<Utc>,
) -> anyhow::Result<Value> {
    let mut checks: Vec<Value> = Vec::new();
    let mut add = |id: &str, status: &str, count: i64, detail: &str| {
        checks.push(json!({"id": id, "status": status, "count": count, "detail": detail}));
    };

    let back: i64 = resurfaced(pool)
        .await?
        .values()
        .map(|v| v.len() as i64)
        .sum();
    add(
        "erased_people_absent",
        if back > 0 { "fail" } else { "pass" },
        back,
        "profiles holding an identity that matches an erasure tombstone",
    );

    let overdue: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM (
            SELECT DISTINCT ON (tenant_id, request_id) tenant_id, request_id, outcome,
                   MIN(created_at) OVER (PARTITION BY tenant_id, request_id) AS opened
              FROM dsr_task_log ORDER BY tenant_id, request_id, created_at DESC) t
          WHERE outcome = 'pending' AND opened < $1",
    )
    .bind(now - chrono::Duration::days(30))
    .fetch_one(pool)
    .await?;
    add(
        "dsr_within_deadline",
        if overdue > 0 { "fail" } else { "pass" },
        overdue,
        "requests pending longer than 30 days",
    );

    let after_restriction: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM activation_log a JOIN processing_restrictions r
                   ON r.tenant_id = a.tenant_id AND r.profile_id = a.profile_id
                  WHERE a.status = 'sent' AND a.created_at > r.created_at
                    AND r.scope IN ('all', 'direct_marketing'))
              + (SELECT COUNT(*) FROM messages_sent m JOIN processing_restrictions r
                   ON r.tenant_id = m.tenant_id AND r.profile_id = m.profile_id
                  WHERE m.created_at > r.created_at AND r.scope IN ('all', 'direct_marketing'))",
    )
    .fetch_one(pool)
    .await?;
    add(
        "restricted_not_activated",
        if after_restriction > 0 {
            "fail"
        } else {
            "pass"
        },
        after_restriction,
        "activations or messages sent to restricted profiles after the restriction",
    );

    match &opts.plan {
        Some(plan) => {
            let due: i64 = crate::retention::apply(pool, plan, true)
                .await?
                .iter()
                .map(|r| r.rows)
                .sum();
            add(
                "retention_applied",
                if due > 0 { "warn" } else { "pass" },
                due,
                "rows past their retention cutoff",
            );
        }
        None => add("retention_applied", "skip", 0, "no retention plan given"),
    }

    match &opts.backup_dir {
        Some(dir) => {
            let files = backups_in(dir);
            match files.last().and_then(|f| taken_at(f)) {
                None => add("backup_recent", "fail", 0, "no backups found"),
                Some(t) => {
                    let age = (now - t).num_hours();
                    add(
                        "backup_recent",
                        if age <= opts.backup_max_age_hours {
                            "pass"
                        } else {
                            "fail"
                        },
                        age,
                        "hours since the newest backup",
                    );
                }
            }
            let plain = files
                .iter()
                .filter(|f| f.extension().and_then(|e| e.to_str()) == Some("dump"))
                .count() as i64;
            add(
                "backup_encrypted",
                if plain > 0 { "fail" } else { "pass" },
                plain,
                "unencrypted backup files",
            );
            if let Some(days) = opts.backup_keep_days {
                let cutoff = now - chrono::Duration::days(days);
                let stale = files
                    .iter()
                    .take(files.len().saturating_sub(1))
                    .filter(|f| taken_at(f).is_some_and(|t| t < cutoff))
                    .count() as i64;
                add(
                    "backup_retention",
                    if stale > 0 { "warn" } else { "pass" },
                    stale,
                    "backups older than the keep period",
                );
            }
        }
        None => add("backup_recent", "skip", 0, "no backup directory given"),
    }

    let worst = |s: &str| checks.iter().any(|c| c["status"] == s);
    let status = if worst("fail") {
        "fail"
    } else if worst("warn") {
        "warn"
    } else {
        "pass"
    };
    let summary = checks
        .iter()
        .map(|c| {
            format!(
                "{}:{}",
                c["id"].as_str().unwrap_or(""),
                c["status"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    record(pool, "privacy-check", status, &summary).await?;
    Ok(json!({
        "schema": "privacy-check.v1",
        "system": "pycustomerhub",
        "status": status,
        "checks": checks,
        "at": now,
        "note": "Measurements of this deployment's data. Not a statement of GDPR compliance.",
    }))
}

// ------------------------------------------------------------- scheduler

#[derive(Debug, Clone)]
pub struct Job {
    pub name: String,
    pub run: String,
    pub every: chrono::Duration,
    pub at: Option<NaiveTime>,
    pub with: Map<String, Value>,
}

pub const JOB_KINDS: &[&str] = &[
    "backup",
    "retention",
    "config-export",
    "privacy-check",
    "command",
];

pub fn parse_every(text: &str) -> anyhow::Result<chrono::Duration> {
    let text = text.trim();
    let (num, unit) = text.split_at(text.len().saturating_sub(1));
    let n: i64 =
        num.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
            anyhow!("every: expected a positive number and s/m/h/d, got {text:?}")
        })?;
    Ok(match unit {
        "s" => chrono::Duration::seconds(n),
        "m" => chrono::Duration::minutes(n),
        "h" => chrono::Duration::hours(n),
        "d" => chrono::Duration::days(n),
        _ => bail!("every: expected a positive number and s/m/h/d, got {text:?}"),
    })
}

pub fn load_schedule(doc: &Value) -> anyhow::Result<Vec<Job>> {
    if doc.get("schema").and_then(Value::as_str) != Some(SCHEDULE_SCHEMA) {
        bail!("expected schema {SCHEDULE_SCHEMA}");
    }
    let mut jobs: Vec<Job> = Vec::new();
    for job in doc
        .get("jobs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let name = job
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let run = job
            .get("run")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() || jobs.iter().any(|j| j.name == name) {
            bail!("every job needs a unique name");
        }
        if !JOB_KINDS.contains(&run.as_str()) {
            bail!("{name}: run must be one of {JOB_KINDS:?}");
        }
        let every = parse_every(job.get("every").and_then(Value::as_str).unwrap_or("24h"))?;
        let at = match job.get("at").and_then(Value::as_str) {
            Some(t) => {
                let parsed = NaiveTime::parse_from_str(t, "%H:%M")
                    .map_err(|_| anyhow!("{name}: at needs HH:MM (UTC)"))?;
                if every.num_seconds() % 86_400 != 0 {
                    bail!("{name}: at needs every in whole days");
                }
                Some(parsed)
            }
            None => None,
        };
        let with = job
            .get("with")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        jobs.push(Job {
            name,
            run,
            every,
            at,
            with,
        });
    }
    Ok(jobs)
}

pub fn next_due(job: &Job, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
    let Some(last) = last else { return now };
    let due = last + job.every;
    match job.at {
        Some(at) => Utc.from_utc_datetime(&due.date_naive().and_time(at)),
        None => due,
    }
}

async fn last_run(pool: &PgPool, name: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT max(at) FROM ops_runs WHERE job = $1")
            .bind(format!("schedule:{name}"))
            .fetch_one(pool)
            .await?,
    )
}

fn opt_str<'a>(with: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    with.get(key).and_then(Value::as_str)
}

/// A plan file, or `targets` (one file or a list) plus `policy` run through
/// `pyprivacycore retention-plan` and merged.
pub fn plan_from(with: &Map<String, Value>) -> anyhow::Result<Option<crate::retention::Plan>> {
    if let Some(path) = opt_str(with, "plan") {
        return Ok(Some(serde_json::from_str(&std::fs::read_to_string(path)?)?));
    }
    let targets: Vec<String> = match with.get("targets") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => return Ok(None),
    };
    let Some(policy) = opt_str(with, "policy") else {
        return Ok(None);
    };
    let mut items = Vec::new();
    for t in targets {
        let out = std::process::Command::new("pyprivacycore")
            .args(["retention-plan", &t, "--retention", policy])
            .output()
            .context("pyprivacycore is not installed")?;
        if !matches!(out.status.code(), Some(0) | Some(3)) {
            bail!("pyprivacycore retention-plan failed for {t}");
        }
        let plan: Value = serde_json::from_slice(&out.stdout)?;
        items.extend(
            plan.get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
    }
    let merged = json!({"schema": crate::retention::PLAN_SCHEMA, "repository": "PyCustomerHub", "items": items});
    Ok(Some(serde_json::from_value(merged)?))
}

pub struct OpsContext {
    pub pool: PgPool,
    pub database_url: String,
}

async fn run_kind(ctx: &OpsContext, job: &Job) -> anyhow::Result<Value> {
    let with = &job.with;
    match job.run.as_str() {
        "backup" => {
            let key = if with.get("unencrypted").and_then(Value::as_bool) == Some(true) {
                None
            } else {
                Some(load_backup_key(None)?)
            };
            backup(
                &ctx.pool,
                &ctx.database_url,
                Path::new(opt_str(with, "dir").unwrap_or("backups")),
                key,
                with.get("keep_days").and_then(Value::as_i64),
                Utc::now(),
            )
            .await
        }
        "retention" => {
            let plan = plan_from(with)?
                .ok_or_else(|| anyhow!("retention: give plan, or targets and policy"))?;
            let dry = with
                .get("dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let results = crate::retention::apply(&ctx.pool, &plan, dry).await?;
            Ok(json!({"rows": results.iter().map(|r| r.rows).sum::<i64>()}))
        }
        "config-export" => {
            let doc = config_export(&ctx.pool).await?;
            let out = PathBuf::from(opt_str(with, "out").unwrap_or("pycustomerhub-config.yaml"));
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&out)?;
            f.write_all(serde_yaml::to_string(&doc)?.as_bytes())?;
            Ok(json!({"file": out}))
        }
        "privacy-check" => {
            let opts = CheckOptions {
                backup_dir: opt_str(with, "backup_dir").map(PathBuf::from),
                backup_max_age_hours: with
                    .get("backup_max_age_hours")
                    .and_then(Value::as_i64)
                    .unwrap_or(36),
                backup_keep_days: with.get("backup_keep_days").and_then(Value::as_i64),
                plan: plan_from(with)?,
            };
            privacy_check(&ctx.pool, &opts, Utc::now()).await
        }
        "command" => {
            let argv: Vec<String> = with
                .get("argv")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .filter(|a: &Vec<String>| !a.is_empty())
                .ok_or_else(|| anyhow!("command: with.argv must be a non-empty list"))?;
            let timeout = with.get("timeout").and_then(Value::as_u64).unwrap_or(3600);
            let child = tokio::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            let status = tokio::time::timeout(Duration::from_secs(timeout), child)
                .await
                .map_err(|_| anyhow!("timed out"))??;
            if !status.success() {
                bail!("exit {}", status.code().unwrap_or(-1));
            }
            Ok(json!({"exit": 0}))
        }
        other => bail!("unknown job kind {other}"),
    }
}

pub async fn run_job(ctx: &OpsContext, job: &Job) -> anyhow::Result<Value> {
    let started = std::time::Instant::now();
    let (outcome, result, detail) = match run_kind(ctx, job).await {
        Ok(result) => {
            let outcome = if job.run == "privacy-check" {
                result["status"].as_str().unwrap_or("done").to_string()
            } else {
                "done".to_string()
            };
            (
                outcome,
                result,
                format!("seconds:{:.1}", started.elapsed().as_secs_f64()),
            )
        }
        Err(e) => (
            "failed".to_string(),
            json!({"error": "failed"}),
            format!("{e:#}"),
        ),
    };
    record(
        &ctx.pool,
        &format!("schedule:{}", job.name),
        &outcome,
        &detail,
    )
    .await?;
    Ok(json!({"job": job.name, "run": job.run, "outcome": outcome, "result": result}))
}

pub async fn run_due(
    ctx: &OpsContext,
    jobs: &[Job],
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    for job in jobs {
        if next_due(job, last_run(&ctx.pool, &job.name).await?, now) <= now {
            out.push(run_job(ctx, job).await?);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------- CLI

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn positional(args: &[String], with_values: &[&str]) -> Option<String> {
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if with_values.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if !a.starts_with("--") {
            return Some(a.clone());
        }
    }
    None
}

fn read_yaml(path: &str) -> anyhow::Result<Value> {
    Ok(serde_yaml::from_str(&std::fs::read_to_string(path)?)?)
}

fn print(v: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// Dispatch `api <command> ...`; the exit code is returned.
pub async fn run(
    pool: &PgPool,
    database_url: &str,
    command: &str,
    args: &[String],
) -> anyhow::Result<i32> {
    ensure_tables(pool).await?;
    let ctx = OpsContext {
        pool: pool.clone(),
        database_url: database_url.to_string(),
    };
    match command {
        "backup" => {
            let key = if flag(args, "--unencrypted") {
                None
            } else {
                Some(load_backup_key(None)?)
            };
            let keep = value(args, "--keep-days").map(str::parse).transpose()?;
            print(
                &backup(
                    pool,
                    database_url,
                    Path::new(value(args, "--dir").unwrap_or("backups")),
                    key,
                    keep,
                    Utc::now(),
                )
                .await?,
            )?;
        }
        "restore" => {
            let file =
                positional(args, &[]).ok_or_else(|| anyhow!("restore needs a backup file"))?;
            if !flag(args, "--yes") {
                eprintln!("error: restore replaces the current database; pass --yes");
                return Ok(2);
            }
            print(&restore(pool, database_url, Path::new(&file), None).await?)?;
        }
        "config-export" => {
            let text = serde_yaml::to_string(&config_export(pool).await?)?;
            match value(args, "--out") {
                Some(path) => {
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(path)?;
                    f.write_all(text.as_bytes())?;
                }
                None => print!("{text}"),
            }
        }
        "config-import" => {
            let file =
                positional(args, &[]).ok_or_else(|| anyhow!("config-import needs a YAML file"))?;
            print(&config_import(pool, &read_yaml(&file)?, flag(args, "--dry-run")).await?)?;
        }
        "privacy-check" => {
            let mut with = Map::new();
            if let Some(p) = value(args, "--plan") {
                with.insert("plan".into(), json!(p));
            }
            let opts = CheckOptions {
                backup_dir: value(args, "--backup-dir").map(PathBuf::from),
                backup_max_age_hours: value(args, "--backup-max-age-hours")
                    .map(str::parse)
                    .transpose()?
                    .unwrap_or(36),
                backup_keep_days: value(args, "--backup-keep-days")
                    .map(str::parse)
                    .transpose()?,
                plan: plan_from(&with)?,
            };
            let report = privacy_check(pool, &opts, Utc::now()).await?;
            print(&report)?;
            return Ok(if report["status"] == "fail" { 1 } else { 0 });
        }
        "schedule" => {
            let file = positional(args, &["--run"])
                .ok_or_else(|| anyhow!("schedule needs a YAML file"))?;
            let jobs = load_schedule(&read_yaml(&file)?)?;
            if let Some(name) = value(args, "--run") {
                let job = jobs
                    .iter()
                    .find(|j| j.name == name)
                    .ok_or_else(|| anyhow!("no job named {name}"))?;
                print(&json!([run_job(&ctx, job).await?]))?;
            } else if flag(args, "--once") {
                print(&Value::Array(run_due(&ctx, &jobs, Utc::now()).await?))?;
            } else {
                loop {
                    for line in run_due(&ctx, &jobs, Utc::now()).await? {
                        eprintln!(
                            "{}",
                            json!({"job": line["job"], "outcome": line["outcome"]})
                        );
                    }
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        }
        other => bail!("unknown command {other}"),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7u8; 32];

    fn roundtrip(data: &[u8]) -> Vec<u8> {
        let mut sealed = Vec::new();
        encrypt_stream(&mut &data[..], &mut sealed, &KEY).unwrap();
        let mut out = Vec::new();
        decrypt_stream(&mut &sealed[..], &mut out, &KEY).unwrap();
        out
    }

    #[test]
    fn encryption_round_trips_and_detects_tampering() {
        for data in [
            vec![],
            vec![1u8; 10],
            vec![9u8; CHUNK],
            vec![3u8; CHUNK * 2 + 5],
        ] {
            assert_eq!(roundtrip(&data), data);
        }
        let mut sealed = Vec::new();
        encrypt_stream(&mut &vec![5u8; CHUNK + 10][..], &mut sealed, &KEY).unwrap();
        // Truncated after the first (non-final) chunk.
        let first = 4 + 4 + 12 + CHUNK + 16;
        assert!(decrypt_stream(&mut &sealed[..first], &mut Vec::new(), &KEY).is_err());
        let mut flipped = sealed.clone();
        flipped[30] ^= 1;
        assert!(decrypt_stream(&mut &flipped[..], &mut Vec::new(), &KEY).is_err());
        assert!(decrypt_stream(&mut &sealed[..], &mut Vec::new(), &[1u8; 32]).is_err());
    }

    #[test]
    fn backup_key_must_be_32_bytes() {
        let good = base64::engine::general_purpose::STANDARD.encode(KEY);
        assert_eq!(load_backup_key(Some(&good)).unwrap(), KEY);
        let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0xfbu8; 32]);
        assert_eq!(load_backup_key(Some(&url_safe)).unwrap(), [0xfbu8; 32]);
        assert!(load_backup_key(Some("c2hvcnQ=")).is_err());
        assert!(load_backup_key(Some("")).is_err());
    }

    #[test]
    fn pg_env_keeps_the_password_off_the_command_line() {
        let env = pg_env("postgres://u%40x:p%2Fw@db:5433/hub?sslmode=require").unwrap();
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PGHOST"), Some("db"));
        assert_eq!(get("PGPORT"), Some("5433"));
        assert_eq!(get("PGUSER"), Some("u@x"));
        assert_eq!(get("PGPASSWORD"), Some("p/w"));
        assert_eq!(get("PGDATABASE"), Some("hub"));
        assert_eq!(get("PGSSLMODE"), Some("require"));
    }

    #[test]
    fn secrets_are_redacted_and_resolved() {
        let stored = json!({"url": "https://h", "auth": {"api_key": "k1", "token": ""}, "list": [{"password": "p"}]});
        let out = redact(&stored);
        assert_eq!(out["auth"]["api_key"], REDACTED);
        assert_eq!(out["auth"]["token"], "");
        assert_eq!(out["list"][0]["password"], REDACTED);
        assert_eq!(out["url"], "https://h");

        let back = merge_secrets(&out, Some(&stored), "d").unwrap();
        assert_eq!(back["auth"]["api_key"], "k1");
        assert!(merge_secrets(&out, None, "d").is_err());
        std::env::set_var("PCH_TEST_KEY", "k2");
        let via_env = merge_secrets(&json!({"api_key_env": "PCH_TEST_KEY"}), None, "d").unwrap();
        assert_eq!(via_env, json!({"api_key": "k2"}));
        assert!(merge_secrets(&json!({"api_key_env": "PCH_TEST_MISSING"}), None, "d").is_err());
    }

    #[test]
    fn schedule_validation_and_due_times() {
        let doc = json!({"schema": SCHEDULE_SCHEMA, "jobs": [
            {"name": "nightly", "run": "backup", "every": "1d", "at": "02:00"},
            {"name": "hourly", "run": "privacy-check", "every": "1h"}
        ]});
        let jobs = load_schedule(&doc).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 2, 0, 0).unwrap();
        assert_eq!(next_due(&jobs[0], None, now), now);
        let ran = Utc.with_ymd_and_hms(2026, 12, 9, 5, 0, 0).unwrap();
        assert_eq!(
            next_due(&jobs[0], Some(ran), now),
            Utc.with_ymd_and_hms(2026, 12, 10, 2, 0, 0).unwrap()
        );
        assert_eq!(
            next_due(&jobs[1], Some(now), now),
            now + chrono::Duration::hours(1)
        );
        for bad in [
            json!({"name": "x", "run": "rm"}),
            json!({"name": "x", "run": "backup", "every": "5"}),
            json!({"name": "x", "run": "backup", "every": "1h", "at": "02:00"}),
        ] {
            assert!(load_schedule(&json!({"schema": SCHEDULE_SCHEMA, "jobs": [bad]})).is_err());
        }
    }

    #[test]
    fn prune_keeps_the_newest_backup() {
        let dir = std::env::temp_dir().join(format!("pch-prune-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for stamp in ["20261101T000000Z", "20261120T000000Z", "20261208T000000Z"] {
            std::fs::write(dir.join(format!("{PREFIX}{stamp}.mbk")), b"x").unwrap();
        }
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 0, 0, 0).unwrap();
        assert_eq!(prune(&dir, 14, now).unwrap(), 2);
        assert_eq!(backups_in(&dir).len(), 1);
        assert_eq!(prune(&dir, 0, now + chrono::Duration::days(99)).unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
