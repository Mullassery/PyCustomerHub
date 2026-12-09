//! `api retention`: apply a PyPrivacyCore `retention-plan.v1` to
//! PyCustomerHub's logs and event history.
//!
//! The deployment decides the periods; `privacy/retention-targets-*.yaml`
//! list what PyCustomerHub can clean up. Each `DELETE` item removes rows at
//! or before its cutoff across all tenants; `REVIEW` items change nothing.
//! Applied items are logged in `retention_runs` with counts only.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

pub const PLAN_SCHEMA: &str = "retention-plan.v1";

/// target id -> (table, clock column). Must match the targets files.
pub const TARGETS: &[(&str, &str, &str)] = &[
    ("events", "events", "occurred_at"),
    ("dead_letter_events", "dead_letter_events", "created_at"),
    ("activation_log", "activation_log", "created_at"),
    ("messages_sent", "messages_sent", "created_at"),
    ("journey_run_events", "journey_run_events", "created_at"),
    (
        "audience_membership_events",
        "audience_membership_events",
        "created_at",
    ),
    (
        "pyreverseetl_export_staging",
        "pyreverseetl_export_staging",
        "created_at",
    ),
];

#[derive(Debug, Deserialize)]
pub struct Plan {
    pub schema: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub items: Vec<PlanItem>,
}

#[derive(Debug, Deserialize)]
pub struct PlanItem {
    pub target: String,
    pub action: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub cutoff: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ItemResult {
    pub target: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<DateTime<Utc>>,
    pub rows: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn table_for(target: &str) -> Option<(&'static str, &'static str)> {
    TARGETS
        .iter()
        .find(|(id, _, _)| *id == target)
        .map(|(_, table, clock)| (*table, *clock))
}

/// Check the plan before touching anything.
pub fn validate(plan: &Plan) -> Result<(), String> {
    if plan.schema != PLAN_SCHEMA {
        return Err(format!("expected a {PLAN_SCHEMA} document"));
    }
    if let Some(repo) = &plan.repository {
        if repo != "PyCustomerHub" {
            return Err(format!("plan is for {repo:?}, not PyCustomerHub"));
        }
    }
    for item in &plan.items {
        if table_for(&item.target).is_none() {
            return Err(format!("unknown retention target {:?}", item.target));
        }
        match item.action.as_str() {
            "REVIEW" => {}
            "DELETE" if item.cutoff.is_some() => {}
            "DELETE" => return Err(format!("target {}: DELETE needs a cutoff", item.target)),
            other => return Err(format!("target {} does not support {other}", item.target)),
        }
    }
    Ok(())
}

/// Apply a plan. With `dry_run` rows are counted, nothing is changed and
/// nothing is logged.
pub async fn apply(pool: &PgPool, plan: &Plan, dry_run: bool) -> anyhow::Result<Vec<ItemResult>> {
    validate(plan).map_err(anyhow::Error::msg)?;
    let mut results = Vec::new();
    for item in &plan.items {
        let (table, clock) = table_for(&item.target).expect("validated");
        let Some(cutoff) = item.cutoff.filter(|_| item.action == "DELETE") else {
            results.push(ItemResult {
                target: item.target.clone(),
                action: item.action.clone(),
                rule_id: None,
                cutoff: None,
                rows: 0,
                reason: item.reason.clone(),
            });
            continue;
        };
        let rows: i64 = if dry_run {
            sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE {clock} <= $1"))
                .bind(cutoff)
                .fetch_one(pool)
                .await?
        } else {
            let mut tx = pool.begin().await?;
            let n = sqlx::query(&format!("DELETE FROM {table} WHERE {clock} <= $1"))
                .bind(cutoff)
                .execute(&mut *tx)
                .await?
                .rows_affected() as i64;
            sqlx::query(
                "INSERT INTO retention_runs (target, action, rule_id, cutoff, rows_affected)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&item.target)
            .bind(&item.action)
            .bind(&item.rule_id)
            .bind(cutoff)
            .bind(n)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            n
        };
        results.push(ItemResult {
            target: item.target.clone(),
            action: item.action.clone(),
            rule_id: item.rule_id.clone(),
            cutoff: Some(cutoff),
            rows,
            reason: None,
        });
    }
    Ok(results)
}

/// `api retention [--dry-run] [plan.json]` (stdin by default).
pub async fn run(pool: &PgPool, args: &[String]) -> anyhow::Result<()> {
    use std::io::Read;
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let text = match args.iter().find(|a| !a.starts_with("--")) {
        Some(path) => std::fs::read_to_string(path)?,
        None => {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
    };
    let plan: Plan = serde_json::from_str(&text)?;
    if let Err(e) = validate(&plan) {
        eprintln!("error: {e}");
        std::process::exit(2);
    }
    let results = apply(pool, &plan, dry_run).await?;
    let report = serde_json::json!({
        "schema": "retention-run.v1",
        "repository": "PyCustomerHub",
        "dry_run": dry_run,
        "at": Utc::now(),
        "results": results,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(json: &str) -> Plan {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn validate_refuses_bad_plans() {
        assert!(validate(&plan(r#"{"schema":"x"}"#)).is_err());
        assert!(validate(&plan(
            r#"{"schema":"retention-plan.v1","repository":"Squid-CRM"}"#
        ))
        .is_err());
        for item in [
            r#"{"target":"profiles","action":"DELETE","cutoff":"2026-01-01T00:00:00Z"}"#,
            r#"{"target":"events","action":"ANONYMIZE","cutoff":"2026-01-01T00:00:00Z"}"#,
            r#"{"target":"events","action":"DELETE"}"#,
        ] {
            let p = plan(&format!(
                r#"{{"schema":"retention-plan.v1","items":[{item}]}}"#
            ));
            assert!(validate(&p).is_err(), "{item}");
        }
        let ok = plan(
            r#"{"schema":"retention-plan.v1","repository":"PyCustomerHub","items":[
                {"target":"events","action":"DELETE","cutoff":"2026-01-01T00:00:00.5Z"},
                {"target":"messages_sent","action":"REVIEW","reason":"no_matching_rule"}]}"#,
        );
        assert_eq!(validate(&ok), Ok(()));
    }

    #[test]
    fn targets_files_match() {
        let mut ids: Vec<&str> = [
            include_str!("../../../privacy/retention-targets-profiles.yaml"),
            include_str!("../../../privacy/retention-targets-activation.yaml"),
        ]
        .iter()
        .flat_map(|t| t.lines().filter_map(|l| l.trim().strip_prefix("- id: ")))
        .collect();
        let mut want: Vec<&str> = TARGETS.iter().map(|(id, _, _)| *id).collect();
        ids.sort_unstable();
        want.sort_unstable();
        assert_eq!(ids, want);
    }
}
