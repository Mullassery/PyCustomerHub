# Merge policy: when sources disagree

A customer's data reaches PyCustomerHub from several places. The CRM sends
the record a sales or support team keeps. The web, iOS and Android SDKs send
a constant stream from the person's own devices. Back-office systems such as
billing send their own view. These often disagree: the CRM has one email,
the app another; the CRM leaves the phone blank and the app knows it.

The merge policy decides which value the unified profile keeps, field by
field, and keeps a record of what it did not keep.

```
anonymous sessions ─┐
                    ├─ identity resolution ─ merge policy ─ unified profile ─ audiences ─ exports
identified sessions ┘        (who)              (what)
```

Identity resolution decides that two sets of data belong to the same person.
The merge policy decides what that person's profile says. Audiences are
evaluated on the result, and exports read audience membership.

## The default

A tenant that has registered no policy gets:

```json
{ "strategy": "SOURCE_PRIORITY", "config": { "sources": ["@crm", "@other", "@streaming"] } }
```

- The **CRM is the system of record**: a newer value from the web or a phone
  does not replace what the CRM says.
- **Other server-side sources** (billing, back-office imports) come next.
- The **web and mobile streams** come last. Between two of them the most
  recent change wins.
- A source that sends nothing for a field never erases another source's
  value (see *Empty values*), so the streams still fill in what the CRM
  leaves blank.

If the app, not the CRM, should own some fields (device details, the push
token), register a `FIELD_LEVEL` policy for them.

## Naming sources

An entry in `sources` or `trust` can be:

| Entry | Matches | Example |
|---|---|---|
| a source name | `source.name` of the event | `squid-webhook`, `ios-sdk` |
| a source type | `source.type` of the event | `squid-crm`, `web`, `android` |
| `@crm` | any type containing `crm` | `squid-crm` |
| `@streaming` | `web`, `ios`, `android`, `http-tracking` | the device and tracking SDKs |
| `@other` | every other type | `billing`, server integrations |

Values recorded before source types were stored have an empty type and match
by name only.

## Strategies

| Strategy | Winner | Config |
|---|---|---|
| `SOURCE_PRIORITY` | the first matching entry in `sources`; unlisted sources come last | `{"sources": [...]}` |
| `LATEST_TIMESTAMP` | the most recent observation | none |
| `EARLIEST_TIMESTAMP` | the first observation (e.g. the first anonymous id) | none |
| `MOST_TRUSTED_SOURCE` | the highest score in `trust` (0 to 1); unlisted sources score 0; a source's own entry beats its type's, which beats its group's | `{"trust": {"@crm": 0.9, "ios": 0.6}}` |
| `FIELD_LEVEL` | a different rule per field | see below |

`CONFIDENCE_WEIGHTED` and `CUSTOM` are reserved names; a policy using either is
rejected when registered.

Ties under any rule go to the most recent observation, then the source name,
then the value, so replaying the same events always produces the same
profile.

### Per-field rules

```json
{
  "strategy": "FIELD_LEVEL",
  "config": {
    "default": { "strategy": "SOURCE_PRIORITY", "sources": ["@crm", "@other", "@streaming"] },
    "fields": {
      "core/contact@1.0.email": { "strategy": "SOURCE_PRIORITY", "sources": ["@crm"] },
      "core/device@1.0.*": { "strategy": "SOURCE_PRIORITY", "sources": ["@streaming"] },
      "core/identity@1.0.anonymous_id": { "strategy": "EARLIEST_TIMESTAMP" }
    }
  }
}
```

A field is `{mixin_key}.{field_path}`. The rule used is the exact field, then
`{mixin_key}.*`, then `default` (latest timestamp if there is no default).
Provenance records which rule decided, e.g. `FIELD_LEVEL:SOURCE_PRIORITY`.

## Time

"Latest" and "earliest" use the event's own `timestamp`, not the time it was
processed. A CRM sync that arrives an hour late cannot pass for newer data
than what the app sent in between. A timestamp in the future (a device with
a wrong clock) is treated as the time of processing.

## Empty values

`null`, an empty or blank string, `[]` and `{}` carry no information. They
never replace a real value, whatever the policy says. A field with only
empty values still records one. A tenant whose CRM clears fields on purpose
can set `"empty_values_overwrite": true` in the policy config.

## Corrections

A value written by a data-subject rectification (source `dsr`) holds against
anything observed before it, whatever the policy, so an old CRM record cannot
undo a correction. A change observed after the correction is applied as
normal.

## Anonymous to identified

When an event links an anonymous session to a known person, identity
resolution merges the two profiles. The worker then folds the merged
profile into the survivor:

1. Each of the merged profile's fields is run through the policy against the
   survivor's value. Fields only the merged profile had are carried over.
2. Disagreements are recorded as conflicts with reason `profile_merge`.
3. The merged profile's events are linked to the survivor, so its browsing
   history counts toward event-based audience conditions. Event bodies are
   not changed.
4. The merged profile leaves every audience it was in (an `exited` membership
   event is logged), so the same person is never exported twice, and the
   survivor is evaluated with its combined attributes.
5. The merged profile row is removed. The identity audit trail keeps the
   record that the merge happened.

A manual merge (`POST /profiles/{id}/merge`) does the same. If the worker
stops between the identity merge and the fold, the next event for that
person finds the unfolded profile through the identity audit trail and
finishes the job. The same check repairs merges made before this behaviour
existed.

## Seeing conflicts

Every disagreement is kept whichever side won, with both values, their
sources and observation times, the rule that decided, and whether it came
from a new event or a profile merge. Repeats and empty values are not
conflicts.

- `GET /profiles/{id}/conflicts?limit=100`
- The **Source conflicts** table on the profile page of the viewer UI.

Use it to tune the policy: a field where the app keeps losing to an outdated
CRM value is a candidate for a per-field rule.

## API

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/merge-policies` | register `{tenant_id, name, strategy, config}`; validated first, then active for events processed from now on |
| `GET` | `/merge-policies/active?tenant_id=` | the policy in force (the default if none is registered) |
| `GET` | `/profiles/{id}/conflicts` | recorded disagreements |
| `POST` | `/profiles/{id}/merge` | manual merge; returns `fields_taken`, `conflicts`, `events_moved` |

The JS SDK has `registerMergePolicy`, `getActiveMergePolicy` and
`getProfileConflicts`.

## Limits

- A new policy applies to events processed after it is registered. Existing
  profiles are not recomputed; replaying events through the worker does that.
- Only the winning value and recorded conflicts are kept, not every value
  ever observed for a field.
- Running journeys move to the survivor in PyOutreach, which is told about each
  merge when it is connected.
- Splitting a profile (`POST /profiles/{id}/split`) still moves only the
  identity link, not field values.

The Postgres-backed tests in `crates/profile/tests/merge_policy_pg.rs` run
when `PCH_TEST_DATABASE_URL` points at a database with `migrations/`
applied, and are skipped otherwise.
