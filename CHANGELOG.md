# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); this project has not yet cut a versioned
release (still `0.1.0` everywhere), so everything so far lives under `[Unreleased]`. No history is
backfilled here beyond what's independently verifiable from `git log` and `docs/ARCHITECTURE.md` —
see those for the detailed phase-by-phase narrative; this file is intentionally a summary, not a
duplicate.

## [Unreleased]

## [0.9.0] - 2026-12-14

### Removed

- Direct audience notices to PyOutreach. Audience entries and exits reach it
  only through PyReverseETL and the `pyoutreach_audience_changes` view.
  Migration 0025 drops the trigger and the audience notices still queued.
- The journey engine: the `journeys`, `journeys-worker`, `channels` and
  `templates` crates, their routes (`/journeys`, `/journey-runs`, `/channels`,
  `/templates`, `/contact-policies`, `/profiles/{id}/journeys`), UI pages, SDK
  types and tables. PyOutreach replaces it (`docs/PYOUTREACH.md`). **Migration
  0024 stops if any of those tables has data.**

### Added

- `POST /consent/decisions`: may an action be taken for a profile now?
- Signed notices to PyOutreach of events, audience changes, merges and
  erasures, when `PCH_OUTREACH_URL` is set.
- The `pyoutreach_audience_changes` view, for PyReverseETL.

### Fixed

- Restored `migrations/0019_squid_webhook_source.sql` byte for byte. A rename
  had edited its comments, so existing databases failed to start with
  "migration 19 was previously applied but has been modified". Applied
  migrations must not be edited, comments included.

### Changed

- The Squid-CRM webhook route is `POST /v1/squid-crm`; the pre-rename
  `/v1/squid` keeps accepting deliveries from existing webhook configs. The
  handler module is `squid_crm_source`.
- The Squid-CRM webhook reads `x-squid-crm-*` headers and
  `PYCUSTOMERHUB_SQUID_CRM_WORKSPACES`; the older `x-squid-*` headers and
  `PYCUSTOMERHUB_SQUID_WORKSPACES` still work.

### Fixed
- The worker lost an event whose processing failed if a later one on the same
  partition succeeded. It now reads the failed event again. An event Postgres
  can never store goes to `dead_letter_events`.
- Erasing a person who had been sent a journey message failed on a foreign key.
- Python SDK 0.8.1: the 0.8.0 wheel on PyPI also installed an unrelated top-level
  package left over from an earlier build. 0.8.1 is built from the repo-root
  `pyproject.toml`, which packages only `pycustomerhub`, so `pip install pycustomerhub`
  and `pip install git+https://github.com/Mullassery/PyCustomerHub` both work.

### Added
- Merge policy across sources ([docs/MERGE_POLICY.md](docs/MERGE_POLICY.md)):
  `EARLIEST_TIMESTAMP`, `MOST_TRUSTED_SOURCE` and `FIELD_LEVEL` (per field or
  per mixin) strategies alongside `SOURCE_PRIORITY` and `LATEST_TIMESTAMP`;
  policies can name sources by name, type or group (`@crm`, `@streaming`,
  `@other`). `POST /merge-policies` (validated before it is stored) and
  `GET /merge-policies/active`. Every disagreement between sources is recorded
  in `profile_field_conflicts` and shown by `GET /profiles/{id}/conflicts` and
  on the profile page (migration `0023`). JS SDK: `registerMergePolicy`,
  `getActiveMergePolicy`, `getProfileConflicts`.
- Operations commands on the `api` binary: `backup` / `restore` (AES-256-GCM
  `pg_dump`, `PYCUSTOMERHUB_BACKUP_KEY`; restore re-applies erasure
  tombstones), `config-export` / `config-import` (YAML, secrets redacted,
  `<field>_env` on import), `privacy-check` (counts only) and `schedule`
  (`pycustomerhub-schedule.v1`). Runs are logged in `ops_runs`, created on
  first use.
- `api retention [--dry-run]`: applies a PyPrivacyCore `retention-plan.v1` to the event store,
  dead-lettered events, activation and journey logs, sent messages, membership events and
  PyReverseETL staging, logging counts in `retention_runs` (migration `0022`). Targets are declared in
  `privacy/retention-targets-*.yaml`. Logs from the `api` binary now go to stderr.
