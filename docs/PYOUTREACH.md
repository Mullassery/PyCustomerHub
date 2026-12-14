# PyOutreach

[PyOutreach](https://github.com/Mullassery/PyOutreach) runs customer journeys and sends their messages. PyCustomerHub owns profiles, identity, events, audiences and consent. PyCustomerHub knows who the customer is; PyOutreach decides what happens next.

## How data flows

```
PyCustomerHub ──audience changes──▶ PyReverseETL ──signed webhook, retries, DLQ, replay──▶ PyOutreach
      ▲                                                                                       │
      └──────────────── profile and consent lookups (read on demand, never copied) ──────────┘
```

| Step | From → to | What | How |
|---|---|---|---|
| 1 | PyCustomerHub → PyReverseETL | Audience entries and exits | PyReverseETL reads the `pyoutreach_audience_changes` view |
| 2 | PyReverseETL → PyOutreach | The same rows | Webhook to `/v1/sources/pyreverseetl/audience-changes`, with retries, DLQ and replay |
| 3 | PyOutreach → PyCustomerHub | Profile and consent | `GET /profiles/{id}`, `POST /consent/decisions`, when a message is about to go |
| — | PyCustomerHub → PyOutreach | Events, merges, erasures | Signed notices from the worker (`PCH_OUTREACH_URL`) |

PyReverseETL is the only route for audiences. The direct notices carry what the
view does not: events that trigger journeys, and merges and erasures that must
reach PyOutreach at once.

## Who owns what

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

## What PyOutreach reads

PyOutreach keeps no second profile store when it is connected. It asks, at the moment it needs the answer:

| Call | Used for | Answer |
|---|---|---|
| `GET /profiles/{id}?tenant_id=` | Personalising a message, journey conditions | The profile's `mixins`. PyOutreach checks `tenant_id` matches and treats 404 as no profile |
| `POST /consent/decisions` with `tenant_id`, `profile_id`, `action` | Before every message | `allowed` and `reasons`. Transactional messages need no consent, but a processing restriction still stops them |

Both use a `writer` API key for the tenant. Only PyOutreach run without `PYOUTREACH_HUB_URL` keeps customers of its own.

## Audiences: through PyReverseETL

```bash
pyreverseetl create-workflow audiences "Audience changes" postgres pyoutreach_audience_changes \
  --source-config '{"host": "db", "port": 5432, "database": "pch", "username": "reader", "password": "..."}'
pyreverseetl create-activation to_pyoutreach audiences webhook \
  --dest-config '{"url": "https://outreach.example/v1/sources/pyreverseetl/audience-changes", "auth": {"type": "bearer", "token": "<ingest key>"}}'
pyreverseetl execute to_pyoutreach --idempotency-store sent.db --dlq-store dlq.db
```

Run `execute` on a schedule. For the first load of an existing audience, add
`?seed=true` to the URL: members are recorded and no journey starts. PyOutreach
orders changes per customer and audience, so a resend or an older row never
undoes a newer one. The view is defined in PyOutreach's
[`docs/pyreverseetl_source.sql`](https://github.com/Mullassery/PyOutreach/blob/main/docs/pyreverseetl_source.sql).

## Connect the direct notices

On PyCustomerHub's worker:

| Setting | |
|---|---|
| `PCH_OUTREACH_URL` | PyOutreach's address. Unset, nothing is queued or sent |
| `PCH_OUTREACH_SECRET` | Signs the notices. The same value as PyOutreach's `PYOUTREACH_HUB_WEBHOOK_SECRET` |

On PyOutreach, set `PYOUTREACH_HUB_URL` and `PYOUTREACH_HUB_API_KEY` (a `writer` key for the tenant).

## What PyOutreach is told

Every accepted event, merge and erasure, for all tenants. Audience entries and exits are not sent this way (migration `0025`): without PyReverseETL, PyOutreach hears of none. An event is sent as its id, type, time and `data`, without its identity claims or context.

Notices wait in `outreach_outbox` until PyOutreach accepts them, so neither side has to be up. One that PyOutreach refuses as invalid stays there with `failed_at` and `last_error` set.

Only changes made after connecting are sent. People already in an audience reach PyOutreach through the PyReverseETL seed load above.

## Moving from the engine that was here

Migration `0024` removes the old tables, and stops if any has data. Before upgrading:

1. Let running journeys finish on the old version, or accept that they end.
2. Save what you want to keep: `api config-export --out old.yaml` for definitions, `pg_dump` for history.
3. Rebuild each journey in PyOutreach, and rehearse it in a sandbox.
4. Empty the tables, then start the new version:

```sql
TRUNCATE messages_sent, contact_policies, journey_run_events, journey_runs, journeys, message_templates, channels;
```

| Was | In PyOutreach |
|---|---|
| `wait` | `delay`, or `wait_for_event` |
| `condition` | `condition` |
| `action` with a channel and template | `message` |
| `split` | `split` |
| contact policy | contact limit |
| `{{core/person@1.0.first_name}}` | `{{ profile["core/person@1.0"].first_name }}` |

A `config-export` file from before this change has tables that `config-import` now refuses. Delete its `journeys`, `channels`, `message_templates` and `contact_policies` sections first.
