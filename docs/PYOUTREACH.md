# PyOutreach

[PyOutreach](https://github.com/Mullassery/PyOutreach) runs customer journeys and sends their messages. PyCustomerHub owns profiles, identity, events, audiences and consent. PyCustomerHub knows who the customer is; PyOutreach decides what happens next.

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

## Connect

On PyCustomerHub's worker:

| Setting | |
|---|---|
| `PCH_OUTREACH_URL` | PyOutreach's address. Unset, nothing is queued or sent |
| `PCH_OUTREACH_SECRET` | Signs the notices. The same value as PyOutreach's `PYOUTREACH_HUB_WEBHOOK_SECRET` |

On PyOutreach, set `PYOUTREACH_HUB_URL` and `PYOUTREACH_HUB_API_KEY` (a `writer` key for the tenant).

## What PyOutreach is told

Every accepted event, audience entry and exit, merge and erasure, for all tenants. An event is sent as its id, type, time and `data`, without its identity claims or context.

Notices wait in `outreach_outbox` until PyOutreach accepts them, so neither side has to be up. One that PyOutreach refuses as invalid stays there with `failed_at` and `last_error` set.

Only changes made after connecting are sent. To load the people already in an audience, sync the `pyoutreach_audience_changes` view with PyReverseETL, using `?seed=true`. That view can also replace the audience notices for good.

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