- Data-subject requests from PyDSR: `POST /v1/dsr/tasks` (HMAC-signed
  `dsr-task.v1`, `PCH_DSR_SECRET`) handles access, portability,
  rectification, erasure, restriction and objection. Erasure deletes the
  subject across every table in one transaction and tombstones its identity
  hashes (`erased_identities`); the worker then drops events carrying them.
  Restrictions and objections are enforced by the consent gate (new blocked
  reason `processing_restricted`). Migration `0021_dsr.sql`.
- Canonical consent (`PCH_CONSENT_MODE=canonical`): `POST
  /profiles/{id}/consent/records` stores the CMP's `consent.v1` records
  (append-only, revision-ordered, 409 on stale). Activations and journey sends
  check purpose and destination vendor against the latest record of every
  linked CMP subject (most restrictive wins), using the Rust port of
  pyconsent's `evaluate` (tested against its conformance vectors). New blocked
  reasons `consent_denied` / `consent_unknown`.
- Identity merges move CMP subjects to the surviving profile, so consent is
  never widened by a merge.

### Fixed
- Merging profiles (an anonymous session being identified, or
  `POST /profiles/{id}/merge`) moved only identity links: the merged
  profile's attributes and events were left behind and it stayed in its
  audiences, so it could be exported next to the unified profile. Its fields
  are now folded in through the merge policy, its events re-linked, its
  memberships ended, and the profile removed. Merges made earlier are
  repaired the next time that person sends an event.

### Changed
- The default merge policy is now CRM first, then other server sources, then
  the web and mobile streams (latest wins within a group). It was latest
  write wins for every field, which let device streams overwrite the CRM.
- "Latest" now means the event's timestamp, not processing time, so a late
  CRM sync no longer overwrites newer data. Future timestamps count as now.
- An empty value (`null`, blank string, `[]`, `{}`) no longer erases a real
  one unless the policy sets `empty_values_overwrite`.
- A data-subject rectification holds against older values from any source.
- Journey email/SMS/push/WhatsApp sends now pass the same consent gate as
  audience activation (previously journeys sent without a consent check). A
  blocked send is recorded as `suppressed` with `detail: consent: ...`.
- OpenAPI 3.1 discovery document at `GET /openapi.json` for the HTTP surface.

- HTTP tracking-source compatibility: `/v1/track`, `/v1/identify`,
  `/v1/page`, `/v1/screen`, `/v1/group`, `/v1/alias`, and `/v1/batch`
  translate the common analytics HTTP shape into canonical OCDS events.
  Write keys map to tenants via `PYCUSTOMERHUB_HTTP_WRITE_KEYS`; the
  source fails closed when unconfigured. `identify` traits update the
  standard contact/person mixins, while unknown context is preserved.
- Squid-CRM envelope-v1 webhook ingestion at `POST /v1/squid`: HMAC-SHA256
  verification over the raw body, workspace→tenant mapping via
  `PYCUSTOMERHUB_SQUID_WORKSPACES` (single or multiple per-webhook secrets),
  explicit OCDS field mapping, and registered `squid.*` schemas for
  person/company/opportunity/task/note events. Person traits update standard
  mixins; other objects remain event data and context.
- Edge gateway write-key authentication via
  `PYCUSTOMERHUB_EDGE_WRITE_KEYS`: validates `X-Write-Key`, bearer auth, or
  the legacy `tenant_id` credential, rewrites `tenant_id` to the mapped
  tenant, and fails closed when unconfigured.
- Shared destination delivery policy: configurable retries with capped
  exponential backoff for transient transport/HTTP failures, plus optional
  `rate_limit_per_second` pacing during activation.
- Signed webhook deliveries: optional `signing_secret` adds
  `x-pch-delivery`, `x-pch-timestamp`, and an HMAC-SHA256
  `x-pch-signature` over the delivery id, timestamp, and exact raw body.
  Receivers can verify freshness and dedupe deliveries.

