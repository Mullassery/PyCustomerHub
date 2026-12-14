# PyCustomerHub

An open-source, event-driven Customer Data & Engagement Platform (CDP) built in Rust and TypeScript.

[![CI](../PyCustomerHub/actions/workflows/ci.yml/badge.svg)](../PyCustomerHub/actions/workflows/ci.yml)
[![License: Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)
[![pycustomerhub on PyPI](https://img.shields.io/pypi/v/pycustomerhub.svg?label=pycustomerhub)](https://pypi.org/project/pycustomerhub/)

## What it is

PyCustomerHub is a self-hosted CDP that implements the full collection-to-activation pipeline: ingestion → schema validation → mixin composition → identity resolution → merge policy → profile projection → real-time audience evaluation → governed activation. Customer journeys and messages are run by [PyOutreach](docs/PYOUTREACH.md); audiences reach it through [PyReverseETL](https://github.com/Mullassery/PyReverseETL). It accepts both native OCDS envelopes (`POST /events`) and a common tracking HTTP contract (`/v1/track`, `/v1/identify`, `/v1/page`, `/v1/screen`, `/v1/group`, `/v1/alias`, `/v1/batch`), runs on Postgres + Kafka (Redpanda) with no external accounts, ships client SDKs for web, iOS, Android, JS, and Python, and provides a Next.js viewer UI. Activation uses a shared retry/backoff/rate-limit policy. The pipeline is real, wired, and integration-tested end to end — see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for precisely what is built vs. deferred at each layer.

## Features / Highlights

- **Identity resolution with provenance** — deterministic matching, explicit merge/split, confidence-scored merge suggestions, and an append-only audit trail; every profile field records which event set it, its source, and the conflict policy applied.
- **Merge policy across sources** — when the CRM and the web, iOS and Android streams disagree, a per-tenant policy decides per field (source priority with `@crm`/`@streaming` groups, latest or earliest by event time, most trusted source, or per-field rules); by default the CRM wins. Empty values never erase real ones, every disagreement is recorded, and an identified anonymous session's attributes, events and audience memberships are folded into the unified profile. See [docs/MERGE_POLICY.md](docs/MERGE_POLICY.md). Verified live on real event sequences (correct merges, no false merges).
- **Real-time audiences** — rule-based definitions with attribute, event-occurrence, and temporal conditions, evaluated synchronously against streaming events; append-only membership history.
- **Governance-first activation** — label-based deny-list policies (e.g. `Deny(PII, ADVERTISING)`), destination capability checks, an append-only consent ledger, and a policy simulator that reuses the real evaluation primitives.
- **Journeys through PyReverseETL and PyOutreach** — audience changes flow PyCustomerHub → [PyReverseETL](https://github.com/Mullassery/PyReverseETL) → [PyOutreach](docs/PYOUTREACH.md), and PyOutreach asks this service for profiles and consent before each message. Real-time events, merges and erasures go to PyOutreach directly in signed notices that survive restarts.
- **Measured single-node ingestion** — live ingestion measured at ~156 events/sec (sequential, single connection) on the reference machine; zero external accounts to stand up.
- **Client SDKs** — `@pycustomerhub/web` (queued, retrying, `sendBeacon` flush), `sdk/ios` (Swift, build-verified), `sdk/js` and `sdk/python` (same core scope), `sdk/android` (written, not yet build-verified), plus a Cloudflare Workers edge ingestion gateway for CORS.
- **HTTP tracking-source compatibility** — `/v1/track`, `/v1/identify`, `/v1/page`, `/v1/screen`, `/v1/group`, `/v1/alias`, and `/v1/batch` accept the common analytics HTTP shape, so existing client instrumentation can point at PyCustomerHub without being rewritten. Write keys map to tenants; messages are translated into OCDS and run through the same identity and audience pipeline.
- **Signed CRM webhooks** — `/v1/squid-crm` (also `/v1/squid`) verifies Squid-CRM envelope v1 HMAC signatures, maps workspace IDs to tenants, registers object-specific schemas, and preserves record context. Person names/emails/phones update the standard mixins; other objects stay event data.
- **Destination connectors** — webhook, HubSpot contacts (batch upsert by email), and Klaviyo profile import, all behind the same governance/consent gate.
- **Bulk activation** — a fourth destination kind alongside webhook/HubSpot/Klaviyo via [PyReverseETL](https://github.com/Mullassery/PyReverseETL)'s real sync engine.
- **Delivery policy** — every destination shares retry with capped exponential backoff for transient failures, plus optional per-destination rate limiting. Permanent config, payload, and SSRF failures fail immediately.
- **Clear extension points** — inbound sources translate into one canonical event envelope; outbound connectors implement one small trait and inherit the shared delivery policy.
- **API discovery** — `GET /openapi.json` returns an OpenAPI 3.1 document for the tracking, event, profile, schema, audience, activation, and governance surfaces (generic bodies).

## Who it's for / Use cases

- Engineering and data teams building a **self-hosted, local-first CDP** who want real identity resolution, audiences, and consent-aware activation without a proprietary control plane.
- Teams with **existing tracking instrumentation** that want to keep their current `track` / `identify` calls while moving profile and audience logic into their own infrastructure.
- Teams evaluating a transparent, single-layer event pipeline (one Kafka topic, one worker) over a larger multi-service stack.
- Privacy/ops-minded builders who want label-based governance, retry-aware delivery, and full activation audit logs (`sent`/`failed`/`blocked`).

## What it is not

- **Not a large connector library.** Three real per-profile destination connectors ship today (webhook, HubSpot contacts, Klaviyo profiles) plus the bulk-sync path via PyReverseETL. There is no pre-built catalog of dozens of destinations.
- **Not a transformation runtime yet.** Field-level mapping is governed by schemas/mixins and connector adapters; user-defined transformation execution is planned, not shipped.
- **Not a decisioning/AI stack.** Decisioning, AI agents, and a CLI are not implemented.
- **No sequence conditions in audiences** (e.g. `A then B then not C`) — that's a genuinely different, ordered evaluation model and is not built.
- **Not hardened at scale.** It has not run production at scale or been independently security-reviewed — the operational hardening of established commercial platforms is a real, acknowledged gap. You must set `PYCUSTOMERHUB_IDENTITY_HASH_PEPPER` before pointing it at real PII (see SECURITY.md).
- **Young.** Single-maintainer, phases 1–5 built; the Android SDK is written but not build-verified, and the edge ingest gateway is built/tested locally but **not deployed**.

## Project status

`v0.8.0` (Rust workspace) / `pycustomerhub` 0.8.0 is the latest published release. The current tree also contains unreleased integration work: HTTP tracking-source compatibility, write-key tenant mapping, seeded `http.*` schemas, signed Squid-CRM envelope-v1 webhook ingestion with workspace→tenant mapping, seeded `squid.*` schemas, and shared connector retry/backoff/rate limiting.

Phases 1–5 of the reference architecture are built (core event platform → identity → CDP → governance → engagement), with client-side collection, the edge gateway, HTTP tracking ingestion, and PyReverseETL activation layered on top. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the source of truth for what's real vs. deferred at each layer, and [docs/internal/ROADMAP_HONEST.md](docs/internal/ROADMAP_HONEST.md) tracks technical debt and security findings with file:line specifics.

## Installation

Requires Rust (stable), Docker, and Node.js. Start the dev infrastructure and services:

```bash
# 1. Start dev infra (Postgres + Redpanda)
docker compose up -d postgres redpanda

# 2. Run the services (pch-api applies migrations and seeds the standard mixin
#    library on startup — no separate migrate step needed)
DATABASE_URL=postgres://pycustomerhub:pycustomerhub@localhost:5432/pycustomerhub cargo run -p pch-api
DATABASE_URL=postgres://pycustomerhub:pycustomerhub@localhost:5432/pycustomerhub cargo run -p pch-worker

# 3. Send a test event and watch a profile materialize
npm install                                  # installs sdk/js and ui workspaces
npm run smoke-test --workspace=sdk/js

# 4. Browse it
npm run dev --workspace=ui                   # http://localhost:3000
```

Set `PYCUSTOMERHUB_API_KEYS` to a JSON object mapping keys to tenant UUIDs
(`{"key-a":"<uuid>"}`) or to objects with a role
(`{"viewer":{"tenant_id":"<uuid>","role":"read_only"}}`); `writer` can write
profiles/events/audiences but cannot modify destinations, policies,
schemas, or mixins. Keys require
`Authorization: Bearer <key>` on every route except `/healthz`; tenant
mismatches are rejected with `403`, and `read_only` keys can only use
GET/HEAD/OPTIONS. The single-key `PYCUSTOMERHUB_API_KEY` (+ `_TENANT`)
still works as an admin key. For SSO, set `PYCUSTOMERHUB_TRUST_PROXY_AUTH=1`
behind an authenticating proxy that strips client headers: the API reads
`X-Auth-Request-User`, `X-Auth-Request-Groups` (`pycustomerhub-admin`/`-writer`),
and `X-Auth-Request-Tenant`. Leave all unset for local development.

Before pointing this at real PII, set `PYCUSTOMERHUB_IDENTITY_HASH_PEPPER` (a random per-deployment secret) on the `api` and `worker` processes — it is mixed into the identity-matching hash in `crates/identity/src/hash.rs`. Leaving it unset reproduces the old unsalted behavior. See `SECURITY.md`.

## HTTP tracking source

Existing analytics clients can send their usual `track` / `identify` /
`page` / `screen` / `group` / `alias` calls to PyCustomerHub. Map one or
more write keys to tenants on the API process:

```bash
export PYCUSTOMERHUB_HTTP_WRITE_KEYS='{"wk_live_123":"<tenant-uuid>"}'
```

Send a write key with `X-Write-Key: wk_live_123`, HTTP Basic auth
(username = write key), or a `"writeKey"` field in the JSON body. The
source fails closed when no keys are configured or no key matches; it does
not fall back to an unauthenticated tenant.

```bash
curl -X POST http://localhost:8080/v1/identify \
  -H 'Content-Type: application/json' \
  -H 'X-Write-Key: wk_live_123' \
  -d '{"userId":"user-9","traits":{"email":"jane@example.com","firstName":"Jane"}}'

curl -X POST http://localhost:8080/v1/track \
  -H 'Content-Type: application/json' \
  -H 'X-Write-Key: wk_live_123' \
  -d '{"anonymousId":"anon-1","event":"Order Completed","properties":{"revenue":42}}'
```

`/v1/batch` accepts `{"batch":[{"type":"track", ...}, ...]}`. The
translation is deliberate: `identify` traits update `core/contact@1.0` and
`core/person@1.0`; `track` properties stay event data; group ids are kept
in context rather than merged into person profiles; unknown client context
is preserved. All events use seeded `http.*` schemas, so they flow through
normal schema validation instead of being rejected as unregistered.

Every accepted message is published to Kafka before the API answers, so an
event is never acknowledged and then lost. While no broker is reachable, every
ingest route (`/events`, `/v1/*`, `/v1/squid-crm`) answers `503` with
`Retry-After: 5` immediately: the producer reads librdkafka's once-a-second
broker statistics and stops publishing while no broker is up. Only the first
second after startup, before any statistics, waits out the 5 s delivery timeout
(and then also answers `503`). Senders retry on 503: PyTagShield's delivery
queue and Squid-CRM's webhook retries both do. A UUID `messageId` becomes the event's `event_id`,
so those retries land on one event. PyTagShield's `pycustomerhub` destination
sends this shape directly.

## Squid-CRM webhook source

Squid-CRM's signed record webhooks can be delivered directly to
`POST /v1/squid-crm` (the pre-rename `/v1/squid` still works). Map each Squid-CRM workspace to a PyCustomerHub tenant and
its webhook secrets:

```bash
export PYCUSTOMERHUB_SQUID_CRM_WORKSPACES='{
  "<squid-crm-workspace-uuid>": {
    "tenant_id": "<pycustomerhub-tenant-uuid>",
    "secrets": ["<webhook-secret>", "<rotated-secret>"]
  }
}'
```

Squid-CRM creates a separate secret per webhook configuration, so list every
active secret for the workspace. A single `"secret"` string is also
accepted. The endpoint verifies `x-squid-crm-signature: sha256=<hex>` (or the older `x-squid-signature`) over the
exact raw body, cross-checks the event/workspace/schema headers, and fails
closed when the workspace or secrets are unknown. It accepts
`person|company|opportunity|task|note` `created|updated|deleted|soft_deleted`
operations.

Mapping is explicit:

- Envelope `id` → `event_id`; `type` → `event_type`; `occurredAt` → timestamp.
- `data.id` → `crm_id`; person primary email → `email`.
- Person name/email/phone populate the standard `person` and `contact` mixins.
- Company, opportunity, task, and note events use their own `crm_id` as the
  profile key and keep their record shape in event data/context; they do not
  fake person fields.
- `deleted` and `soft_deleted` events are recorded as events; they do not
  delete the PyCustomerHub profile. Profile deletion has its own governance
  path.
- Each object uses a registered `squid.<object>@1.0` schema, so events pass
  normal validation instead of landing in the dead-letter queue.
- Squid-CRM does not emit consent metadata; consent remains a downstream policy
  decision rather than an invented field.

## Edge ingestion gateway

The optional Cloudflare Workers gateway for browser traffic now performs
write-key authentication before forwarding to `POST /events`:

```bash
export PYCUSTOMERHUB_EDGE_WRITE_KEYS='{"wk_live_123":"<tenant-uuid>"}'
```

It accepts `X-Write-Key`, `Authorization: Bearer <key>`, or the legacy
`tenant_id` field as the credential, rewrites `tenant_id` to the mapped
tenant, and fails closed when no mapping is configured. Rate limiting and
production deployment remain future work.

## Integration model

PyCustomerHub has one canonical event model and two integration directions:

- **Inbound:** `POST /events` for typed OCDS envelopes, `/v1/*` for clients already sending the common analytics HTTP shape, or `/v1/squid` for signed CRM record webhooks. All paths converge on the same `EventEnvelope` before touching Kafka.
- **Outbound:** destination connectors implement one trait (`DestinationConnector`). Webhook, HubSpot, and Klaviyo use it directly; PyReverseETL handles bulk sync separately because it is a table-to-destination workflow, not a per-profile API call.
- **Shared delivery:** retries, backoff, and rate limiting live outside individual adapters, so new connectors inherit the same behavior automatically.
- **Extension path:** a new source only has to translate its payload into `EventEnvelope`; a new destination only has to build one request and report one result.

## Consent

The CMP decides consent. PyCustomerHub keeps each profile's consent history and
checks it at the moment of use: per profile, at every audience activation and
every message PyOutreach sends (`POST /consent/decisions`). A withdrawal recorded
after an audience was built, or after a journey started, blocks the next send.

`PCH_CONSENT_MODE` selects how:

| Mode | Consent source | Rule |
| --- | --- | --- |
| `legacy` (default) | `POST /consent` events (`purpose`, `granted`) | A consent-gated action needs a current `granted` event for its purpose (`email`, `sms`, `push`, `whatsapp`, `personalization`, `advertising`) |
| `canonical` | `consent.v1` records from the CMP (the stack's shared contract, from pyconsent) | Actions are checked by purpose **and** destination vendor against the latest record of every CMP subject linked to the profile. All must permit it. No record, `not_collected`, expired or invalidated is not permission |

Store a record (canonical mode):

```bash
curl -X POST localhost:8080/profiles/$PROFILE/consent/records \
  -H 'content-type: application/json' \
  -d '{"tenant_id": "...", "record": { "schema": "consent.v1", "subject_id": "cmp-sub-1", "consent_revision": 4, ... }}'
```

| Response | When |
| --- | --- |
| `201 applied` | First record for the subject, or a higher `consent_revision` |
| `200 duplicate` | Same revision, same content |
| `409` | Older revision, same revision with other content, or a subject already linked to another profile |
| `400` | Not a valid `consent.v1` record |

Records are append-only (`consent_records`); `GET /profiles/{id}/consent` returns
them under `records`, next to the legacy `current` and `history`.

| Action | Canonical purpose |
| --- | --- |
| `EMAIL_MARKETING` | `marketing_email` |
| `PERSONALIZATION` | `personalization` |
| `ADVERTISING`, `CROSS_SITE_TARGETING` | `advertising` |
| `THIRD_PARTY_EXPORT` | `sale_sharing` |
| `ANALYTICS` | `analytics` |
| `SMS_MARKETING`, `PUSH_MARKETING`, `WHATSAPP_MARKETING` | none in the taxonomy: the legacy purpose check applies, and a withdrawn record blocks them |

- **Vendor.** Set `"vendor": "meta"` in a destination's config to require that vendor's consent in the record.
- **Blocked reasons.** `consent_denied` and `consent_unknown`, each with
  pyconsent's reason code (`purpose_denied`, `vendor_denied`, `withdrawn`,
  `no_record`, ...), appear in the activation response, `activation_log` and
  `POST /consent/decisions`.
- **Identity merges.** A merge moves the merged profile's CMP subjects to the
  surviving profile. That profile is then checked against every subject's
  record, so the most restrictive decision wins and a merge never widens
  consent. In legacy mode, consent events stay with their original profile.
- **Messages.** PyOutreach asks `POST /consent/decisions` with
  `{"tenant_id", "profile_id", "action"}` just before each one and gets
  `{"allowed", "reasons"}`. `TRANSACTIONAL` needs no consent, but a restriction
  stops it. An unknown action is refused with 400.
- **Audiences** stay analytical: membership is not changed by consent;
  activation and sends are where consent is enforced.

## Data-subject requests

PyCustomerHub carries out its part of GDPR data-subject requests sent by [PyDSR](https://github.com/Mullassery/PyDSR). PyDSR posts a signed `dsr-task.v1` to `POST /v1/dsr/tasks?tenant_id=<uuid>`:

- **Signature:** the `X-DSR-Signature` header carries an HMAC under `PCH_DSR_SECRET`. Signatures older than 5 minutes are rejected.
- **Authentication:** the route does not use the API key, because it authenticates by that signature. If `PCH_DSR_SECRET` is unset, it answers 503.
- **Finding the subject:** PyCustomerHub looks the subject up by its identifiers, which it hashes the same way identity resolution does. It also tries the CMP subject id and an explicit `profile_id`.
- **Answer:** the response is PyDSR's outcome: `done`, `not_found` or `failed`.

| Request | What PyCustomerHub does |
|---|---|
| `access`, `portability` | Returns the subject's data as JSON in `data`: profile attributes, identities (namespace and source), events, consent records and events, audiences and restrictions. |
| `rectification` | Sets each `"<mixin_key>:<field>"` value, e.g. `"core/person@1.0:first_name": "Ada"`, on the profile and in field provenance. |
| `erasure` | Deletes all of the subject's data in one transaction. Covers profiles, identities, events, field provenance, consent records and links, audience memberships, activation log, export staging and dead-lettered events that carry the identifiers. Then records the identity hashes in `erased_identities`, and tells PyOutreach when it is connected. |
| `restriction` | Art. 18: adds a processing restriction. The consent gate then blocks every activation and every PyOutreach message for the profile. |
| `objection` | Art. 21: restricts the scope `direct_marketing` (the default) or a named action. Blocks email, SMS, push, WhatsApp, personalization, advertising and third-party export. |

After erasure, the worker drops any later event that carries an erased identity. It is neither stored nor dead-lettered, so an SDK retry, a source replay or a Squid-CRM webhook cannot recreate the person.

Some data is kept on purpose:

- **Kept:** `identity_audit` stays. It holds only hashes and profile ids, and is the record that a link or merge happened.
- **Outside the database:** Kafka topic retention and database backups are not covered by the DSR endpoint. They expire under their own retention settings. The worker's tombstone check stops a replayed topic from restoring the person.

Each task is recorded in `dsr_task_log` with the request id, type, outcome and profile count only, never identifiers.

## Retention

How long PyCustomerHub keeps history is the deployment's decision; PyCustomerHub applies it.
Two files list what it can clean up, one per retention policy in the
[privacy declaration](privacy/processing.yaml):

- [`retention-targets-profiles.yaml`](privacy/retention-targets-profiles.yaml) (`pch_profiles`)
- [`retention-targets-activation.yaml`](privacy/retention-targets-activation.yaml) (`pch_activation_logs`)

[PyPrivacyCore](https://github.com/Mullassery/PyPrivacyCore) turns the
deployment's policy into a plan, and the API binary applies it:

```bash
pyprivacycore retention-plan privacy/retention-targets-profiles.yaml --retention retention.yaml | api retention
pyprivacycore retention-plan privacy/retention-targets-activation.yaml --retention retention.yaml | api retention --dry-run
```

| Policy | Targets (deleted at or before the cutoff) |
|---|---|
| `pch_profiles` | `events` (by `occurred_at`), `dead_letter_events` |
| `pch_activation_logs` | `activation_log`, `outreach_outbox`, `audience_membership_events`, `pyreverseetl_export_staging` (by `created_at`) |

- **Profiles are not a target.** They are kept while the person is a customer and removed by erasure.
  Deleting old events does not change a profile's merged attributes.
- **Gaps.** A `REVIEW` item (no matching rule) changes nothing.
- **Evidence.** Each applied item is logged in `retention_runs` (migration `0022`) with target, rule, cutoff and row count.
- **Scheduling.** Run it from cron or from `api schedule` (below).

## Operations: backups, config, checks and the scheduler

The `api` binary runs these and exits; reports go to stdout with counts and
outcome codes only, and each run is logged in `ops_runs`.

| Command | What it does |
|---|---|
| `api backup --dir D [--keep-days N] [--unencrypted]` | `pg_dump` (custom format) encrypted with AES-256-GCM using `PYCUSTOMERHUB_BACKUP_KEY` (32 bytes, base64: `openssl rand -base64 32`), written with mode `0600`. Deletes backups older than `--keep-days`; the newest always stays. Needs `pg_dump` on the path; the password is passed through the environment, not the command line |
| `api restore FILE --yes` | `pg_restore --clean` in one transaction, runs migrations, then re-applies every erasure tombstone the replaced database held: profiles in the backup that match one are erased again |
| `api config-export [--out F]` | Namespaces, schemas, mixins, merge, and governance policies, destinations and audiences as YAML (`pycustomerhub-config.v1`). Secrets (keys ending in password, secret, token, api key, access key, private key, credential) are `<redacted>`. No profiles, identities or events |
| `api config-import F [--dry-run]` | Upserts by `id` in one transaction. A `<redacted>` value keeps the stored one; `api_key_env: NAME` (any secret field plus `_env`) reads it from the environment. Unknown tables or columns are refused |
| `api privacy-check [--backup-dir D] [--plan P]` | GDPR data checks below; exits `1` if any fails |
| `api schedule F [--once \| --run NAME]` | Runs jobs from a `pycustomerhub-schedule.v1` file: forever, once for what is due (for cron), or one job now |

**Privacy check.** It measures this deployment's data; it does not make or
certify anything compliant.

| Check | Fails or warns when |
|---|---|
| `erased_people_absent` | A profile holds an identity matching an erasure tombstone (fail) |
| `dsr_within_deadline` | A request has been `pending` for more than 30 days (fail) |
| `restricted_not_activated` | An activation or message went to a profile after an `all` or `direct_marketing` restriction (fail) |
| `retention_applied` | Rows are past their retention cutoff (warn; needs a plan) |
| `backup_recent`, `backup_encrypted`, `backup_retention` | No backup in 36 hours, any unencrypted backup (fail), or backups older than the keep period (warn) |

**Scheduler.** Jobs are `backup`, `retention` (a `plan` file, or `targets`,
one file or a list, plus `policy` run through `pyprivacycore retention-plan`),
`config-export`, `privacy-check` and `command` (another tool, e.g.
`pyprivacycore breach check`; its exit code is the outcome).
[`deploy/pycustomerhub-schedule.example.yaml`](deploy/pycustomerhub-schedule.example.yaml)
runs the nightly jobs. `every` takes `s`, `m`, `h` or `d`; `at: "HH:MM"`
(UTC) pins daily jobs. A failing job is logged and does not stop the others.
Run `api schedule` as a long-lived service next to the API.

## Journeys: PyOutreach owns them

PyCustomerHub knows who the customer is. [PyOutreach](https://github.com/Mullassery/PyOutreach)
decides what happens next, and is the only journey engine in the stack. The one
that was here has been removed.

```
PyCustomerHub ──audience changes──▶ PyReverseETL ──signed webhook, retries, DLQ, replay──▶ PyOutreach
      ▲                                                                                       │
      └──────────────── profile and consent lookups (read on demand, never copied) ──────────┘
```

1. **PyCustomerHub** resolves identity, builds profiles and evaluates audiences.
   Every entry and exit is a row in the `pyoutreach_audience_changes` view.
2. **PyReverseETL** syncs that view incrementally to PyOutreach's webhook, with
   retries, a dead-letter queue and replay.
3. **PyOutreach** starts and exits journeys, and reads profiles and consent
   decisions back from PyCustomerHub at the moment it sends.

Real-time events, merges and erasures, which the view does not carry, go from
PyCustomerHub to PyOutreach directly as signed notices.

| Capability | Owner |
|---|---|
| Identity resolution | PyCustomerHub |
| Unified profiles | PyCustomerHub |
| Schemas and mixins (XDM-like) | PyCustomerHub |
| Merge policies | PyCustomerHub |
| Real-time audiences | PyCustomerHub |
| Consent decisions | PyCustomerHub |
| Journey orchestration | PyOutreach |
| Message execution | PyOutreach |
| Email templates | PyOutreach |
| Journey analytics | PyOutreach |

PyOutreach reads profiles and consent decisions from this service's API and keeps
no copy of them. [docs/PYOUTREACH.md](docs/PYOUTREACH.md) gives the contract, how
to connect the two, and how to move journeys from an earlier version.

## Quick start

```bash
docker compose up -d postgres redpanda

# Terminal 1:
DATABASE_URL=postgres://pycustomerhub:pycustomerhub@localhost:5432/pycustomerhub cargo run -p pch-api
# Terminal 2:
DATABASE_URL=postgres://pycustomerhub:pycustomerhub@localhost:5432/pycustomerhub cargo run -p pch-worker

# Send a real event from Node:
npm install
npm run smoke-test --workspace=sdk/js
```

Then open the viewer at `http://localhost:3000`, look up the profile the smoke test created, and inspect its identity graph, field provenance, and event timeline.

## Usage

The core loop, from the SDK through activation:

```
POST /events or /v1/* → normalize → schema validation → mixin composition → identity resolution
                                                                                     ↓
                                                              merge policy → profile projection
                                                                                     ↓
                                                          real-time audience evaluation
                                                                                     ↓
                            governed activation (label + consent + capability) → retry/rate-limit → destination
                                                                                     ↓
                                 signed notices → PyOutreach (journeys and messages)
```

- **Ingestion:** `POST /events` accepts event envelopes (schema-validated; failures go to `dead_letter_events`). `/v1/{track,identify,page,screen,group,alias,batch}` accepts the common HTTP tracking shape using write-key authentication, and `/v1/squid` accepts HMAC-signed CRM record webhooks; all paths converge on the same canonical event.
- **Queries:** `GET /profiles/{id}`, `GET /profiles/by-identity`, `GET /profiles/{id}/events`, `GET /profiles/{id}/identity`.
- **Manage:** `GET/POST /schemas`, `mixins`, `namespaces`, merge policies, audiences, and governed `POST /audiences/{id}/activate`.
- **SDKs:** `sdk/js` and `sdk/python` expose the send-event/read-profile loop plus typed response shapes; `sdk/web` is the browser collection SDK. When the API runs with key auth, pass the key: `new PyCustomerHubClient({ baseUrl, apiKey })` in JS (sent as `Authorization: Bearer`; a custom `fetch` can be injected for tests or edge runtimes).
- The `ui/` Next.js viewer uses Server Components/Actions only — no client-side calls to `pch-api`, so no CORS layer is needed.

## Destination kinds

`POST /destinations` accepts `kind` = `webhook`, `hubspot`, `klaviyo`, or
`pyreverseetl` (bulk). HubSpot and Klaviyo require an email on the profile and
fail closed when it is missing.

```json
{"kind": "hubspot", "config": {"access_token": "pat-..."}}
{"kind": "klaviyo", "config": {"api_key": "pk_...", "revision": "2024-10-15"}}
```

`base_url` is optional for both (defaults: `https://api.hubapi.com`,
`https://a.klaviyo.com`). All outbound URLs go through the same SSRF guard as
webhooks.

Delivery policy is configured per destination and applies to every connector:

```json
{
  "signing_secret": "whsec_...",
  "retry": {
    "max_attempts": 3,
    "initial_backoff_ms": 250,
    "max_backoff_ms": 5000
  },
  "rate_limit_per_second": 10
}
```

Transient transport failures, timeouts, HTTP 408/425/429, and 5xx responses
retry with exponential backoff; validation/config/auth failures fail
immediately. `rate_limit_per_second` paces sends within an activation run.

When `signing_secret` is set, webhook deliveries include:

- `x-pch-delivery`: unique delivery UUID for receiver-side deduplication
- `x-pch-timestamp`: Unix seconds; reject stale timestamps
- `x-pch-signature: sha256=<hex>` over `delivery_id + "." + timestamp + "." + raw_body`
- `x-pch-signature-version: v1`

Receivers must verify the exact raw body, enforce a bounded clock skew, and
dedupe on the delivery UUID. Key rotation is a config change on both sides.

## Roadmap

No dates or guarantees — this is the integration-first order of work, not a promise list.

**Near term (integration leverage):**
- **Verified connector set:** add 5–10 production-tested destinations across CRM, lifecycle messaging, ad conversions, and warehouse/data-lake export, with sandbox tests rather than config-only adapters.
- **Durable activation queue:** replace request-scoped sends with an outbox/worker model that survives restarts, supports scheduling, idempotency keys, and cross-process rate limits.
- **Batch-aware first-party SDKs:** use `/v1/batch` for queued flushes instead of one request per event.
- **Connector test harness:** recorded request/response fixtures and contract tests so new adapters are verified consistently.
- **Production deployment:** Helm/Kubernetes manifests, readiness/liveness separation, Prometheus/OpenTelemetry metrics, and alerting.
- **Webhook key rotation:** signing, delivery IDs, and timestamps are implemented; add rotation and a reference receiver.

**Next (platform depth):**
- **User-defined transformations:** versioned, previewable transforms for field mapping, filtering, enrichment, and PII masking before delivery.
- **Broader client coverage:** official server SDKs and additional cross-platform mobile SDKs, plus HTTP-source presets for common client libraries.
- **Warehouse integrations:** first-class warehouse export, scheduled syncs, and concurrent bulk activation beyond the current single-staging-table path.
- **Live pipeline visibility:** event tracing from ingestion through delivery, with per-destination failure explanations.
- **Better identity operations:** review queues for merges, re-hash migration tooling, and fuller field-level lineage.

**Later (CDP depth):**
- **Warehouse-native profiles:** identity graphs, customer 360 tables, and incremental feature computation in the warehouse.
- **Probabilistic identity:** opt-in, reviewable fuzzy matching with explicit confidence thresholds.
- **Sequence audiences and experimentation:** ordered behavioral conditions, holdouts, and statistical reporting.
- **Governance expansion:** tenant-configurable consent purposes, schema-label enforcement, policy versioning, and exceptions/inheritance.
- **Enterprise operations:** full RBAC, SSO integration boundaries, tenant isolation hardening, CLI, and richer admin UI.
- **Decisioning and AI:** only after the connector and delivery layers are stable.

## Documentation

- [docs/PYOUTREACH.md](docs/PYOUTREACH.md) — connecting PyOutreach, which runs the journeys
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — reference architecture, phase-by-phase, what's real vs. deferred
- [docs/OCDS.md](docs/OCDS.md) — the canonical data model
- [docs/architecture/README.md](docs/architecture/README.md) — data-flow diagram
- [docs/internal/ROADMAP_HONEST.md](docs/internal/ROADMAP_HONEST.md) — status buckets, technical debt, security findings
- [SECURITY.md](SECURITY.md) — current security posture and how to report a vulnerability
- [CONTRIBUTING.md](CONTRIBUTING.md) — dev setup, test commands, PR expectations

## Known issues and deferred work

**Blocked / unverified:**
- Live HubSpot/Klaviyo sandbox verification (no vendor credentials in this environment).
- Live Squid-CRM end-to-end delivery (no running Squid-CRM/Postgres stack in this environment); envelope mapping and HMAC verification are unit-tested.
- Android SDK build verification (no Android toolchain).

**Deliberately deferred:**
- Broader connector coverage, durable activation workers, user-defined transformations, production deployment tooling, and warehouse-native profiles. See [Roadmap](#roadmap).
- Sequence audiences, experimentation, and AI decisioning until the integration and delivery layers are stronger.
- Full RBAC/SSO productization and multi-tenant isolation hardening.

Full shipped/blocked/rejected detail: [`docs/internal/QUEUE_STATUS.md`](docs/internal/QUEUE_STATUS.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug/security reports: see [SECURITY.md](SECURITY.md) — please don't file security issues as public GitHub issues. Behavior changes are tracked in [CHANGELOG.md](CHANGELOG.md).

## Related projects

- [PyReverseETL](../PyReverseETL) — quality-validated data activation with audit trail, lineage, and compliance records; PyCustomerHub's bulk-sync destination
- [ClusterAudienceKit](../ClusterAudienceKit) — RFM analysis, clustering, CLV, churn detection, and lookalikes; complements PyCustomerHub's rule-based audiences
- [PrismNote](../prismnote) — Jupyter-compatible data-science notebook with SQL execution across 9+ database backends
- [MudFish](../MudFish) — Rust-native web crawling and intelligence engine for collecting raw web data
- [PyAPICheck](../PyAPICheck) — transparent API security discovery with a Rust core and Python CLI/SDK

[Browse all projects →](../Mullassery-profile)

## Privacy declaration

[`privacy/processing.yaml`](privacy/processing.yaml) declares what this software
does with personal data, in [PyPrivacyCore](https://github.com/Mullassery/PyPrivacyCore)
format: data categories, purposes, sources, destinations and the legal basis
the code enforces. Decisions that belong to whoever deploys it (controller,
assessments, processors, transfer mechanisms) are left as `TODO`. CI runs
`pyprivacycore validate privacy/` on every push. A deployment fills the
`TODO`s and runs `pyprivacycore validate --deployment`.
[PyDSR](https://github.com/Mullassery/PyDSR) reads the same file
(`pydsr new --registry`) to decide which systems a data-subject request must
reach.

## License

Apache-2.0. See [LICENSE](LICENSE).