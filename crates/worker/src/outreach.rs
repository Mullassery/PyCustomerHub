//! Tells PyOutreach about resolved events, merges and erasures. Triggers
//! queue each notice in `outreach_outbox` (migration 0024); this sends and
//! deletes them. Audience changes are not sent here: PyReverseETL carries
//! them (migration 0025). See docs/PYOUTREACH.md.
//!
//! A notice can arrive twice, if the answer is lost. PyOutreach ignores the
//! second one.

use std::time::Duration;

use anyhow::{bail, Context};
use sqlx::PgPool;
use uuid::Uuid;

use pch_connectors::webhook_signature;

const BATCH: i64 = 50;
/// How long a batch is this worker's alone. Longer than sending all of it
/// can take.
const LEASE_SECS: f64 = 600.0;

pub struct Outreach {
    http: reqwest::Client,
    url: String,
    secret: String,
}

/// Whether the triggers queue notices. Off, nothing piles up.
pub async fn set_enabled(pool: &PgPool, enabled: bool) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE outreach_settings SET enabled = $1 WHERE enabled <> $1")
        .bind(enabled)
        .execute(pool)
        .await?;
    Ok(())
}

impl Outreach {
    /// `None` when `PCH_OUTREACH_URL` is unset.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let Some(url) = var("PCH_OUTREACH_URL") else {
            return Ok(None);
        };
        let secret = var("PCH_OUTREACH_SECRET")
            .context("PCH_OUTREACH_URL is set, so PCH_OUTREACH_SECRET is needed to sign")?;
        Ok(Some(Self::new(&url, secret)?))
    }

    pub fn new(url: &str, secret: String) -> anyhow::Result<Self> {
        if !url.starts_with("https://") && !url.starts_with("http://") {
            bail!("PCH_OUTREACH_URL must start with https:// or http://");
        }
        Ok(Self {
            // The address comes from the operator, not a tenant, and is often
            // on a private network, so the outbound guard does not apply.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            url: format!(
                "{}/v1/webhooks/pycustomerhub",
                url.trim().trim_end_matches('/')
            ),
            secret,
        })
    }

    pub async fn run(self, pool: PgPool) {
        loop {
            match self.send_due(&pool).await {
                Ok(n) if n == BATCH as usize => {}
                Ok(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                Err(e) => {
                    tracing::error!("could not read the PyOutreach queue: {e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    /// Sends one batch, oldest first, and returns how many it tried.
    pub async fn send_due(&self, pool: &PgPool) -> Result<usize, sqlx::Error> {
        let mut due: Vec<(i64, Uuid, serde_json::Value, i32)> = sqlx::query_as(
            "UPDATE outreach_outbox SET next_attempt_at = now() + make_interval(secs => $2), attempts = attempts + 1
              WHERE id IN (SELECT id FROM outreach_outbox
                            WHERE failed_at IS NULL AND next_attempt_at <= now()
                            ORDER BY seq LIMIT $1 FOR UPDATE SKIP LOCKED)
              RETURNING seq, id, message, attempts",
        )
        .bind(BATCH)
        .bind(LEASE_SECS)
        .fetch_all(pool)
        .await?;
        due.sort_by_key(|(seq, ..)| *seq);
        for (_, id, message, attempts) in &due {
            let (error, for_good) = match self.send(*id, message).await {
                Ok(()) => {
                    sqlx::query("DELETE FROM outreach_outbox WHERE id = $1")
                        .bind(id)
                        .execute(pool)
                        .await?;
                    continue;
                }
                Err(e) => e,
            };
            tracing::warn!(notice = %id, attempts, for_good, "PyOutreach did not accept a notice: {error}");
            sqlx::query(
                "UPDATE outreach_outbox SET last_error = $2, failed_at = CASE WHEN $3 THEN now() END,
                        next_attempt_at = now() + make_interval(secs => $4) WHERE id = $1",
            )
            .bind(id)
            .bind(error)
            .bind(for_good)
            .bind(f64::from(1 << (*attempts).clamp(1, 8)))
            .execute(pool)
            .await?;
        }
        Ok(due.len())
    }

    /// The error, and whether trying again is pointless.
    async fn send(&self, id: Uuid, message: &serde_json::Value) -> Result<(), (String, bool)> {
        let body = serde_json::to_vec(message).expect("JSON always serializes");
        let timestamp = chrono::Utc::now().timestamp();
        let signature = webhook_signature(&self.secret, &id.to_string(), timestamp, &body);
        let response = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("x-pch-delivery", id.to_string())
            .header("x-pch-timestamp", timestamp.to_string())
            .header("x-pch-signature", format!("sha256={signature}"))
            .header("x-pch-signature-version", "v1")
            .body(body)
            .send()
            .await
            .map_err(|e| (e.without_url().to_string(), false))?;
        match response.status().as_u16() {
            // 410: that person was erased there.
            200..=299 | 410 => Ok(()),
            s => Err((format!("HTTP {s}"), matches!(s, 400 | 413 | 422))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    /// Header lines, and the body.
    type Request = (Vec<String>, Vec<u8>);

    /// Answers each request with the next status, and returns what it got.
    fn receiver(statuses: Vec<u16>) -> (String, std::thread::JoinHandle<Vec<Request>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            statuses
                .into_iter()
                .map(|status| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut head = Vec::new();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        head.push(line.trim().to_string());
                    }
                    let length = header(&head, "content-length").parse().unwrap();
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    (head, body)
                })
                .collect()
        });
        (url, handle)
    }

    fn header(head: &[String], name: &str) -> String {
        head.iter()
            .filter_map(|l| l.split_once(": "))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    }

    /// One test, because the switch and the queue are shared. Skipped unless
    /// PCH_TEST_DATABASE_URL points at a database with `migrations/` applied.
    #[tokio::test]
    async fn notices_are_queued_signed_retried_and_removed() {
        let Ok(database) = std::env::var("PCH_TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database).await.unwrap();
        sqlx::query("DELETE FROM outreach_outbox")
            .execute(&pool)
            .await
            .unwrap();
        let (tenant, profile, old, audience) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let change = || async {
            for sql in [
                "INSERT INTO events (id, tenant_id, event_type, schema_name, schema_version, identity, context, data, profile_id, occurred_at)
                 SELECT gen_random_uuid(), $1, 'order.placed', 's', '1', '[{\"value\": \"private\"}]', '{}', '{\"total\": 5}', $2, now() WHERE $3 <> $4",
                "INSERT INTO audience_membership_events (id, tenant_id, audience_id, profile_id, kind) SELECT gen_random_uuid(), $1, $4, $2, 'entered' WHERE $3 <> $4",
                "INSERT INTO identity_audit (id, tenant_id, kind, profile_id, previous_profile_id, source) SELECT gen_random_uuid(), $1, 'merged', $2, $3, 't' WHERE $3 <> $4",
                "INSERT INTO identity_audit (id, tenant_id, kind, profile_id, previous_profile_id, source) SELECT gen_random_uuid(), $1, 'split', $2, $3, 't' WHERE $3 <> $4",
            ] {
                sqlx::query(sql).bind(tenant).bind(profile).bind(old).bind(audience).execute(&pool).await.unwrap();
            }
        };
        let waiting = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM outreach_outbox")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let make_due = || async {
            sqlx::query("UPDATE outreach_outbox SET next_attempt_at = now()")
                .execute(&pool)
                .await
                .unwrap();
        };

        set_enabled(&pool, false).await.unwrap();
        change().await;
        assert_eq!(waiting().await, 0, "nothing piles up when not connected");

        set_enabled(&pool, true).await.unwrap();
        change().await;
        assert_eq!(
            waiting().await,
            2,
            "a split is not a notice, and audience changes go through PyReverseETL"
        );

        // The first is asked to wait, the second refused for good.
        let (url, got) = receiver(vec![503, 422]);
        let outreach = Outreach::new(&url, "secret".into()).unwrap();
        assert_eq!(outreach.send_due(&pool).await.unwrap(), 2);
        assert_eq!(
            outreach.send_due(&pool).await.unwrap(),
            0,
            "a retry waits its turn"
        );
        let first = got.join().unwrap();
        let bodies: Vec<serde_json::Value> = first
            .iter()
            .map(|(_, b)| serde_json::from_slice(b).unwrap())
            .collect();
        assert_eq!(bodies[0]["type"], "event.resolved");
        assert_eq!(bodies[0]["profile_id"], profile.to_string());
        assert_eq!(bodies[0]["event"]["data"]["total"], 5);
        assert!(!bodies[0].to_string().contains("private"));
        assert_eq!(bodies[1]["type"], "profile.merged");
        assert_eq!(bodies[1]["merged_profile_id"], old.to_string());
        for (head, body) in &first {
            let expected = webhook_signature(
                "secret",
                &header(head, "x-pch-delivery"),
                header(head, "x-pch-timestamp").parse().unwrap(),
                body,
            );
            assert_eq!(
                header(head, "x-pch-signature"),
                format!("sha256={expected}")
            );
        }

        make_due().await;
        let (url, got) = receiver(vec![200]);
        let outreach = Outreach::new(&url, "secret".into()).unwrap();
        assert_eq!(outreach.send_due(&pool).await.unwrap(), 1);
        let again = got.join().unwrap();
        assert_eq!(
            header(&again[0].0, "x-pch-delivery"),
            header(&first[0].0, "x-pch-delivery"),
            "a retry keeps its id"
        );
        let left: Vec<(bool, String)> =
            sqlx::query_as("SELECT failed_at IS NOT NULL, last_error FROM outreach_outbox")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(left, [(true, "HTTP 422".to_string())]);
        set_enabled(&pool, false).await.unwrap();
    }
}