### Changed
- Renamed the project from PyCustomerHub to PyCustomerHub: Rust crates/imports
  are `pch-*`/`pch_*`, npm packages are scoped `@pycustomerhub/*`, the Python
  package is `pycustomerhub`, and environment variables use
  `PYCUSTOMERHUB_*`. Legacy PyCustomerHub environment variables, SSO group
  names, SDK storage keys, and the Python import package are accepted as
  deprecated compatibility fallbacks.

## [0.8.0] - 2026-10-19

### Added
- Optional forward-auth SSO: `PYCUSTOMERHUB_TRUST_PROXY_AUTH=1` reads
  `X-Auth-Request-User`, `X-Auth-Request-Groups`, and
  `X-Auth-Request-Tenant` from an authenticating proxy. Group
  `pycustomerhub-admin`/`pycustomerhub-writer` maps to that role; otherwise
  read-only. The proxy must strip client-supplied headers.

## [0.7.0] - 2026-10-19

### Added
- `writer` API-key role: can write profiles/events/audiences and other data
  endpoints, but cannot modify destinations, policies, channels, templates,
  journeys, schemas, or mixins. `read_only` and `admin` remain. Still not
  SSO/full RBAC.

## [0.6.0] - 2026-10-19

### Added
- Coarse API-key roles: `PYCUSTOMERHUB_API_KEYS` values may be
  `{"tenant_id": "...", "role": "read_only"}` (or `"viewer"`). Read-only keys
  are limited to GET/HEAD/OPTIONS; admin is the default. Still not SSO/full
  RBAC.

## [0.5.0] - 2026-10-19

### Added
- Multi-key API authentication via `PYCUSTOMERHUB_API_KEYS`
  (`{"key": "tenant-uuid"}`). Each key resolves to its own tenant and mismatched
  `tenant_id` query/body values are rejected. The single-key
  `PYCUSTOMERHUB_API_KEY`/`_TENANT` pair remains supported. Still no
  roles/SSO.

## [0.4.0] - 2026-10-19

### Added
- Optional tenant binding for the API key: `PYCUSTOMERHUB_API_KEY_TENANT`
  restricts requests to that tenant by rejecting a mismatched `tenant_id` in
  the query string or JSON body (403). This is still a single-key gate, not
  per-tenant keys/RBAC.

## [0.3.0] - 2026-10-19

### Added
- Optional single-key API authentication: set `PYCUSTOMERHUB_API_KEY` and every
  route except `/healthz` requires `Authorization: Bearer <key>` (constant-time
  comparison). Unset keeps the previous local-dev behaviour. This is not tenant
  isolation/RBAC; handlers still trust the request's `tenant_id`.

## [0.2.0] - 2026-10-19

### Added
- Real HubSpot and Klaviyo destination connectors behind the existing
  governance/consent gate. HubSpot uses contacts batch-upsert by email;
  Klaviyo uses the profile-import endpoint with a configurable API revision.
  Both require an email and fail closed when it is missing; `base_url` is
  overridable and all outbound URLs use the same SSRF guard as webhooks.
- Core event platform: schema registry, mixin composition, identity resolution, merge policies,
  profile projection (`crates/core`, `crates/namespaces`, `crates/schema-registry`,
  `crates/mixins`, `crates/identity`, `crates/merge-policy`, `crates/profile`, `crates/events`).
- Confidence-scored merge suggestions, explicit profile merge/split, profile timeline UI.
- Audiences (rule-based, real-time streaming membership), webhook destination connector
  (HubSpot/Klaviyo added above), a data quality dashboard, field lineage view.
- Governance: field labels, a deny-list policy engine, an append-only consent ledger, governed
  per-profile activation, a policy simulator.
- Engagement: versioned message templates, a real webhook channel transport, Postgres-backed
  durable journey orchestration (Wait/Condition/Action/Split/End nodes), contact-policy
  suppression.
- Client SDKs: `sdk/js` (TypeScript), `sdk/web` (browser, queued/retrying), `sdk/python`
  (published on PyPI as `pycustomerhub`), `sdk/ios` (Swift package, `swift build` +
  `swift run pch-verify` verified), `sdk/android` (Kotlin, written but not build-verified — no
  Android toolchain available in any session so far).
- `edge/ingest-gateway`: a Cloudflare Worker terminating CORS in front of `pch-api`, built and
  tested locally, never deployed.
- Bulk audience activation via [PyReverseETL](../PyReverseETL) as a
  second destination kind alongside webhook.
- CI (`.github/workflows/ci.yml`): Rust (fmt/clippy/test), JS (sdk/js, sdk/web, edge/ingest-gateway,
  ui), Python (pytest), iOS (swift build/test on macos-15).
- `SECURITY.md`, `CONTRIBUTING.md`, `docs/internal/ROADMAP_HONEST.md`, `docs/architecture/README.md` (diagrams),
  `.github/dependabot.yml`, issue/PR templates — this documentation pass.

### Security
- Bumped `sqlx` from `0.7.4` to `0.8.6` (`Cargo.toml:41`), fixing RUSTSEC-2024-0363 (binary
  protocol misinterpretation via truncating/overflowing casts). This was a clean, mechanical bump
  for this codebase — no `sqlx::query!`/`query_as!` compile-time macros are used anywhere (only
  runtime `sqlx::query`/`query_as` with `.bind()`), so none of `sqlx` 0.8's breaking API changes
  (builder/macro changes) touched any call site. `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (55/55, up from 52
  because of new hash tests below) all pass unchanged.
- Added `.cargo/audit.toml` to suppress RUSTSEC-2023-0071 (`rsa`, Marvin Attack timing
  side-channel) from `cargo audit` output, with the investigation documented inline: `rsa` is an
  unreachable transitive dependency of `sqlx-mysql`, which is itself gated behind `sqlx`'s
  optional `mysql` feature that this workspace never enables (only `postgres`) —
  `cargo tree -i rsa` and `cargo tree | grep mysql` both show nothing, and a clean workspace
  build produces no `sqlx-mysql`/`rsa` build artifacts. Confirmed this can't be fixed by editing
  `Cargo.lock` directly: both `cargo update -p sqlx` and a full `cargo generate-lockfile` were
  tried and neither drops the entry, because `sqlx`'s own `Cargo.toml` declares `sqlx-mysql` as an
  optional dependency that Cargo's lock resolution accounts for regardless of which features this
  workspace activates. `cargo audit` now reports 0 vulnerabilities and 0 warnings (previously 2
  vulnerabilities + 1 unmaintained warning), all real ones eliminated by the `sqlx` bump.
- Added an optional per-deployment pepper to identity-matching hashes
  (`crates/identity/src/hash.rs`, env var `PYCUSTOMERHUB_IDENTITY_HASH_PEPPER`) to mitigate
  precomputed-dictionary attacks against low-entropy PII (email/phone) by a reader with database
  access. `hash_value` is only ever compared against hashes this codebase itself wrote (verified:
  every call site is inside `crates/identity/src/repo.rs`, in the same crate; no external
  CDP-partner pre-hashed values are matched against it anywhere), so salting doesn't break any
  external interop. When the env var is unset, the hash is byte-for-byte identical to the old
  unsalted `SHA-256(namespace:value)` (no migration forced on unconfigured deployments); setting
  it for the first time on a deployment with existing data is a breaking change requiring a
  re-hash migration, which is not implemented here (documented in `SECURITY.md`). Added tests in
  `crates/identity/src/hash.rs`.

### Fixed
- `crates/api/src/routes/profiles.rs`: replaced an unguarded `.unwrap()` on `f64::partial_cmp`
  when sorting merge suggestions by score with `.unwrap_or(Ordering::Equal)`, so a future `NaN`
  score (e.g. a scoring-function bug) degrades to an unstable sort order instead of panicking the
  request handler on network-influenced data.

### Known issues (see `docs/internal/ROADMAP_HONEST.md` and `SECURITY.md` for full detail)
- No authentication or tenant isolation in `pch-api`.
- `sdk/android` has never been compiled or tested.
- `edge/ingest-gateway` has no write-key/API-key auth and has never been deployed.
- Setting `PYCUSTOMERHUB_IDENTITY_HASH_PEPPER` for the first time on a deployment with existing identity data
  requires a re-hash migration that doesn't exist yet — see `SECURITY.md`.
