# HTTP Server

`corrobore-http-server` is an Axum service exposing the runtime to agents and applications. It binds to `127.0.0.1:8080` by default.

This page is the transport and client contract. For the supported operator entry
point and deployment runbooks, start with
[Deployment Modes](deployment-modes.md).

Administrative database operations are available at
`POST /v1/admin/storage/snapshots`, `POST /v1/admin/storage/indexes/rebuild`,
`POST /v1/admin/storage/cleanup`, `POST /v1/admin/storage/export/parquet`, and
`GET /v1/admin/storage/operations`. They require the administrative bearer token;
see [Database operations](database-operations.md) for restore, migration, S3/MinIO,
rollback, cancellation and recovery procedures.

## Authentication and limits

Operational endpoints are public by default on loopback and can be protected
with `CORROBORE_OPERATIONAL_ENDPOINT_POLICY=authenticated`. Every `/v1/*`
route requires:

```http
Authorization: Bearer <CORROBORE_HTTP_AUTH_TOKEN>
```

### Identities and OAuth

Besides the shared token, a protected route accepts:

- **Named tokens.** `CORROBORE_HTTP_BEARER_TOKENS_JSON` (or a file named by `CORROBORE_HTTP_BEARER_TOKENS_FILE`) is a JSON object of actor id to token, for example `{"act-alice":"…","act-importer":"…"}`. An actor id has 1 to 128 letters, digits and `._:@-`. A token has at least 16 characters and belongs to one actor only.
- **OAuth 2.0 access tokens.** Set `CORROBORE_HTTP_OAUTH_ISSUER` (the authorization server, `https`, or `http` on a loopback host) and `CORROBORE_HTTP_OAUTH_AUDIENCE` (this server's resource identifier, such as `https://graph.example`). The server reads the issuer's keys from `CORROBORE_HTTP_OAUTH_JWKS_URL`, or else from its OpenID Connect discovery document, then its RFC 8414 metadata. A token must be a JWT signed with RS256/384/512, PS256/384/512, ES256/384 or EdDSA. It must name the issuer in `iss` and the resource in `aud`, be within `exp` and `nbf` (30 seconds of skew), and carry a `sub`. HMAC and unsigned tokens are refused. `CORROBORE_HTTP_OAUTH_CLIENT_IDS` restricts which clients (`client_id`, else `azp`) are accepted. Keys are cached, and a token naming an unknown key id fetches them again, at most once every `CORROBORE_HTTP_OAUTH_JWKS_MIN_REFRESH_SECONDS` (30). The actor is `principal:<sub>`.

With OAuth enabled, `GET /.well-known/oauth-protected-resource` answers the RFC 9728 metadata without authentication: `resource`, `authorization_servers`, `bearer_methods_supported` and the scopes from `CORROBORE_HTTP_OAUTH_SCOPES`. A 401 carries `WWW-Authenticate: Bearer resource_metadata="https://graph.example/.well-known/oauth-protected-resource"`, with `error="invalid_token"` when a token was refused, so a client knows where to sign in. Without OAuth the document answers 404. OAuth alone is enough to run in `required` mode without a shared token.

### `GET /v1/whoami`

Returns what the credential proves: `actor` (null for the shared token), `client_id`, `method` (`static`, `oauth` or `anonymous`) and `scopes`.

### `GET /.well-known/oauth-protected-resource`

The RFC 9728 metadata described above, without authentication; 404 `OAUTH_NOT_CONFIGURED` when OAuth is not enabled.

### `GET /.well-known/oauth-protected-resource/{*resource_path}`

The same document, for a server published under a path prefix (RFC 9728 inserts the suffix before the resource path).

A named identity owns its writes. Commits written through Cypher, `/v1/graph/edits`, merge, revert, branch creation and reviews record its actor. A body `actor` (or `reviewer`) that names someone else is refused with 403 `ACTOR_MISMATCH`. The shared token keeps naming its actor in the body. Bolt and the SQL interface accept the same credentials as the HTTP routes.

### Graph policy

`CORROBORE_HTTP_POLICY_FILE` names a YAML policy that decides what each actor may do. Without it, every authenticated caller may do everything, as before. With it, a request is allowed only when a rule allows its action. A request without an actor is denied, and so is the shared `CORROBORE_HTTP_AUTH_TOKEN`, unless `CORROBORE_HTTP_POLICY_SHARED_TOKEN_ACTOR` names the actor that token stands for. A policy needs `required` authentication.

```yaml
version: 1
groups:
  readers: [act-reader, principal:alice]
  writers: [act-importer]
protected_branches: [main]
rules:
  - id: readers-read
    allow:
      actors: { group: readers }
      actions: [read]
      branch_scope: any
  - id: writers-change-drafts
    allow:
      actors: { group: writers }
      actions: [change, review]
      branch_scope: unprotected
  - id: writers-open-drafts
    allow:
      actors: { group: writers }
      actions: [branch_create]
      target_branch_scope: unprotected
  - id: maintainers
    allow:
      actors: { ids: [act-maintainer] }
      actions: [branch_merge, branch_delete]
      target_branch_scope: any
```

`actors` is a `group`, a list of `ids`, or `any` (every authenticated actor). `branch_scope` limits a rule to the branch an action reads or writes: `any`, `protected` or `unprotected`. `target_branch_scope` limits it to the branch a creation, merge or deletion targets. A rule sets at most one of them. A rule without a scope allows the action on every branch. Rules only allow; nothing forbids, so their order does not matter. The file compiles to Cedar and is validated against Corrobore's Cedar schema at startup. An invalid file stops the server.

| Action | Routes |
| :--- | :--- |
| `read` | Cypher reads, history, branches, diff, changes, records, nodes, schema, reviews list, search, seeds, NLQ, embeddings, content reads, explorer, OpenCTI reads |
| `change` | Cypher writes, `/v1/graph/edits`, revert, memory operations, imports, reconciliations, claims decisions, content uploads, OpenCTI writes |
| `review` | `POST /v1/graph/reviews`; a `/v1/graph/edits` batch holding a status edit (on top of `change`) |
| `export` | STIX export, snapshots, Parquet export |
| `branch_create` | `POST /v1/graph/branches`: the source branch (or the branch that wrote `from_commit`) and the new branch as target |
| `branch_merge` | `POST /v1/graph/merge`: `source` and `target` |
| `branch_delete` | `DELETE /v1/graph/branches/{name}`: the branch as target |
| `maintain` | `POST /v1/admin/storage/indexes/rebuild` |
| `reclaim` | `POST /v1/admin/storage/cleanup` |
| `invoke_query` | Stored queries |
| `admin` | Operation status, domain-provider status, OpenCTI authority and routing rollback |
| `config_manage` | `POST /v1/cluster/deployments`, `GET /v1/cluster/status` |
| `model_call` | `POST /v1/model/complete` |

A read with only `commit` (no `branch`), the branch list, and routes that touch no branch (content, NLQ, embeddings) are graph-wide: only a rule without a scope, or with scope `any`, allows them. Admin routes keep accepting `CORROBORE_HTTP_ADMIN_AUTH_TOKEN`; under a policy they also accept any credential whose actor the policy allows the action. A denial answers 403 `POLICY_DENIED` naming the actor, the action and the branch, never the rules.

### `GET /v1/graph/access`

`GET /v1/graph/access?branch=&target_branch=` reports what the caller's credential may do: `actor_id`, `graph_wide` (allowed with no branch), and `actions` on `branch` (with `target_branch`, also `branch_create` and `branch_merge` from `branch` into it). Without a policy every action is listed.

Check a policy before installing it:

```bash
corrobore policy validate --file graph.policy.yaml
corrobore policy test --file graph.policy.yaml --tests policy.tests.yaml
corrobore policy explain --file graph.policy.yaml --actor act-importer --action change --branch drafts
```

A test file holds `version: 1` and `cases`, each with `id`, `actor`, `action`, optional `branch` and `target_branch`, and `expect: allow` or `deny`. `test` exits 1 when a case fails; `explain` prints the decision and the rules that allow it.

Bearer values are compared in constant time. Protected routes share a global token-bucket rate limiter. Standard JSON routes and STIX import routes have separate body limits. Request tracing excludes headers so the token is not written to logs.

Every response includes `X-Request-Id` and `X-Correlation-Id`. A client may
provide a log-safe `X-Request-Id` of at most 128 characters; otherwise the
server generates a UUID. Structured request logs and JSON error envelopes carry
that same identifier.

Success responses generally use `{ "ok": true, "result": ... }`. Errors use:

```json
{ "ok": false, "correlation_id": "5bf2...", "error": { "code": "INVALID_REQUEST", "message": "..." } }
```

Application errors use the JSON envelope above. Transport middleware can reject a request before a handler runs: missing/invalid auth returns 401, rate limiting returns 429, oversized bodies return 413, and handler timeouts return 504 with code `REQUEST_TIMEOUT`.

## Configuration

| Variable | Default | Description |
| :--- | :--- | :--- |
| `CORROBORE_HTTP_AUTH_TOKEN` | required unless named tokens or OAuth are set | Non-empty shared Bearer token for protected routes. |
| `CORROBORE_HTTP_AUTH_MODE` | `required` | Authentication policy: `required` or explicit loopback-only `local-insecure`. |
| `CORROBORE_HTTP_AUTH_TOKEN_FILE` | unset | Protected file containing the bearer token; mutually exclusive with `CORROBORE_HTTP_AUTH_TOKEN`. |
| `CORROBORE_HTTP_ADMIN_AUTH_TOKEN` | unset | Optional dedicated Bearer token for admin-only endpoints (for example `/v1/admin/domain-providers/status`). |
| `CORROBORE_HTTP_ADMIN_AUTH_TOKEN_FILE` | unset | Protected file containing the admin bearer token; mutually exclusive with `CORROBORE_HTTP_ADMIN_AUTH_TOKEN`. |
| `CORROBORE_HTTP_BEARER_TOKENS_JSON` | unset | JSON object of actor id to token; each token authenticates as its actor. See [Identities and OAuth](#identities-and-oauth). |
| `CORROBORE_HTTP_BEARER_TOKENS_FILE` | unset | Protected file holding that JSON object; mutually exclusive with `CORROBORE_HTTP_BEARER_TOKENS_JSON`. |
| `CORROBORE_HTTP_OAUTH_ISSUER` | unset | Authorization server whose JWT access tokens are accepted. |
| `CORROBORE_HTTP_OAUTH_AUDIENCE` | required with an issuer | Resource identifier of this server; tokens must carry it in `aud`. |
| `CORROBORE_HTTP_OAUTH_JWKS_URL` | discovered | Key set of the issuer, when discovery is not available. |
| `CORROBORE_HTTP_OAUTH_SCOPES` | unset | Scopes advertised in the resource metadata, space- or comma-separated. |
| `CORROBORE_HTTP_OAUTH_CLIENT_IDS` | unset | Only tokens issued to these clients are accepted. |
| `CORROBORE_HTTP_OAUTH_JWKS_MIN_REFRESH_SECONDS` | `30` | Shortest pause between two key-set fetches caused by an unknown key id. |
| `CORROBORE_STORAGE_COLD_TIER_URL` | unset | Lance cold tier for pruned history (builds with `lance-cold-tier`); see [Lance cold tier](#lance-cold-tier). |
| `CORROBORE_STORAGE_COLD_TIER_ENDPOINT` | unset | S3-compatible endpoint of the cold tier. |
| `CORROBORE_STORAGE_COLD_TIER_ALLOW_HTTP` | `false` | Allow a plain-HTTP cold tier endpoint. |
| `CORROBORE_HTTP_POLICY_FILE` | unset | YAML graph policy deciding what each actor may do; see [Graph policy](#graph-policy). |
| `CORROBORE_HTTP_POLICY_SHARED_TOKEN_ACTOR` | unset | Actor the shared `CORROBORE_HTTP_AUTH_TOKEN` stands for under a policy; without it that token is denied. |
| `CORROBORE_MEMORY_WORKSPACE_ID` | `workspace--standalone-default` | Trusted workspace for high-level memory operations; clients cannot override it in JSON. |
| `CORROBORE_MEMORY_ACTOR_ID` | `actor--standalone-client` | Trusted authenticated actor attribution for high-level memory mutations and traces. |
| `CORROBORE_MEMORY_AGENT_ID` | unset | Optional trusted agent attribution for high-level memory operations. |
| `CORROBORE_MEMORY_SESSION_ID` | `session--standalone-api` | Trusted session attribution for high-level memory operations. |
| `CORROBORE_MEMORY_PERMISSIONS` | `read,write,trace,forget,consolidate` | Independently enabled high-level capabilities; omit a capability to deny it after bearer authentication. |
| `CORROBORE_HTTP_HOST` | `127.0.0.1` | Bind host. Set `0.0.0.0` deliberately for containers or remote access. |
| `CORROBORE_HTTP_PORT` | `8080` | Bind port. |
| `CORROBORE_HTTP_SESSION_STORE_DIR` | `.corrobore-runtime` | Durable session-state directory. |
| `CORROBORE_HTTP_LOG_DIR` | `<session store>/logs` | Structured JSONL log directory. |
| `CORROBORE_HTTP_REQUEST_TIMEOUT_MS` | `30000` | Query/import/export/validation timeout. |
| `CORROBORE_HTTP_SHUTDOWN_TIMEOUT_MS` | `5000` | Configured graceful-shutdown budget. |
| `CORROBORE_HTTP_SESSION_IDLE_TTL_MS` | `0` | Idle auto-stop TTL; `0` disables expiration. |
| `CORROBORE_HTTP_MAX_BODY_BYTES` | `2097152` | Standard protected-route body limit (2 MiB). |
| `CORROBORE_HTTP_IMPORT_MAX_BODY_BYTES` | `33554432` | STIX import and OpenCTI transactional-write body limit (32 MiB). |
| `CORROBORE_HTTP_CORS_ALLOWED_ORIGINS` | unset | Comma-separated exact origins (`https://viewer.example`, `http://localhost:5173`) allowed to call the server from a browser. Preflights are answered before authentication; responses expose `Content-Range`, `ETag` and `Accept-Ranges`. `*`, paths and credentials are refused; unset sends no CORS headers. |
| `CORROBORE_HTTP_CONTENT_MAX_BYTES` | `67108864` | `POST /v1/content` body limit (64 MiB). |
| `CORROBORE_HTTP_CONTENT_INLINE_MAX_BYTES` | `16384` | Largest text or JSON content kept inline instead of offloaded. |
| `CORROBORE_HTTP_CONTENT_STORE_URL` | unset | Object store for offloaded content; see [Content plane](#content-plane). |
| `CORROBORE_EMBEDDING_PROVIDER` | `none` | `hashing` or `http` enables `POST /v1/embeddings` and embedding-backed seed search; see [Embedding-backed seeds](#embedding-backed-seeds). |
| `CORROBORE_EMBEDDING_DIMENSIONS` | `256` | Vector size of the `hashing` provider (1 to 8192). |
| `CORROBORE_EMBEDDING_ENDPOINT`, `CORROBORE_EMBEDDING_MODEL` | unset | OpenAI-compatible endpoint and model of the `http` provider; both required by it. |
| `CORROBORE_EMBEDDING_API_KEY` | unset | Bearer key of the `http` provider; `CORROBORE_EMBEDDING_API_KEY_FILE` reads it from a file. |
| `CORROBORE_EMBEDDING_TIMEOUT_MS` | `10000` | Timeout of one `http` embedding call. |
| `CORROBORE_S3_REGION`, `CORROBORE_S3_ENDPOINT` | unset | Region and S3-compatible endpoint of an `s3://` content store; credentials come from `CORROBORE_S3_ACCESS_KEY`, `CORROBORE_S3_SECRET_KEY` and `CORROBORE_S3_SESSION_TOKEN` (or their `_FILE` variants). |
| `CORROBORE_OPENCTI_SYNC_MAX_OPERATIONS` | `512` | Maximum mutations admitted in one OpenCTI synchronization or transactional-write batch. |
| `CORROBORE_OPENCTI_SYNC_MAX_REPLAY_IDENTITIES` | `4096` | Bounded replay identities, dead-letter diagnostics, and write-reconciliation records retained durably. |
| `CORROBORE_OPENCTI_SHADOW_REFERENCE_ENDPOINT` | unset | Fixed Knowledge Data Engine endpoint backed by the reference Elasticsearch/OpenSearch provider. |
| `CORROBORE_OPENCTI_SHADOW_REFERENCE_VERSION` | `unconfigured` | Explicit provider version retained in every comparison report. |
| `CORROBORE_OPENCTI_SHADOW_REFERENCE_AUTH_TOKEN` | unset | Optional inline reference-provider bearer token; prefer the file source. |
| `CORROBORE_OPENCTI_SHADOW_REFERENCE_AUTH_TOKEN_FILE` | unset | Protected file containing the reference-provider bearer token. |
| `CORROBORE_OPENCTI_SHADOW_RELEASE` | package version | Bounded Corrobore release label used by parity and latency metrics. |
| `CORROBORE_OPENCTI_SHADOW_SAMPLE_BASIS_POINTS` | `0` | Deterministic fallback sample rate from `0` through `10000`. |
| `CORROBORE_OPENCTI_SHADOW_MAX_CONCURRENCY` | `4` | Independent shadow and primary-write concurrency ceiling; excess work receives explicit backpressure. |
| `CORROBORE_OPENCTI_SHADOW_TIMEOUT_MS` | `2000` | Independent shadow, canonical write and reference-projection deadline. |
| `CORROBORE_OPENCTI_SHADOW_MAX_REPORTS` | `10000` | Bounded durable privacy-safe report retention. |
| `CORROBORE_OPENCTI_SHADOW_SAMPLING_POLICY_FILE` | unset | JSON rules selecting environment, operation, query class, entity, organization, tenant, cohort, and percentage. |
| `CORROBORE_OPENCTI_SHADOW_BASELINE_FILE` | unset | JSON list of exact divergence fingerprints with required owner and expiry. |
| `CORROBORE_OPENCTI_READ_ROUTING_POLICY_FILE` | unset | Validated progressive routing policy; unset defaults to reference-only. |
| `CORROBORE_OPENCTI_READ_ROUTING_MAX_AUDITS` | `10000` | Bounded durable provider-decision audit retention. |
| `CORROBORE_HTTP_RATE_LIMIT_PER_SECOND` | `50` | Sustained global protected-route rate. |
| `CORROBORE_HTTP_RATE_LIMIT_BURST` | `200` | Global burst allowance. |
| `CORROBORE_HTTP_WEB_DIR` | unset | Optional directory containing the production explorer build. Unset keeps API-only mode. |
| `CORROBORE_DOMAIN_PROVIDER_DIR` | unset | Trusted root containing native domain provider libraries. Must be configured with the manifest file. |
| `CORROBORE_DOMAIN_PROVIDER_MANIFEST_FILE` | unset | Strict JSON manifest pinning provider domains, relative paths, SHA-256 digests, required policy, and capabilities. Must be configured with the provider directory. |
| `CORROBORE_STORAGE_MODE` | `ephemeral` | Runtime graph storage mode (`ephemeral` or `persistent`). |
| `CORROBORE_STORAGE_DIR` | unset | Required when `CORROBORE_STORAGE_MODE=persistent`; graph storage root path. |
| `CORROBORE_STORAGE_REQUIRE_FSYNC` | `false` in `ephemeral`, `true` in `persistent` | Durability control for persistent writes. |
| `CORROBORE_STORAGE_STRICT_RECOVERY` | `false` in `ephemeral`, `true` in `persistent` | When enabled, validates all required append logs and rebuilds derived catalog metadata before readiness. |
| `CORROBORE_STORAGE_MAX_HOT_NODES` | `16384` | Maximum node payloads admitted into one persistent request projection. |
| `CORROBORE_STORAGE_MAX_HOT_RELATIONSHIPS` | `32768` | Maximum relationship payloads admitted into one persistent request projection. |
| `CORROBORE_STORAGE_MAX_WARM_ADJACENCY_ENTRIES` | `65536` | Maximum lightweight adjacency entries retained for one persistent request projection. |
| `CORROBORE_STORAGE_VECTOR_INDEX` | `auto` | Vector search index: `exact`, `hnsw`, or `auto` (exact below `CORROBORE_STORAGE_VECTOR_HNSW_MIN_VECTORS` vectors, HNSW from there). |
| `CORROBORE_STORAGE_VECTOR_HNSW_MIN_VECTORS` | `10000` | Vectors from which `auto` switches from the exact index to HNSW. |
| `CORROBORE_OPERATIONAL_ENDPOINT_POLICY` | `public` | `public` or `authenticated`; non-loopback binds require `authenticated`. |
| `CORROBORE_TLS_ENABLED` | `false` | Enables HTTPS. Non-loopback binds require TLS. |
| `CORROBORE_TLS_CERTIFICATE_FILE` | unset | PEM certificate chain loaded and validated at startup. |
| `CORROBORE_TLS_PRIVATE_KEY_FILE` | unset | PEM private key loaded and matched to the certificate at startup. |

TLS material and token files are re-read on restart, making process restart the
rotation boundary without any graph-data migration. Invalid, unreadable,
mismatched, expired, or not-yet-valid TLS material prevents startup. Effective
configuration, diagnostics, logs, and metrics never include token or private-key
contents.

The binary loads `.env`, supports `-v`/`-vv` verbosity, and honors `RUST_LOG` as the logging-filter override. Provider configuration is fail-fast: a missing required library, path escape, digest mismatch, incompatible ABI, invalid metadata, missing capability, creation failure, or unhealthy response prevents the HTTP listener from starting. See [the manifest example](../examples/domain-providers.json).

Corrobore evaluates no license. The signed-license variables
`CORROBORE_HTTP_LICENSE_PEM`, `CORROBORE_HTTP_LICENSE_PEM_FILE`,
`CORROBORE_HTTP_LICENSE_PUBLIC_KEY_PEM`,
`CORROBORE_HTTP_LICENSE_PUBLIC_KEY_PEM_FILE`, and
`CORROBORE_HTTP_LICENSED_MODULES` are removed: startup fails with
`invalid environment variable` naming the first one still set, so a leftover
license configuration is never silently ignored. Remove them when upgrading.

Persistent mode acquires an exclusive process-lifetime filesystem lock before
storage creation or recovery. Only one server can own a storage directory at a
time. Manifest incompatibility and unsafe recovery state prevent the listener
from becoming ready; see the [standalone server ownership and recovery
contract](standalone-server.md#persistent-directory-ownership-and-recovery).

## `GET /health/live`

Returns `200` whenever the HTTP event loop can answer. It deliberately does not
claim that storage or application dependencies are ready.

## `GET /health/ready`

Returns `200` with `ready: true` only after engine initialization and storage
recovery complete and while the lifecycle accepts requests. It returns `503`
before initialization and during draining, stopped, or failed states.

```json
{
  "status": "ready",
  "ready": true,
  "service": "corrobore-http-server",
  "lifecycle_state": "ready",
  "checks": {
    "engine_initialized": true,
    "storage_recovered": true,
    "accepting_requests": true
  }
}
```

## `GET /version`

Returns the crate version, source revision, build target, supported storage
versions and record formats, and the active persistent format when applicable.
The response is deterministic for a build and never includes configuration or
secrets.

## `GET /health` (deprecated)

Returns service name, crate version, lifecycle state, uptime, cumulative/recent idle-session expiration metrics, and durability diagnostics (mode controls, validated storage version and record format, WAL size/lag, checkpoint age, compaction backlog, recovery outcome). Compatibility fields are `null` in ephemeral mode. Health and metrics remain observable during draining; new non-operational requests receive `SERVICE_DRAINING`.

This compatibility endpoint includes `Deprecation: true` and a successor link
to `/health/ready`.

```json
{
  "status": "ok",
  "service": "corrobore-http-server",
  "version": "0.3.3",
  "lifecycle_state": "ready",
  "storage_mode": "ephemeral",
  "uptime_ms": 1200,
  "session_ttl_metrics": {
    "total_expired_sessions": 0,
    "expired_last_5m_sessions": 0
  },
  "domain_providers": {"configured": 3, "ready": 3},
  "durability": {
    "controls": {
      "require_fsync": false,
      "strict_recovery": false
    },
    "storage_version": null,
    "record_format": null,
    "wal_bytes": 0,
    "wal_lag_sequences": 0,
    "checkpoint_sequence": null,
    "checkpoint_age_seconds": null,
    "compaction_backlog_bytes": 0,
    "recovery": {
      "outcome": "ephemeral",
      "manifest_validated": false,
      "required_components_validated": false,
      "catalog_recovered": false,
      "adjacency_storage_recovered": false,
      "warning_count": 0,
      "derived_state_rebuilt": false
    }
  }
}
```

## `GET /metrics`

Returns Prometheus text exposition (`0.0.4`) for build, uptime, sessions,
storage, providers, lifecycle, readiness, active requests, shutdown counters,
and OpenCTI core-read request, P50/P95/P99 latency, page-in, and cache-hit
metrics grouped only by bounded query class. Storage index counts include the
payload-free `node_access` and `relationship_access` projections used to
authorize candidates before page-in.

### Ingestion quality (WS-C)

The same public endpoint exports bounded, aggregate `corrobore_ingestion_*`
gauges. Accuracy requires independently reviewed reference labels; passing a
constraint or promoting a candidate is not proof of semantic correctness.

| Series (after `corrobore_ingestion_`) | Definition |
| --- | --- |
| `extraction_accuracy` | Correct reviewed original candidates / reviewed original candidates; excludes repair versions. |
| `repair_success_rate` | Incorrect-to-correct transitions / fully reviewed repair transitions. |
| `false_repair_rate` | Correct-to-incorrect transitions / fully reviewed repair transitions. |
| `reconciliation_accuracy{outcome="merge\|distinct\|abstain"}` | Decisions matching their expected outcome / reviewed decisions **predicted** as that outcome. This is per-outcome precision, not recall. |
| `abstain_rate` | All recorded abstentions / all recorded decisions, regardless of evaluation coverage. |
| `extraction_count`, `reviewed_extraction_count` | Original candidate population and labeled denominator. |
| `repair_count`, `reviewed_repair_count` | All repair links and links with labels for both endpoints. |
| `successful_repair_count`, `false_repair_count` | Numerators of the two repair rates. |
| `reconciliation_count{outcome="…"}`, `reviewed_reconciliation_count{outcome="…"}` | Observed and reviewed populations, using only the three fixed outcome labels. |
| `snapshot_available` | `1` when the snapshot was read successfully; `0` on lock, storage, evaluation or timeout failure. |

A zero denominator exports `NaN`, not a claim of zero or perfect accuracy.
An observed engine with no abstentions exports `abstain_rate 0`; an engine with
no decisions exports `NaN`. Missing evaluations remain visible in the population
counts and never enter an accuracy denominator. If the snapshot cannot be read,
only its availability sample is emitted for this metric family.

An unsuccessful repair of an already incorrect candidate is neither a success
nor a false repair under these definitions. Similarly, a repair that leaves a
correct candidate correct is neither. The two rates therefore need not sum to
one. Each link in a repair chain is measured once; repeated scrape requests or
identical assessment retries do not create new samples. The seeded over-repairing
fixture has extraction accuracy `0.5`, repair success `0.25`, and false repair
`0.5`, despite all repaired candidates passing their structural constraints.

Ingestion/evaluation adapters record reference labels through
`Graph::record_candidate_assessment(CandidateAssessment::new(candidate_id,
correct, reviewer, reference))` and
`Graph::record_reconciliation_assessment(ReconciliationAssessment::new(record_id,
expected_outcome, reviewer, reference))`, inside the engine's atomic mutation
boundary. `reference` is a nonblank reference to the evaluation evidence or
labeled corpus, and `reviewer` attributes the supplied label. Establishing that
reference independently is the evaluator's responsibility. This issue adds no
HTTP label-writing route or automatic correctness classifier.

One immutable assessment is retained per candidate version or reconciliation
record; an identical retry is accepted and a conflicting assessment is rejected.
Candidate evaluations are joined through the actual predecessor/repair lineage,
so a repair is reviewed only when both versions have labels. Assessments persist
with the governed stores and restoration rejects missing targets and duplicate
labels. Historical decisions remain counted after a merge is undone; undo alone
does not infer an expected outcome or erase an evaluation.

Persistent metric reads use the governed metadata sidecar without warming
canonical node or relationship payloads. The metrics include no candidate,
reviewer, reference, workspace or record identifiers. They describe the retained
graph history, not a sliding time window; counts are gauges because replacing
or restoring the graph can change the observed population.

## Bounded CLI status probe

`corrobore server status` loads the same host, port, and timeout configuration
as `server start`, then probes `/health/ready` and `/version`. Exit code `0`
means ready and compatible, `8` means unavailable or not ready, and `9` means
the operational or storage-compatibility contract is incompatible.

## `POST /v1/cypher/read`

Executes a forced read-only request.

```json
{
  "query": "MATCH (n:ThreatActor) RETURN n LIMIT 10",
  "params": {},
  "workspace_id": "workspace--demo",
  "session_id": "<started-session-uuid>",
  "budget_ref": "budget--interactive"
}
```

Only `query` is required. In persistent mode, `commit` reads at a graph commit
on a read-only projection, and a write there answers
`409 GRAPH_COMMIT_READ_ONLY`. `branch` reads or writes the head of a branch: a
write publishes a commit on that branch only, and answers
`409 GRAPH_COMMIT_PRECONDITION_FAILED` if another write moved the branch
between the read and the commit.
The response then carries `graph_commit_id`, the commit that was read; for
`main` reads and writes it is the head right after the request.

Writes take an optimistic precondition: send the head you read in the
`If-Graph-Commit` header (or `expected_commit` in the body). The write commits
only if the target branch is still at that commit; otherwise it answers
`409 GRAPH_COMMIT_PRECONDITION_FAILED` and changes nothing. A client therefore
always knows how a write ended:

- **committed**: `200`, and `graph_commit_id` is the new head;
- **refused**: a `4xx` with an error code, and nothing was written;
- **unknown**: the connection failed after the request left. Read the branch
  head (`GET /v1/graph/commits?limit=1`) before deciding to resend; never
  resend blindly.

When a real started session id is supplied, the server transitions it through `working`, `processing`, and `idle` (or `degraded` on failure).

The response embeds the typed shared-runtime response, including `status`, `data`, mutation summary, validation errors, warnings, fix hints, budget usage, and audit references when present. `Rejected` and `ValidationFailed` are valid runtime results and can still arrive with HTTP 200; inspect the inner status.

Cypher parameters preserve homogeneous JSON arrays of strings, integers, decimals, or booleans as bounded typed lists of 1 to 8,192 items, enough for an embedding such as a 768-dimension `nomic-embed-text` vector; arrays are never flattened into JSON text. List literals written in the query text stay limited to 256 items, as do `evidence_refs` lists. Mutation summaries distinguish `matched_rows`, `native_fields_changed`, and `property_fields_changed`, alongside created, updated, and deleted node/relationship counts. The reserved fields `confidence`, `status`, and `evidence_refs` address native graph metadata; when such a field is updated, any legacy generic property with the same name is removed and native read-back takes precedence. Cypher confidence uses native `0..=1`; use `0.9` for 90% STIX confidence.

## `POST /v1/cypher/validate`

Parses `{query}` and reports diagnostics without executing anything: no
projection, no engine and no write. Editors can call it on every keystroke.
Prefer it to `mode: "validate"`, which is not a mutation-safety boundary. The
result holds `valid`, `kind` (`read`, `mutation`, `mixed`, or `null` when the
query does not parse), the recognised `clauses`, and `diagnostics`. Each
diagnostic has a `severity`, a `code` and a `message`, plus a `suggestion` when
one exists.

- `error` codes are `EMPTY_QUERY`, `UNSUPPORTED_FEATURE`, `INVALID_SYNTAX` and
  `INVALID_PARAMETER`.
- `UNBOUND_PARAMETER` is a warning: `$name` values are bound when the query
  runs.
- `UNSTRUCTURED_QUERY` is a warning: the clauses were recognised but not their
  structure.

A query that parses also returns its logical `plan`, for Explain: the
`operators` in execution order (`node_scan`, `expand_relationship`, `filter`,
`projection`, `sort`, `skip`, `limit`, `mutation`, `function_call`), the
`query_kind`, and the pattern `bindings` (`variable`, `element` `node` or
`relationship`, and whether it is `projected`). `plan` is `null` when the query
does not parse or its parameters are not bound yet.

```json
{ "operators": ["node_scan", "expand_relationship", "filter", "projection", "limit"], "query_kind": "read", "bindings": [{ "variable": "a", "element": "node", "projected": true }] }
```

Queries longer than 64 KiB answer `400 QUERY_TOO_LARGE`.

## `POST /v1/cypher/write`

Executes a forced mutation request with the same body shape. Host runtime policy still controls whether mutations are permitted.

## `POST /v1/cypher/execute`

Compatibility endpoint accepting `mode: "read" | "write" | "validate" | "auto"`; default `auto` chooses by mutation keywords. Prefer explicit read/write routes for safety. Validate-only mode is affected by issue #228 and is not a mutation-safety boundary.

## `POST /v1/seed/search`

Resolves a natural-language objective into ranked graph seeds.

```json
{
  "objective": "infrastructure linked to the phishing campaign",
  "workspace_id": "workspace--demo",
  "domain_profile": "cti",
  "mode": "hybrid",
  "top_k": 5,
  "score_threshold": 0.2
}
```

Defaults are cross-domain, hybrid retrieval, `top_k=10`, and threshold `0.0`. Profiles are `cti`, `fimi`, `crisis`, or `cross_domain`; modes are `hybrid`, `full_text`, `semantic`, or `vector`. Each candidate includes `node_id`, `score`, and an explanation with rationale, source refs, and boundary notes. Expected 422 errors include `NO_SEED`, `AMBIGUOUS_SEED`, and `OVERBROAD_OBJECTIVE`.

The domain-scoped profiles (`cti`, `fimi`, `crisis`) take their seed semantics from domain packs that are not distributed with Corrobore; requests naming them return `403 FEATURE_NOT_AVAILABLE`. Only `cross_domain` resolves against the core runtime.

### Embedding-backed seeds

With an embedding provider (`CORROBORE_EMBEDDING_PROVIDER=hashing` or `http`)
and persistent storage, the `vector` and `semantic` modes embed the objective
and rank nodes by cosine similarity of their `embedding` property, and the
`hybrid` mode fuses that ranking with BM25 full text by reciprocal rank fusion
(the retrieval of `POST /v1/graph/search/hybrid`). Both read the head of
`main`. The result says how it was resolved:

```json
{ "ok": true, "result": { "retrieval": "vector", "commit_id": "gc…", "candidates": [ … ] } }
```

`retrieval` is `vector`, `hybrid` or `lexical`. The lexical resolver still
answers, with a boundary note saying why, when no provider is configured, in
ephemeral mode, or when no node at `main` carries an embedding. Candidates
scoring below `score_threshold` are dropped (`422 NO_SEED` when none remain);
node embeddings from another provider or of another size return
`422 EMBEDDING_MISMATCH`, and a failing provider `502 EMBEDDING_PROVIDER_FAILED`.

Node embeddings must come from the same provider: compute them with
`POST /v1/embeddings` and store them in the `embedding` property.

### `POST /v1/embeddings`

Embeds up to 256 texts with the configured provider.

```json
{ "texts": ["acme phishing campaign targeting regional banks"] }
```

```json
{ "ok": true, "result": { "provider": "hashing", "dimensions": 256, "vectors": [[0.0, -0.18, …]] } }
```

- `hashing` needs no model: words and character trigrams are hashed (FNV-1a)
  into `CORROBORE_EMBEDDING_DIMENSIONS` buckets and normalized. Similarity is
  lexical and deterministic, not semantic.
- `http` calls an OpenAI-compatible endpoint (`POST {model, input}` →
  `data[].embedding`): a hosted API or a local Ollama, TEI or vLLM server
  running a real embedding model. `CORROBORE_EMBEDDING_ENDPOINT` and
  `CORROBORE_EMBEDDING_MODEL` are required; `CORROBORE_EMBEDDING_API_KEY`
  (or `_FILE`) is sent as a bearer token; redirects are not followed.

Errors: `400 INVALID_EMBEDDING_REQUEST` (no texts, more than 256, or text
without words for `hashing`), `503 EMBEDDING_PROVIDER_NOT_CONFIGURED`,
`502 EMBEDDING_PROVIDER_FAILED`.

## `POST /v1/nlq/compile`

Compiles a French or English request into one validated `nlq/v1` action and
**executes nothing** (see [Natural-Language Queries](nlq.md)). The caller reads
the canonical action, applies its own authorization, and runs it through the
route it already uses: `cypher_read` through `POST /v1/cypher/read`, a
`cypher_write_proposal` through `POST /v1/cypher/write`, preferably on a
branch.

```json
{ "text": "Quels acteurs de menace utilisent le malware \"X-Agent\" ?", "language": "fr", "evidence_refs": [], "allow_writes": false }
```

```json
{
  "ok": true,
  "result": {
    "kind": "cypher_read",
    "language": "fr",
    "canonical": "MATCH (a:ThreatActor)-[r:USES]->(m:Malware) WHERE m.name = 'X-Agent' RETURN a.name LIMIT 50",
    "writes": false,
    "compiler": "template",
    "envelope": { "schema_version": "nlq/v1", "…": "…" }
  }
}
```

`language` is optional (`fr` or `en`; detected otherwise), `evidence_refs`
lists the references the action may cite, and `allow_writes` (default
`false`) lets the compiler propose writes. `clarification_required`, `abstain`
and `unsupported` are answers, not errors. Errors: `400 INVALID_NLQ_REQUEST`
(blank text, more than 4,000 characters, another language, blank or more than
100 evidence references) and `422 NLQ_REJECTED` with the stable rejection code
when validation refuses the envelope.

## `POST /v1/memory/operations`

Executes the versioned, domain-neutral `remember`, `relate`, `recall`, `update`,
`forget`, `consolidate`, or `trace` contract. The request JSON is exactly the
serialized embedded `MemoryRequest`; workspace, actor, agent, session,
permissions, request identity, and correlation identity come from trusted
server configuration and middleware and are rejected if supplied in the
payload. Mutations require `idempotency_key` and return a durability-gated
receipt. `consolidate` accepts the additive `authority_policy` and
`revoked_source_ids` fields that cap fused authority and withdraw sources
without deleting memories. See [High-level Memory Operations](memory-operations.md)
for complete semantics, limits, examples, errors, and compatibility rules.

## `POST /v1/domains/{domain}/validate`

Invokes `node.validate/1` through the common provider registry for the distributed `medical` and `research` domains. The ABI-named `cti`, `fimi`, and `crisis` domains are accepted values, but Corrobore distributes no pack for them: requests naming them return `403 FEATURE_NOT_AVAILABLE` before any provider call. A distributed domain still fails closed when its provider is absent, unhealthy, or missing `node.validate`.

```json
{
  "request_id": "validation--123",
  "workspace_id": "workspace--demo",
  "snapshot_id": "snapshot--current",
  "payload": {"id": "node--123", "labels": ["Condition"]}
}
```

The successful envelope preserves `request_id` and returns provider `status` (`accepted`, `rejected`, or `failed`), structured `issues`, and optional diagnostics. Stable gate errors are `INVALID_DOMAIN`, `FEATURE_NOT_AVAILABLE`, `DOMAIN_PROVIDER_NOT_READY`, and `DOMAIN_PROVIDER_CAPABILITY_MISSING`; invocation failures return `DOMAIN_PROVIDER_ERROR` and timeouts return `REQUEST_TIMEOUT`.

## `GET /v1/admin/domain-providers/status`

Uses the dedicated admin Bearer boundary configured in `CORROBORE_HTTP_ADMIN_AUTH_TOKEN`, independent from the standard `/v1/*` middleware token. It returns no paths, hashes, handles, or configuration secrets, only each loaded provider's `provider_id`, `provider_version`, `domain`, declared capabilities, and `ready` state.

Error behavior:

- `401 AUTH_REQUIRED`: missing `Authorization` header.
- `401 AUTH_INVALID`: invalid admin token.
- `403 ADMIN_AUTH_NOT_CONFIGURED`: server has no `CORROBORE_HTTP_ADMIN_AUTH_TOKEN` configured.

## `POST /v1/admin/storage/snapshots`

Creates a consistent online canonical snapshot through the administrative
Bearer boundary. See [Database operations](database-operations.md) for request,
restore, retention, and object-store rules.

## `POST /v1/admin/storage/cleanup`

Admin token required. Prunes graph history outside a retention window from
`{keep_commits?, keep_seconds?, dry_run?}` (default `keep_commits` 100) and
compacts branch payloads and the WAL behind the latest checkpoint. See
[Database operations](database-operations.md#history-retention).

## Deployment bundles and stored queries

A deployment bundle declares, as files, what a server enforces and offers: its policy and its stored queries. It is a directory holding `cluster.yaml`:

```yaml
version: 1
metadata:
  name: intel
# Optional: the storage root this bundle is meant for; plan and apply refuse another.
storage: /srv/corrobore/intel
policy: graph.policy.yaml
queries: queries/
```

`policy` names a [graph policy](http-server.md#graph-policy) file. `queries` is a directory (every top-level `*.cypher` file, named after its file), a list of files and directories, or explicit `name: { file: path }` entries. Each stored query is one Cypher statement. It is parsed (a read whose structure the parser does not recognise is refused) when the bundle is validated, classified as a read or a write as the engine classifies an `auto` request, and its `$parameters` are listed. Leading `//` comment lines become its description. Unknown fields, missing files, symbolic links, duplicate query names and invalid Cypher fail validation; nothing is applied.

```bash
corrobore cluster validate --config ./intel
corrobore cluster plan --root /srv/corrobore/intel --config ./intel
corrobore cluster apply --root /srv/corrobore/intel --config ./intel --deployment-id 2026-11-15-a --as act-admin
corrobore cluster status --root /srv/corrobore/intel
```

`plan` lists the changes against the applied revision and writes nothing. `apply` writes the revision to `<root>/cluster/applied.json` and appends the deployment to `<root>/cluster/deployments.jsonl`. It takes the storage root's ownership lock, so it is refused while a server runs on that root; the server installs the applied revision when it next starts. A deployment id is applied once: repeating it with the same bundle returns the recorded deployment, and repeating it with a different bundle is refused. Without `--deployment-id`, one is generated.

A running server takes a bundle without a restart.

### `POST /v1/cluster/deployments`

Send `{"deployment_id": "...", "files": {"cluster.yaml": "...", "graph.policy.yaml": "...", "queries/count.cypher": "..."}}` validates the bundle, then applies it and installs its policy and queries for the next requests. A request already admitted finishes under the revision it started with. It needs the `config_manage` action under the policy in force, never under the proposed one, so a bundle cannot grant its author the right to deploy it. The answer lists the changes and the deployment record, with `applied: false` when the id was already applied with the same input. An invalid bundle answers 422 `CLUSTER_BUNDLE_INVALID`, and an id reused with other input answers 409 `DEPLOYMENT_CONFLICT`.

### `GET /v1/cluster/status`

Also needs `config_manage`. Reports the applied revision (name, digest, whether it has a policy, how many queries) and the recorded deployments.

`CORROBORE_HTTP_POLICY_FILE`, when set, takes precedence over the policy of the applied revision. In ephemeral mode a live deployment lasts as long as the process.

### `GET /v1/queries`

Lists the applied stored queries: `name`, `description`, `writes` and `parameters`. It needs `read`.

### `POST /v1/queries/{name}`

Runs a stored query with `{"params": {...}, "branch": "...", "commit": "...", "expect_mutation": false}`. It needs `invoke_query`, plus `read` (or `change` for a writing query) on the branch, records the caller's actor like any write, and answers like `POST /v1/cypher/execute`. `expect_mutation`, when sent, must match the query (409 `QUERY_MODE_MISMATCH` otherwise), so a client never runs a write it took for a read. An unknown name answers 404 `QUERY_NOT_FOUND`.

## Chat model

The viewer's model features (filter a table from a sentence, fill a column, summarize a branch) call a chat model through the server, so the provider key never reaches a browser and a [graph policy](#graph-policy) decides who may spend tokens (`model_call`). Any OpenAI-compatible `chat/completions` endpoint works: OpenAI, OpenRouter, a vLLM or Ollama server.

| Variable | Default | Description |
| :--- | :--- | :--- |
| `CORROBORE_MODEL_ENDPOINT` | unset | Full URL of the `chat/completions` endpoint, such as `http://localhost:11434/v1/chat/completions`. Unset disables the model routes. |
| `CORROBORE_MODEL_NAME` | required with an endpoint | Model name sent to the endpoint. |
| `CORROBORE_MODEL_API_KEY` | unset | Bearer key sent to the endpoint only. |
| `CORROBORE_MODEL_API_KEY_FILE` | unset | Protected file holding that key; mutually exclusive with `CORROBORE_MODEL_API_KEY`. |
| `CORROBORE_MODEL_MAX_TOKENS` | `1024` | Most tokens one answer may use; a request asking for more is capped. |
| `CORROBORE_MODEL_TIMEOUT_MS` | `60000` | Time allowed for one answer. |

### `GET /v1/model`

Reports `configured`, `model` and `max_tokens`, so a client shows its model features only when a model is there. It needs `read`.

### `POST /v1/model/complete`

```json
{"messages": [{"role": "system", "content": "…"}, {"role": "user", "content": "…"}], "max_tokens": 400, "temperature": 0.2, "json": true}
```

`messages` holds 1 to 64 messages (`system`, `user`, `assistant`, the last from the user) and at most 200,000 characters. `json: true` asks for a JSON object and refuses any other answer. The answer is `{text, model, prompt_tokens, completion_tokens, finish_reason}`. Without a model the route answers 404 `MODEL_NOT_CONFIGURED`; a provider error answers 502 `MODEL_PROVIDER_FAILED` with the provider's message, and a slow provider 504 `MODEL_TIMEOUT`. The request and the answer are not logged.

### Lance cold tier

Builds with the `lance-cold-tier` feature (`cargo build --release --features corrobore-http-server/lance-cold-tier`) can keep the history that retention prunes in [Lance](https://lance.org) datasets instead of dropping it (ADR-0023 in the project documents). Set `CORROBORE_STORAGE_COLD_TIER_URL` to a local path, a `file://` URL or an `s3://bucket/prefix` URL. For an S3-compatible service other than AWS, set `CORROBORE_STORAGE_COLD_TIER_ENDPOINT` (and `CORROBORE_STORAGE_COLD_TIER_ALLOW_HTTP=true` for a plain-HTTP endpoint); credentials and region come from the standard AWS environment. A build without the feature refuses these settings at startup.

With a cold tier, `POST /v1/admin/storage/cleanup` and `corrobore server cleanup` first archive the `main` commits they are about to prune, then prune them, under one hold of the store so the archive receives exactly what leaves the hot store. The answer gains a `cold_tier` object (`uri`, `archived`, `already_archived`, `node_rows`, `relationship_rows`). An archive that fails stops the cleanup before anything is pruned; repeating it archives only what is missing.

Archived commits stay readable:

- `GET /v1/graph/commits/{commit_id}` answers a pruned commit from the archive, with `archived: true` and no change list.
- `POST /v1/cypher/read` (and `execute` in read mode) with a pruned `commit` runs on the archived view.
- `GET /v1/graph/cold/commits` lists the archived commits, oldest first, and says whether a cold tier is configured.

### `GET /v1/graph/cold/commits`

Archived commits (`commit_id`, `branch`, `generation`, `parents`, `actor`, `message`, `created_at`), oldest first, with `configured: false` and no commits on a server without a cold tier. It needs `read`.

The archive holds three datasets: `commits.lance`, `nodes.lance` and `relationships.lance`. Each record version is stored once per archive run, as JSON, with the ordinals of the first and last commit of the run that show it. Each run starts with every record of its first commit, so a commit is read from its own run alone. The commit rows are written last; record rows of a run that never wrote its commits are ignored. Branch commits other than `main` are pruned without being archived.

## Content plane

Evidence content is kept apart from the graph (ADR-0021): a record owns a
content handle, and traversals never read the bytes. `POST /v1/content`
places content by the storage policy and returns the handle to store on the
record.

- Text and JSON up to `CORROBORE_HTTP_CONTENT_INLINE_MAX_BYTES` (16 KiB) stay
  **inline**: the handle carries them and the server keeps nothing.
- Anything larger, and all binary content, is **offloaded** to the content
  store, addressed by its SHA-256 (`content--<sha256>`). Identical bytes are
  stored once.

The store is chosen at startup: `CORROBORE_HTTP_CONTENT_STORE_URL`
(`s3://bucket/prefix` with the `CORROBORE_S3_*` variables, `file:///path`,
`memory://`), otherwise `<storage>/content` in persistent mode, otherwise
memory. A URL that cannot be opened fails startup.

### `POST /v1/content`

```bash
curl -sS -X POST http://127.0.0.1:8080/v1/content \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/pdf' \
  --data-binary @report.pdf
```

```json
{
  "ok": true,
  "placement": "offloaded",
  "policy_version": "content-policy-v1",
  "content_id": "content--3f1c…",
  "sha256": "3f1c…",
  "byte_length": 482113,
  "media_type": "application/pdf",
  "backend": "filesystem",
  "handle": { "external": { "content_id": "content--3f1c…", "…": "…" } }
}
```

An empty body or text that is not UTF-8 returns `400 INVALID_CONTENT`; a body
over `CORROBORE_HTTP_CONTENT_MAX_BYTES` returns `413`.

### `GET /v1/content/{content_id}`

The route serves offloaded content with its media type,
`ETag` (the digest) and `Accept-Ranges: bytes`. A single `Range: bytes=…`
returns `206` with `Content-Range`; a range outside the content returns `416`;
multiple ranges or other units return the whole content. The digest is
verified on every read. Errors: `400 INVALID_CONTENT_ID`,
`404 CONTENT_NOT_RETAINED` (never offloaded, including inline content),
`410 CONTENT_ERASED`.

## `POST /v1/admin/storage/export/parquet`

Admin token required. Exports one commit (`commit`, else the head of `branch`,
else `main`) to Apache Parquet files under `destination` on the server, one per
label and relationship type, with a `manifest.json`. See
[Database operations](database-operations.md#object-storage-and-parquet-export).

## `POST /v1/admin/storage/indexes/rebuild`

Rebuilds selected provider-owned indexes from canonical state through the
administrative Bearer boundary. Progress and terminal outcome are visible in
the database-operations status.

## `GET /v1/admin/storage/operations`

Returns bounded status for online snapshot, restore, migration, compaction and
index-rebuild operations without exposing credentials or record payloads.

## `POST /v1/reconciliations`

Record an evidence-cited judgment on existing observation-bound mentions. The
request contains `record` in native `ReconciliationInput` serde form and an
optional `context` object (`workspace_id`, `session_id`, `budget_ref`). Identifiers
inside the record use `{"value":"..."}`; timestamps are RFC 3339 strings. All
three outcomes require evidence from both mentions and contextual support.

```json
{
  "record": {
    "id": {"value": "reconciliation--1"},
    "left": {"value": "mention--1"},
    "right": {"value": "mention--2"},
    "outcome": "Merge",
    "decider": {"Actor": {"value": "analyst--1"}},
    "decided_at": "2026-09-06T12:00:00Z",
    "rationale": "Both observations identify registry C001",
    "evidence": [
      {"Mention": {"mention_id": {"value": "mention--1"}, "feature": "SourceContext"}},
      {"Mention": {"mention_id": {"value": "mention--2"}, "feature": "SourceContext"}}
    ],
    "similarity_hints": []
  }
}
```

The response includes the retained `record` with server-resolved `citations`,
`active`, `resolved_left`, `resolved_right`, original `members`, `undos` and the
first blocking `dependent_record` (or null). A judgment alone does not apply a
merge. Mention creation remains an engine ingestion operation; this endpoint
requires those mentions and their source observations to exist already.

## `GET /v1/reconciliations/{id}`

Inspect the same response without mutation. Each original member retains its
observation ID, offsets, surface form, candidate hints and relation features.
The original judgment and its pinned citations remain available after reversal.
Unknown IDs return `404 RECONCILIATION_NOT_FOUND`.

## `POST /v1/reconciliations/{id}/merge`

Apply an existing `Merge` judgment with an empty JSON body `{}` or an object
containing `workspace_id`, `session_id` and `budget_ref`. `Distinct` and `Abstain`
are not applicable. The left mention's current group becomes the representative
of the joined groups. This groups mention identity in the governed view; it does
not merge arbitrary canonical entity nodes or candidate entity hints.

Every original mention is retained. In the epistemic Cypher projection, the
representative carries `mention_members` containing the full original records;
all observation `HAS_MENTION` links lead to that representative while carrying
their original `mention_id`. Undo reconstructs the separate mentions and links
from these immutable originals. Direct canonical graph records are unchanged.

An exact apply retry is a no-op. Reapplying a reversed judgment is rejected;
record a new evidence-cited judgment instead.

## `POST /v1/reconciliations/{id}/undo`

Reverse an active merge with an attributed, immutable undo record:

```json
{
  "id": "undo--1",
  "actor": "analyst--1",
  "undone_at": "2026-09-06T13:00:00Z",
  "rationale": "The registry reference was misattributed"
}
```

Optional `context` uses the same shape as judgment submission. An exact retry
returns the existing result; a conflicting undo ID or an already reversed target
with a different undo ID returns `400 INVALID_RECONCILIATION_OPERATION`.

The ledger tracks dependencies in mutation order, not caller timestamp order.
A new judgment on either active identity group, or a later application joining
one of those groups, depends on the active merges it used. This includes
`Distinct` and `Abstain` judgments. Unrelated pairs do not block reversal. A
blocking decision returns HTTP 409 without changing state:

```json
{
  "ok": false,
  "error": {
    "code": "DEPENDENT_RECONCILIATION",
    "message": "A later reconciliation depends on this merge",
    "merge_record": "reconciliation--1",
    "dependent_record": "reconciliation--2"
  }
}
```

Applied dependent merges can be undone in reverse order before their parents.
A dependent judgment that has not itself been reversed remains a blocker; this
API deliberately provides no silent cascade or history deletion. Older stored
judgments without ledger events remain unapplied until explicitly applied.
Use the Graph reconciliation methods for ingestion so decision dependencies are
captured; direct governed-store access is a trusted persistence/internal boundary.

All four routes require the configured bearer token. Writes use the engine's
atomic mutation and persistence policy; the merge ledger survives restart with
the governed stores. The supplied actor is an attribution recorded by the
caller, not a separately authenticated user identity.

## `POST /v1/import/candidates`

Stores an immutable extraction proposal in `Shadow` (default) or `Hypothesis`.
No node or relationship is created by submission. `id`, `extraction_run_id`,
`actor`, and the string `raw_payload` are required; identifiers must not be
blank. The decoded payload string is preserved verbatim, including whitespace,
Unicode, and invalid extractor syntax. Validation does not promote a proposal.

```json
{
  "id": "candidate--1",
  "extraction_run_id": "run--1",
  "actor": "actor--extractor",
  "tier": "Shadow",
  "raw_payload": " { \"name\": \"proposed entity\" } \n"
}
```

The response contains `ok`, `candidate`, `tier`, `validation`, and `promotions`. Native
identifiers inside `candidate` are objects such as `{"value":"candidate--1"}`;
`candidate.landing_tier` always records the original destination, while `tier`
reports the current tier. An exact submission retry returns the existing
record (including its current tier if already promoted). Reusing the ID with
a different payload, actor, run, landing tier, or constraint contract is rejected.

These endpoints use the standard Bearer authentication and engine mutation
policy. Mutations accept optional `workspace_id`, `session_id`, and `budget_ref`
context, like other import operations. Persistent storage retains proposals,
promotion receipts, and the original tier audit order across restarts.

### Candidate constraints and targeted feedback

A submission can attach immutable `constraints` to its raw JSON document:

```json
{
  "id": "candidate--1",
  "extraction_run_id": "run--1",
  "actor": "actor--extractor",
  "raw_payload": "{\"name\":null,\"start\":\"2026-09-06T12:00:00Z\",\"end\":\"2026-09-05T12:00:00Z\"}",
  "constraints": [
    {"id":"name-required","field":"/name","rule":{"kind":"required"}},
    {"id":"time-order","field":"/end","rule":{"kind":"temporal_order","after":"/start"}}
  ]
}
```

`field` is an RFC 6901 JSON pointer into the decoded raw document, including
array indices; escape `/` as `~1` and `~` as `~0` within a field name. Rule IDs
must be nonblank and unique. The five rule categories are:

| Category | Rule | Contract |
| --- | --- | --- |
| Schema | `required` | Field exists and is not null. |
| Type compatibility | `type`, `expected` | JSON kind is `string`, `number`, `integer`, `boolean`, `array`, or `object`. |
| Cardinality | `cardinality`, `min`, optional `max` | Array length lies within inclusive bounds. |
| Temporal ordering | `temporal_order`, `after` | Both fields are RFC 3339 timestamps; the addressed time is at or after the counterpart, comparing instants across offsets. |
| Allowed predicates | `allowed_predicates`, `allowed` | String is an exact member of a nonempty vocabulary. |

Validation reads a separate JSON view; stored raw text never changes. With a
nonempty contract, malformed JSON produces the reserved `$json` constraint,
`json_document` rule, and empty field pointer (the whole document). An explicit
`json_document` rule can also require JSON syntax alone. Missing and ill-typed
values fail the applicable rules. Invalid rule definitions are rejected before
storage. Omitted or empty constraints preserve the unconstrained WS-C 1
contract; they do not add domain rules or assert epistemic validity.

Submission, inspection, and repair responses include `validation.valid` and
`validation.failures`. Each failure retains the full `constraint`, exact
failing `field`, `observed` JSON value, `present` flag, and `repeated` flag.
`present: false` distinguishes a missing field from explicit null. A missing
or malformed temporal counterpart is reported at that counterpart's pointer.
These fields let the caller re-extract only the affected portion of the source.

A failing candidate is still retained with HTTP 200 so its raw proposal remains
queryable. Promotion fails with HTTP 422, `CANDIDATE_CONSTRAINTS_FAILED`, and the
same structured `validation` report. The graph-core promotion API enforces the
same gate. Rules validate the retained extraction proposal; the separate
reviewed graph record still undergoes normal graph creation validation.

## `POST /v1/import/candidates/{id}/repairs`

Appends a new candidate version linked to the predecessor addressed by `id`.
The request requires a new `id`, an `extraction_run_id`, `actor`, verbatim
`raw_payload`, and nonempty `caused_by` list naming distinct constraints that
actually failed on the predecessor:

```json
{
  "id": "candidate--2",
  "extraction_run_id": "run--2",
  "actor": "actor--extractor",
  "raw_payload": "{\"name\":\"fixed\",\"start\":\"2026-09-06T12:00:00Z\",\"end\":\"2026-09-06T13:00:00Z\"}",
  "caused_by": ["name-required", "time-order"]
}
```

Constraints and landing tier are inherited and cannot be replaced by the repair
request. Optional workspace/session/budget context and authentication match
submission. The response includes the new candidate, its validation report,
and `candidate.repair` with the predecessor ID and causes. Exact retries return
the same version. Conflicting IDs, invented causes, and repair of promoted
candidates are rejected.

If a rule fails again on the immediate predecessor's repair, its failure has
`repeated: true`; no automatic repair loop runs. Every version remains available
through `GET /v1/import/candidates/{id}`, including the original raw payload,
constraints, extraction run, and predecessor link after restart. A successful
repair remains noncanonical until a separate explicit promotion.

## `GET /v1/import/candidates/{id}`

Returns the immutable `candidate`, current `tier`, `validation` report, and recorded `promotions`.
Unknown candidates return `400 INVALID_CANDIDATE_OPERATION`. The original raw
payload remains available after promotion; reviewed content never replaces it.

## `POST /v1/import/candidates/{id}/promote`

Explicitly creates one reviewed canonical node or relationship and records the
reviewer's `actor`, nonblank `reason`, reviewed input, and resulting record ID.
The created record inherits the candidate's extraction run. Tier promotion does
not assert epistemic verification: the normal node/relationship status and
evidence rules still apply.

```json
{
  "actor": "actor--reviewer",
  "reason": "Reviewed against the extraction source",
  "record": {
    "kind": "node",
    "labels": ["Entity"],
    "properties": {"name": {"String": "reviewed entity"}}
  }
}
```

For a relationship, provide `kind: "relationship"`, existing node IDs in `source`
and `target`, `relationship_type`, and optional `properties`. Properties use the
native tagged `PropertyValue` representation shown above.

The response contains `ok`, `tier: "Canonical"`, and `promotion`. The receipt
uses native identifier objects and a tagged target such as
`{"Node":{"value":"node--1"}}`. An exact retry returns the same receipt without
creating a second record. A different review after promotion is rejected.
Creation and promotion are atomic: failed validation leaves both graph and
ledger unchanged. Unknown fields and malformed requests are rejected; semantic
candidate errors return `400 INVALID_CANDIDATE_OPERATION`.

Raw extraction proposals must use these candidate routes. The legacy STIX
JSON envelope and multipart metadata reject unknown fields, including candidate
mode flags, so such flags cannot silently fall through into typed STIX import.
The JSON envelope still accepts legacy informational `schema_version` and
`description` fields; neither changes import behavior. STIX extensions inside
the bundle retain their existing import semantics.

## `POST /v1/import/stix`

Imports a STIX 2.1 bundle as one atomic typed graph mutation. Plain bundles
remain lossless and candidate-only. A STIX `confidence` value is normalized
from `0..=100` to native `0..=1` (for example, `50` becomes `0.5`), but it is
not evidence.

```json
{
  "bundle": {
    "type": "bundle",
    "objects": [{"type": "identity", "id": "identity--demo", "name": "Demo"}]
  },
  "workspace_id": "workspace--demo",
  "session_id": "session--import",
  "budget_ref": "budget--import"
}
```

The result keeps the compatibility counters `processed_objects`,
`applied_mutations`, `rejected_mutations`, and `errors`, and adds a canonical
`outcomes` list plus fixed-cardinality `metrics`. Each requested STIX ID is
classified as `created`, `updated`, `duplicate`, `rejected`,
`unresolved_reference`, or `failed`. Only `created` and `updated` count as
applied mutations.

The whole bundle is preflighted and committed atomically. Node-like records are
resolved before relationships regardless of input order, and relationship
endpoints may refer to either the same bundle or the existing canonical graph.
If any endpoint is missing, the relationship names the missing reference as
`unresolved_reference`, the remaining records are `rejected` with
`ATOMIC_IMPORT_ABORTED`, and nothing is committed. Conflicting payloads under
the same STIX ID fail with `CONFLICTING_STIX_ID` before mutation.

Only `source_ref` and `target_ref` are authoritative graph endpoints. Other
STIX references such as `created_by_ref`, `object_marking_refs`, report
`object_refs`, and future reference arrays remain losslessly available in
`opencti.raw` and in the adapter's typed properties; they may intentionally
refer to records outside the imported graph and are not silently discarded.

Extraction agents can add the optional versioned `evidence` envelope. Evidence
IDs are caller-owned and stable; every annotation key must be a STIX ID in the
same bundle. Only `candidate` may be requested. Workspace, session, actor,
permissions and export authority remain controlled by the authenticated runtime
boundary, never by fields inside the bundle.

STIX import annotations use `0..=100`, just like STIX object confidence, and
are normalized into native `0..=1`; annotation `90` is stored as native `0.9`.
Relationship SRO IDs need their own annotations because evidence and confidence
do not transfer from either endpoint.

```json
{
  "bundle": {
    "type": "bundle",
    "objects": [{
      "type": "threat-actor",
      "id": "threat-actor--demo",
      "name": "Grounded candidate"
    }]
  },
  "evidence": {
    "schema_version": "1.0",
    "records": [{
      "id": "evidence--report-p7-p2",
      "source_id": "document--report",
      "content_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "payload": "Exact supporting excerpt",
      "locator": {"type": "paragraph", "page": 7, "paragraph": 2}
    }],
    "annotations": {
      "threat-actor--demo": {
        "evidence_refs": ["evidence--report-p7-p2"],
        "confidence": 50,
        "status": "candidate"
      }
    }
  },
  "workspace_id": "workspace--demo",
  "session_id": "session--import",
  "budget_ref": "budget--import"
}
```

The complete raw STIX object remains available in `opencti.raw`, while scalar,
homogeneous string lists and nested values are stored as graph-native typed
properties. Missing evidence, conflicting evidence IDs, invalid locators,
out-of-range confidence and authoritative statuses fail before any state is
committed.

### Importing onto a branch

`branch` names an existing branch (see `POST /v1/graph/branches`) to write to
instead of `main`; `actor` is recorded on its commit when the request is not
authenticated as an actor. A branch per report keeps each report's values for
a shared STIX id apart: the bundle is applied to the branch head with the same
mapping, preflight and upsert by STIX id as on `main`, and the changed records
are published as one branch commit whose message names the `session_id` and
`workspace_id`. `main` and the other branches do not change. The result adds
`commit_id`, absent when nothing changed or the bundle was refused (an
unresolved reference writes nothing). Evidence records are source material,
not assertions: they are added to the store every branch shares before the
branch commit (an identical record is a no-op, a different one under the same
id is refused). An unknown branch answers `404 GRAPH_BRANCH_NOT_FOUND` before
anything is written; the graph policy checks `change` on the named branch.
`POST /v1/import/stix/file` writes to `main` only.

```json
{"bundle": {"type": "bundle", "objects": []}, "evidence": {},
 "branch": "report/2026-03-12-amber-lynx",
 "session_id": "session--report-amber-lynx", "workspace_id": "workspace--cti"}
```

## `POST /v1/import/stix/file`

Multipart import for plain candidate-only bundles. `file` is required and its
filename must end in `.json` or `.stix`. Optional text parts are `workspace_id`,
`session_id`, and `budget_ref`. Use the JSON endpoint when attaching the
versioned evidence envelope.

```bash
curl -X POST http://127.0.0.1:8080/v1/import/stix/file \
  -H 'Authorization: Bearer change-me' \
  -F 'file=@bundle.stix;type=application/json' \
  -F 'workspace_id=workspace--demo'
```

## `POST /v1/opencti/sync/batches`

Accepts one ordered, bounded OpenCTI snapshot, catch-up, or steady-state batch.
Persistent WAL storage is required. The server maps the lossless records,
applies the contiguous non-retryable prefix in one canonical graph transaction,
and only then fsyncs the source checkpoint. Replaying a batch after a crash is
idempotent.

Each operation reports `applied`, `duplicate`, `retryable`,
`permanently_rejected`, or `quarantined`. A retryable sequence stops checkpoint
progress and applies backpressure to later operations. Permanent rejections and
conflicting replay identities are retained as bounded dead-letter diagnostics
in the durable checkpoint. When an expected digest is supplied, record,
property, identifier, relationship, access-policy, and projection checks must
all match before `shadow_reads_enabled` becomes true.

## `GET /v1/opencti/sync/status`

Returns the restored phase, acknowledged sequence, source high-water mark, lag,
queue depth, retry/rejection/quarantine counters, divergence status, and
shadow-read gate. The same lag, queue, retry, rejection, checkpoint, and gate
values are exported on `/metrics`.

## `POST /v1/opencti/writes`

Executes a create, update, delete, relationship/access-policy mutation, merge,
or ordered bulk through the versioned Knowledge Data Engine contract. Corrobore
is committed first and its response is authoritative. Elasticsearch/OpenSearch
is updated afterward through the durable ordered outbox; an outage retains lag
without losing or rejecting the accepted canonical write.

A non-empty `context.idempotency_key` is mandatory. Persistent Corrobore
acknowledgement occurs only after WAL intent, canonical records, adjacency,
payload-free audit and the applied marker are durable. Replays return the
original outcome. `expected_revision` protects updates and deletes from lost
writes; atomic and partial bulk policies retain deterministic per-item order.
See [OpenCTI transactional writes](../developer-guide/opencti-transactional-writes.md)
for the request example, recovery rules and configured bounds.

## `POST /v1/opencti/files`

Enqueues durable file-content extraction, or deletes existing file-content
projections, against the canonical store. The body is one of two variants:

- `enqueue` takes a `descriptor` carrying the canonical file identity,
  provenance, digest and access metadata for one immutable object-storage
  version. The response is `202` with a deterministic `job_id`; a descriptor
  already queued returns `result: "duplicate"` instead of `"enqueued"` rather
  than queueing the work twice.
- `delete` takes a non-empty `file_ids` array and removes those projections
  synchronously, answering `200` with `result: "deleted"`.

Responses carry no file content and no authorization metadata. The route
requires persistent canonical storage and returns `503` under an ephemeral
store. See [OpenCTI file content search](../developer-guide/opencti-file-content-search.md)
for extraction and search behavior.

## `GET /v1/opencti/writes/status`

Returns write counters, authority, outbox depth/lag/retries/quarantine,
reconstruction count, ordered projection records and WAL-bound audit receipts.
Original idempotency keys and tokens are excluded. During projection lag,
`read_your_writes` requests are served from Corrobore.

Operators use the admin-token routes below after an outage or rollback trigger.
See [OpenCTI transactional writes](../developer-guide/opencti-transactional-writes.md)
for the complete rollback runbook.

## `POST /v1/admin/opencti/projection/drain`

Retries pending entries in global sequence order and stops at the first
retryable reference failure. Exact canonical/reference outcomes are required
before an entry becomes delivered.

## `POST /v1/admin/opencti/reconstruction`

Returns every canonical OpenCTI record losslessly and deterministically with
the captured outbox high-water sequence for a clean reference rebuild.

## `POST /v1/admin/opencti/authority/suspend`

Immediately and durably suspends new mutations for one declared rollback
trigger.

## `POST /v1/admin/opencti/authority`

Assigns exclusive write authority only after the required reference-health,
replay-completion and parity-verification gates pass.

## `POST /v1/opencti/reconciliation`

Compares a bounded reference snapshot with persistent canonical data. `dry_run`
returns and persists the exact missing, extra, property, relationship,
permission, and stale-index plan without mutation. `repair` applies safe
targeted changes in one WAL transaction, rebuilds required projections, and
verifies parity. Unsafe category conflicts and unapproved deletions are
quarantined. See [OpenCTI merge and targeted reconciliation](../developer-guide/opencti-merge-reconciliation.md).

## `GET /v1/opencti/reconciliation/status`

Returns bounded payload-free reports plus retained, quarantined, and
parity-verified command counts. Reports survive restart; quarantined reports are
retained until operator action.

## `POST /v1/opencti/shadow/reads`

Forwards one supported typed Knowledge Data Engine read to the configured
Elasticsearch/OpenSearch reference endpoint and returns that response envelope
unchanged. When synchronization parity, deterministic sampling, and the
concurrency budget all permit it, the same request runs asynchronously against
Corrobore. Shadow success, failure, timeout, or shedding never delays or alters
the reference response.

The body contains `request` and non-sensitive `metadata`. A single correlation
ID links the request, both executions, durable report, and metrics. Persistent
storage is mandatory.

## `GET /v1/opencti/shadow/reports`

Returns newest-first privacy-safe reports, optionally filtered by
`query_class`, `release`, and a bounded `limit`. Reports contain provider
versions, both latencies, ID-set, significant-property, ordering, cursor,
aggregation, relationship, permission, error, and performance dimensions.
Record identities are SHA-256 evidence handles; property values and remote
error messages are never persisted.

`/metrics` exports comparison and equivalent totals, blocking security
divergences, and cumulative latency histograms using only `query_class`,
`release`, and the bounded `provider` dimension.

## `POST /v1/opencti/reads`

Executes one supported Knowledge Data Engine read through the progressive
routing policy. Modes are `reference_only`, `shadow`, `canary`, `graph_reads`,
and `primary_reads`. Canary rules use first-match semantics and can select the
environment, operation, query class, entity type, organization, tenant, cohort,
feature flag, and a deterministic percentage. Exactly one provider owns the
visible response; independently bounded shadow work can only create parity
evidence.

Session IDs bind pagination to one provider and index generation. A provider or
generation change fails explicitly. Synchronization, reference freshness,
availability, corruption, parity, security, error-rate, and P95 latency gates
open the durable circuit breaker and restore subsequent traffic to the
reference provider. If the reference is not fresh, routing fails closed.

## `GET /v1/opencti/routing/decisions`

Returns newest-first provider decisions or the decision for an exact
`correlation_id`. Evidence includes only query class, provider, policy version,
decision reason, timestamp, and correlation ID; access context and request
payload are never retained. `/metrics` exports provider decisions by bounded
query class and provider plus the circuit-breaker state.

## `POST /v1/opencti/routing/rollback`

Opens the durable operator circuit breaker in one authenticated call. New
eligible reads route to the validated reference provider without configuration
rewrites. Existing incompatible pagination sessions fail explicitly rather
than crossing provider or index generations.

## `POST /v1/stix/validate`

Validates either an explicit bundle (default) or current graph CTI nodes.

```json
{
  "source": "bundle",
  "bundle": {"type": "bundle", "objects": []},
  "workspace_id": "workspace--demo",
  "snapshot_id": "snapshot--current"
}
```

The result contains `source_mode`, `valid`, `issues`, `playbooks_applied`, optional `corrections_summary`, optional import `persistence`, and `errors`. Bundle playbooks cover missing `identity.name`, `malware.is_family`, and required temporal fields for indicators, reports, and observed data. Graph mode reports readiness issues and does not auto-mutate nodes.

Graph-native CTI validation (`source=graph`) requires a CTI domain provider exposing `node.validate/1`. Corrobore distributes none, so `source=graph` returns `403 FEATURE_NOT_AVAILABLE` whether or not the graph is empty.

```json
{
  "ok": true,
  "result": {
    "source_mode": "bundle",
    "valid": false,
    "issues": [
      {
        "code": "STIX_IDENTITY_NAME_REQUIRED",
        "message": "identity object requires 'name'",
        "field": "name",
        "severity": "error",
        "node_id": "identity--abc"
      }
    ],
    "playbooks_applied": [
      {
        "id": "PLAYBOOK_FIX_IDENTITY_NAME",
        "description": "fill missing identity.name with placeholder",
        "node_id": "identity--abc"
      }
    ],
    "corrections_summary": {
      "total_corrections": 1,
      "by_field": {"name": 1},
      "by_strategy": {"playbook_default": 1},
      "by_playbook_id": {"PLAYBOOK_FIX_IDENTITY_NAME": 1}
    },
    "persistence": {
      "processed_objects": 1,
      "applied_mutations": 1,
      "rejected_mutations": 0,
      "errors": []
    },
    "errors": []
  }
}
```

`valid` is computed from issues found during the pass; it is not a post-fix revalidation. Corrected objects are imported when `playbooks_applied` is non-empty, so `valid: false` and non-null `persistence` can legitimately coexist. Revalidate if a post-correction verdict is required.

| Error code | HTTP | Meaning |
| :--- | :---: | :--- |
| `MISSING_BUNDLE` | 400 | `source=bundle` without a bundle. |
| `INVALID_STIX_BUNDLE` | 400 | The payload is not a STIX bundle object. |
| `INVALID_SOURCE_MODE` | 400 | Unknown source value. |
| `FEATURE_NOT_AVAILABLE` | 403 | `source=graph` requested; no CTI domain provider is distributed with Corrobore. |

## `GET /v1/export/stix`

The route's fail-closed contract requires CTI provider findings, and Corrobore
distributes no CTI domain provider. Once query parameters are accepted, it
returns `403 FEATURE_NOT_AVAILABLE`. Deterministic STIX projection stays
available as the `export-stix` library surface (see [Exporters](exporters.md)).
The contract below is what the route enforces when a CTI provider is present.

Exports a raw STIX bundle (not the standard envelope). Query parameters:

| Parameter | Default |
| :--- | :--- |
| `snapshot_id` | `snapshot--current` |
| `transaction_id` | `transaction--http-export` |
| `exporter_version` | `corrobore-http-server-v0` |
| `mode` | `strict` (`permissive` is also accepted) |
| `profile` | `stix-mvp` |
| `force` | `false` |
| `branch` | none: the live `main` graph |
| `commit` | none: the head of `branch` |
| `scope` | `graph`; `branch_writes` needs `branch` |

With `branch` or `commit`, the export reads that state of the graph history
instead of the live graph. `scope=branch_writes` keeps only the records the
branch's own commits wrote since it was created (merge commits excluded), plus
the endpoints of its relationships, so a branch per report exports that
report alone. The graph policy checks `export` on the named branch.

The route exports only eligible CTI records. Imported OpenCTI objects and
relationships preserve their original STIX identity and fields; unrelated
memory and receipt nodes are excluded. Every exported record must carry native
confidence and retained evidence. Relationship endpoints always reference the
actual exported object identifiers.

The route is read-only and never promotes candidates. Records written after a
promotion pass remain candidate until a separately authorized write promotes
them; clients must repeat readiness checks before retrying strict export.

Strict mode returns `EXPORT_PLAN_FAILED` (HTTP 400) with named readiness,
identity, evidence, provider-validation, or endpoint issue codes. Permissive
mode omits failing records and returns bounded machine-readable details in
`export_diagnostics.exclusions`. Retained evidence referenced by exported
objects is included in `x_corrobore_evidence`.

`force=true` is an explicit operator override for semantic CTI validation. The
server still runs built-in confidence/evidence rules and the CTI provider, but it includes otherwise eligible, export-ready records whose
confidence policy or provider finding would normally block them. Every
bypassed finding remains in the bounded `export_diagnostics.exclusions` array
for audit. Force never bypasses the CTI provider gate, export status,
profile selection, canonical STIX identity, missing retained-evidence targets,
or relationship endpoint integrity.

| Error code | HTTP | Meaning |
| :--- | :---: | :--- |
| `FEATURE_NOT_AVAILABLE` | 403 | No CTI domain provider is distributed with Corrobore. |
| `EXPORT_PLAN_FAILED` | 400 | Strict CTI readiness or identity checks rejected the export; the message contains named issue codes. |

## `POST /v1/sessions/start`

```json
{
  "workspace_id": "workspace--demo",
  "actor_id": "actor--agent-01",
  "actor_kind": "Agent",
  "metadata": {"source": "report.pdf"}
}
```

`actor_kind` defaults to `agent` and accepts `user`, `agent`, `orchestrator_agent`, `worker_agent`, `tool`, `system`, or `test_fixture` (hyphenated and compact aliases are also accepted for compound values). The response contains a server-generated UUID and `idle` status.

```json
{
  "ok": true,
  "result": {
    "session_id": "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
    "status": "idle"
  }
}
```

## Explorer read API

The initial 3D explorer uses three authenticated, read-only routes. They share
the standard request body and rate-limit policies even though the routes accept
only path and query parameters.

### `GET /v1/explorer/sessions`

Returns sessions in stable identifier order for the explorer's left rail.
Stopped sessions are excluded by default; pass `include_stopped=true` to include
them. Each record contains session, workspace and actor identity, actor kind,
status, and start/update times in epoch milliseconds.

### `GET /v1/explorer/sessions/{session_id}/timeline`

Returns the selected session's persisted snapshot/timeshot forest. Every node
contains a stable boundary id, `snapshot` or `timeshot` kind, optional parent and
transaction ids, an RFC 3339 timestamp, a label, and deterministically ordered
children. Snapshots are derived from authoritative graph-core snapshot records;
timeshots are read-only analysis boundaries and do not create graph branches.

### `GET /v1/explorer/sessions/{session_id}/graph`

Returns the bounded deterministic visualization projection. `boundary_kind`
defaults to `current`; `snapshot` and `timeshot` require `boundary_id`. Optional
budgets are `max_nodes`, `max_relationships`, `max_properties_per_record`,
`max_payload_bytes`, and `max_computation_units`.

In persistent mode the projection reads a graph commit and the response carries
`graph_commit_id`. An explicit `commit` query parameter wins. Otherwise a
snapshot or timeshot anchored to a transaction reads the commit that recorded
it, a timeshot without one reads the newest `main` commit at its time, and
`current` reads the `main` head. `omitted_nodes` and `omitted_relationships`
count against the commit's totals.

Unknown sessions return `SESSION_NOT_FOUND`. Unknown, wrong-kind, and
cross-session boundaries all return the leak-safe `TEMPORAL_BOUNDARY_NOT_FOUND`.
Invalid selections return `INVALID_TEMPORAL_BOUNDARY`; invalid budgets return
`INVALID_VISUALIZATION_PROJECTION`.

## Graph history API

In persistent mode every applied write on `main` becomes an addressable graph
commit. The WAL keeps making the write durable; the commit gives it an identity
that later reads, diffs and branches refer to. A commit lists the record
versions it published, relative to its first parent, which is the previous
head of its branch. Commit ids are `gc` followed by 40 lowercase hex digits.

A store that predates the history starts it with one genesis commit holding the
records present at the first open. If the process stops after the WAL apply and
before the commit is appended, the next open publishes the missing commit from
the transaction journals. In ephemeral mode these routes return
`409 PERSISTENT_STORAGE_REQUIRED`.

### `GET /v1/graph/commits`

Lists the first-parent history of a branch, newest first. Query parameters:
`branch` (default `main`), `limit` (1-500, default 50) and `cursor`, the
`next_cursor` of the previous page. The result holds `branch`, `head`,
`commits` and `next_cursor`. Each commit carries `commit_id`, `parents`,
`branch`, `generation`, `created_at`, optional `transaction_id`,
`mutation_sequence_number`, `actor` and `message`, and the counts
`node_changes`, `relationship_changes` and `deletions`. An unknown branch
returns `404 GRAPH_BRANCH_NOT_FOUND`.

### `GET /v1/graph/commits/{commit_id}`

Returns one commit with its `changes`. Each change has `kind` (`node` or
`relationship`), `record_id`, `version_id`, `deleted`, `labels` (the
relationship type for a relationship), and `source` and `target` for
relationships. An unknown or malformed id returns `404 GRAPH_COMMIT_NOT_FOUND`.

### `GET /v1/graph/branches`

Lists branches, `main` first, each with `name`, `head`, `created_from`,
`created_at`, optional `created_by`, `merged` (the head is reachable from the
`main` head) and `commits_ahead` (first-parent commits since creation). Branch
writes keep their record versions in `history/branch_payloads.log`, which the
canonical catalog never indexes, so they stay off `main` until merged.

### `POST /v1/graph/branches`

Creates a branch from `{name, from_branch?, from_commit?, actor?}`.
`from_commit` wins over `from_branch`, which defaults to `main`. Names have
1-128 characters from `[A-Za-z0-9._/-]`, with no leading or trailing `/` and
no `..`; `main` is reserved. An invalid name returns
`400 INVALID_BRANCH_NAME`, an existing one `409 GRAPH_BRANCH_CONFLICT`.

### `DELETE /v1/graph/branches/{*name}`

Deletes a branch; the name may contain `/`. A branch whose head `main` does
not contain is refused with `409 GRAPH_BRANCH_CONFLICT` unless `force=true`.
`main` cannot be deleted. Commits of a deleted branch stay retained until
cleanup.

### `GET /v1/graph/diff`

Lists the records that differ between `from` and `to`, each a commit id or a
branch name. A record is `added` when it is not visible at `from` and visible
at `to`, `removed` in the opposite case (a tombstone counts as not visible),
and `changed` when both versions differ. `totals` counts the whole diff;
`entries` is one page in (kind, record id) order, filtered by `kind`, with
`limit` 1-2000 (default 200) and a `cursor` of the form `node:<id>` or
`relationship:<id>`. With `include_values=true` each entry also carries
`before` and `after` records, `property_changes` (`key`, `before`, `after`)
and `field_changes` (`labels`, `status`, `confidence`).

### `POST /v1/graph/merge`

Merges `source` into `target` (default `main`) from
`{source, target?, dry_run?, expected_target_head?, delete_source?, actor?, message?}`.
The merge base is the best common ancestor of the two heads. A record the source
changed since the base and the target did not is taken from the source.

- `already_up_to_date`: the target already contains the source head.
- `fast_forward`: the target head is an ancestor of the source head.
- `merged`: both sides changed different records.

The published commit has the target head as first parent and the source head
as second parent. Merging into `main` goes through the canonical WAL, so the
merged records are indexed like any other write. `dry_run=true` returns the
same report without writing.

Conflicts are never resolved automatically. A conflicted merge answers
`409 MERGE_CONFLICT`, writes nothing, and returns the report with every
conflict: `concurrent_update`, `update_delete`, `add_add`, or
`dangling_relationship` (the merged graph would keep a relationship whose
endpoint is deleted). `expected_target_head` refuses the merge with
`409 GRAPH_COMMIT_PRECONDITION_FAILED` when the target moved after the
preview.

### `POST /v1/graph/edits`

Applies a batch of record edits to the head of a branch and publishes them as
**one** commit: through the canonical WAL on `main` (indexed like any other
write), through branch payloads elsewhere.

```json
{
  "branch": "main",
  "expected_head": "gc…",
  "message": "tidy indicators",
  "edits": [
    { "op": "set_properties", "node_id": "node--…", "set": { "name": "x", "score": 0.5 }, "remove": ["alias"] },
    { "op": "create_node", "labels": ["Indicator"], "properties": { "name": "y" } },
    { "op": "delete_node", "node_id": "node--…" },
    { "op": "create_relationship", "source_id": "node--…", "target_id": "$0", "type": "INDICATES", "properties": { "weight": 2 } },
    { "op": "set_relationship_properties", "relationship_id": "relationship--…", "set": { "weight": 3 }, "remove": ["note"] },
    { "op": "delete_relationship", "relationship_id": "relationship--…" },
    { "op": "set_status", "node_id": "node--…", "status": "exportable" },
    { "op": "set_relationship_status", "relationship_id": "relationship--…", "status": "exportable" }
  ]
}
```

```json
{ "ok": true, "result": { "commit_id": "gc…", "branch": "main", "created": ["node--…"], "created_relationships": ["relationship--…"], "changed": 5 } }
```

A relationship's endpoints are live nodes or nodes created earlier in the same
batch, named `$n` for the n-th `create_node` (from 0). A `delete_node` is
accepted when the batch also deletes every live relationship of that node.
`branch` defaults to `main` and `actor` to `CORROBORE_MEMORY_ACTOR_ID`. A batch
holds 1 to 500 edits; several `set_properties` of one node merge into one new
version. Values are scalars or lists of one scalar type (integers and floats
mix into a float list); objects are refused. The whole batch is validated
before anything is written: `400 INVALID_EDIT` (unknown op, blank key, invalid
labels, unsupported value, a node both edited and deleted),
`404 GRAPH_NODE_NOT_FOUND`, `404 GRAPH_RELATIONSHIP_NOT_FOUND`,
`409 GRAPH_EDIT_BLOCKED` (deleting a node whose live relationships the batch
keeps), and `409 GRAPH_COMMIT_PRECONDITION_FAILED` when
`expected_head` is stale.

`set_status` and `set_relationship_status` are the review of a record: they
set its status (`candidate`, `needs_evidence`, `needs_review`, `validated`,
`rejected`, `exportable`, `exported`) on that branch only. A batch holding one
needs a `message` stating the review's reason, which the commit records with
its actor, and the policy's `review` action on the branch as well as `change`.
`tombstoned` is refused (delete the record instead), as is a status edit on a
record the batch deletes. A record becomes `exportable` only with a native
confidence and at least one evidence reference whose record the evidence store
retains; otherwise the batch is refused with `400 INVALID_EDIT` and nothing is
written. Imports never set `exportable`: records imported on a report's branch
stay candidates until such a review.

A relationship can be promoted while one of its endpoints is not exportable.
The STIX export decides: in `permissive` mode it leaves that relationship out
with the diagnostic `CTI_ENDPOINT_EXCLUDED`, in `strict` mode it refuses the
plan.

### `POST /v1/graph/revert`

Puts one record of a branch back to its version at the branch's merge base
with `main`, as one branch commit, from
`{branch, record_kind: "node" | "relationship", record_id, expected_head?, actor?}`:

- a record the branch changed gets its base version back (`restored: "base_version"`);
- a record the branch added is tombstoned (`removed`);
- a record the branch deleted comes back (`recreated`).

```json
{ "ok": true, "result": { "commit_id": "gc…", "branch": "review/7", "record_kind": "node", "record_id": "node--…", "restored": "base_version" } }
```

`expected_head` refuses the revert with `409 GRAPH_COMMIT_PRECONDITION_FAILED`
when the branch moved after the caller read it. A record that does not differ
from the base answers `422 GRAPH_REVERT_NO_CHANGE`. A revert that would leave a
live relationship without an endpoint (removing a node the branch also linked,
recreating a relationship whose endpoint is gone) answers
`409 GRAPH_REVERT_BLOCKED` naming what to revert first. `main`, a blank id or
an unknown kind answer `400 INVALID_REVERT`. `actor` defaults to the trusted
`CORROBORE_MEMORY_ACTOR_ID`.

### `POST /v1/graph/reviews`

Records a review of the branch's current head from
`{branch, head, decision: "approved" | "changes_requested", comment?, reviewer?}`
and answers `201` with the review (`branch`, `head`, `reviewer`, `decision`,
`comment`, `at_ms`). A review names the exact head it looked at, so an approval
never covers commits added after it: a `head` that is no longer current answers
`409 GRAPH_COMMIT_PRECONDITION_FAILED`. `main`, an unknown decision or a
comment over 4,000 characters answer `400 INVALID_REVIEW`.

Authentication is a shared bearer token without per-user identity, so
`reviewer` comes from the request and defaults to `CORROBORE_MEMORY_ACTOR_ID`.
Reviews are informational: merges do not require an approval. They are kept
in the append-only, checksummed `history/reviews.log` and travel with
snapshots.

### `GET /v1/graph/reviews`

Lists `?branch=` reviews newest first, each with `current: true` when it looked
at the branch's current head. A deleted branch keeps its past reviews, none of
them current.

### `GET /v1/graph/merge-base`

Returns the best common ancestor of `a` and `b` (commit ids or branch names):
the shared ancestor with the highest generation, or `null`.

### `GET /v1/graph/changes`

A change feed for consumers that follow a branch. It returns the commits
published after `after` along the branch's first-parent history, oldest first,
each with its changes, plus `next_cursor` (the last commit returned, or the
cursor itself when nothing is new) and `has_more`. Without `after` the feed
starts at the genesis commit. Delivery is at least once: store the cursor after
processing a page. A cursor the history no longer retains returns
`410 CHANGE_FEED_GAP`; read the branch at a commit and resume from that
commit. A retained commit that is not on the branch returns
`409 GRAPH_BRANCH_CONFLICT`.

### `POST /v1/graph/search/vector`

Returns the `k` nodes (default 10, at most 1,000) whose embedding is closest to
`vector`, read at a commit or branch head. Embeddings are numeric list
properties: `property` defaults to `embedding`, and Cypher can write one as
`{embedding: $vector}`.

- `metric` is `cosine` (the default) or `l2`.
- `label` restricts the candidates to one label.

The index is kept for the last commit searched and moves forward with the
node changes of later commits; an older commit rebuilds it. Below
`CORROBORE_STORAGE_VECTOR_HNSW_MIN_VECTORS` embeddings (10,000 by default) it
is exact. From there it is an approximate HNSW graph built for the requested
metric, which keeps recall@10 at or above 0.95 against the exact index in the
test suite; `CORROBORE_STORAGE_VECTOR_INDEX` forces `exact` or `hnsw`. With a
`label`, every candidate is scored, so the result is exact.

A query whose dimensions differ from the indexed embeddings, a non-finite
value, or an unknown metric answers `400 INVALID_SEARCH`.

### `POST /v1/graph/search/hybrid`

Fuses up to three rankings with Reciprocal Rank Fusion (k = 60). Each hit
reports its fused `score` and the 1-based rank each signal gave it in `ranks`.

- **`full_text`.** Text matching over `text`, at any read target. At the
  `main` head it uses the BM25 index of OpenCTI fields, completed by a scan of
  the commit's nodes (labels and text properties, ranked by matched terms)
  when the index returns fewer hits than needed. At other commits, such as
  branch heads and older commits, it is that scan alone, whose cost grows
  with the number of nodes. Records whose `opencti.access` the access policy
  denies are skipped. The graph API searches with the same scope as its
  other reads (`/v1/graph/records`, Cypher), which apply no marking filter
  to token holders; marking-aware reads stay on the `/v1/opencti/*` routes.
- **`vector`.** Cosine similarity of `vector` over `property`.
- **`graph`.** Neighbours of the best text and vector hits, ranked by how many
  of those hits they connect to. Set `graph_expansion: false` to leave it out.

At least `text` or `vector` is required.

### `GET /v1/graph/schema`

Describes the records visible at a commit (`commit`, else the head of
`branch`, else `main`). Corrobore graphs are schema-free, so this schema is
derived from the records rather than declared. `labels` and
`relationship_types` each carry a stable `id`, a `count` of live records and
their `properties`: `key`, `value_types` (`string`, `integer`, `float`,
`boolean`, `null`, the `*_list` forms, `json`) and how many records carry the
key. Relationship types also list `endpoints`: the source and target label
pairs they connect, most frequent first.

Ids are assigned the first time any commit's schema contains a label, type or
property key. They are persisted in `history/schema_registry.log` and never
reused, so a type keeps its id across commits even after it disappears and
comes back.

### `GET /v1/graph/records`

Pages the records visible at a commit in record-id order. The read target is
`commit`, else the head of `branch`, else the `main` head. `kind` is `node`
(default) or `relationship`; `label` filters node labels or the relationship
type; `cursor` is the last id of the previous page; `limit` is 1-1000
(default 100); `include_deleted=true` adds tombstoned versions. The result
holds `commit_id`, `kind`, `total` (records matching at that commit), `nodes`
or `relationships`, and `next_cursor`. Pages read the same commit however many
writes land in between. Properties are plain JSON values.

Nodes can also be filtered across their relationships: `related_type` keeps
nodes with a live relationship of that type, `related_direction` (`out`, `in`
or `any`, default `any`) says which end the listed node is, and
`related_label` requires the node at the other end to carry that label. The
neighbour must be live at the commit, and `total` and paging count only the
matching nodes. `related_*` on `kind=relationship` or an unknown direction
answers `400 INVALID_RECORD_FILTER`.

```bash
curl -sS -H "Authorization: Bearer $TOKEN" \
  'http://127.0.0.1:8080/v1/graph/records?label=Indicator&related_type=INDICATES&related_direction=out&related_label=Malware'
```

### `GET /v1/graph/nodes/{node_id}`

Returns a node at a commit with its relationship groups. Each group has
`type`, `direction` (`outgoing` or `incoming`), `count`, and up to
`group_limit` items (0-200, default 8), each with the relationship and the
neighbour node. A node not visible at that commit returns
`404 GRAPH_NODE_NOT_FOUND`.

## Explorer frontend split

The browser explorer is maintained in a dedicated repository:
`Estance-Labs/corrobore-web`.

This repository documents and validates the HTTP backend contract only. The
frontend consumes these backend routes:

- `GET /v1/explorer/sessions`
- `GET /v1/explorer/sessions/{session_id}/timeline`
- `GET /v1/explorer/sessions/{session_id}/graph`

### API stack with Docker Compose

The repository Compose stack runs the Rust standalone service only, persists
session and graph state in named volumes, and waits for authenticated
`GET /health/ready` over HTTPS to pass. Docker Compose v2
with support for `docker compose up --wait` is required.

From the repository root:

```bash
cp .env.sample .env
```

Edit `.env` and replace `CORROBORE_HTTP_AUTH_TOKEN=change-me` with a non-empty local
token. Generate or install the TLS certificate and private key referenced by
`CORROBORE_TLS_CERTIFICATE_SOURCE` and `CORROBORE_TLS_PRIVATE_KEY_SOURCE`. Do
not add surrounding whitespace and never commit `.env` or private keys.
Validate the resolved configuration before starting containers:

```bash
docker compose config
```

Then build, start, and wait for the service healthcheck:

```bash
docker compose up --build --wait
```

Connect to <https://localhost:8080>. The port is published on `127.0.0.1` by
default, so the stack is not exposed to the local network. Local self-signed
certificates require explicit client trust. Change `CORROBORE_HTTP_PORT` in
`.env` when port 8080 is unavailable, then use the matching localhost port.

Inspect status and follow logs with:

```bash
docker compose ps
docker compose logs -f corrobore-http-server
```

Restart or rebuild after local changes:

```bash
docker compose restart corrobore-http-server
docker compose up --build --wait
```

Changing `CORROBORE_HTTP_AUTH_TOKEN` requires the following command so the
server receives the new value:

```bash
docker compose up --force-recreate --wait
```

Stop the stack while preserving sessions and logs:

```bash
docker compose down
```

To remove all persisted sessions and logs, explicitly remove the named
volumes:

```bash
docker compose down --volumes
```

The external frontend repository owns browser-specific build, end-to-end, and
accessibility validation.

## `GET /v1/sessions/{session_id}/health`

Returns workspace, actor identity/kind, FSM status (`idle`, `working`, `processing`, `degraded`, `stopped`), start/update time, uptime, and optional `idle_ttl_expired` stop reason.

Unknown session ids return `SESSION_NOT_FOUND` with HTTP 404. Invalid transitions return `INVALID_STATUS_TRANSITION` with HTTP 400.

## `GET /v1/sessions/{session_id}/logs`

Reads structured entries for a known session. Query parameters:

- `limit`: 1–5000, default 500;
- `from_ms`, `to_ms`: inclusive epoch-millisecond bounds;
- `format`: `json` (default) or `ndjson`.

JSON output includes matched counts, stop reason, entries, the log path, and audit parity (`input_events`, `output_events`, missing/orphan event ids, `parity_ok`). NDJSON returns the matching raw log lines.

## `POST /v1/sessions/{session_id}/stop`

Persists the session in `stopped` state and returns its id, status, and update time.

The machine-readable definitions are in the [OpenAPI specification](../api/openapi.yaml).

## `GET /v1/claims/{id}/audit`

Returns retained claim provenance in one authenticated read. `observations`
contains the original payload and span metadata; `evidence_links`,
`link_membership`, and the stored `explanation` connect support and refutation
to dependency clusters. Link indices refer to the append-only claim-link store,
not positions in the sorted response. Historical cluster references remain absent
when they were not recorded; cluster membership is never recomputed here.

`reconciliations`, `merge_undos`, `candidates`, and `promotions` expose exact
provenance associations and repair predecessors. Sharing an extraction run or
observation is not treated as proof of influence. Ingestion integrations can
record exact associations through `Graph::link_claim_audit_record`; missing
associations are reported in `unverified_steps`. `mentions` contains contextual
mentions of the included observations.

`current_verdict`, `explanation`, `verdict_history`, `state_transitions`, and
`claim_decisions` answer why the claim has its stored status and what changed.
`verifications` and `coverage` distinguish mechanical, semantic, failing and
unchecked steps. `falsifiers` and `corrective_routes` say what recorded evidence
could change the verdict and through which channels; when no falsifier is
recorded, `unverified_steps` carries a `no_recorded_falsifier` gap.
`evidence_risk_assessments` appears only when included evidence carries retained
risk assessments. Missing records or stages remain explicit in `unverified_steps`;
a missing verdict is `null`. Claim-source links are followed transitively, with
cycles bounded by visited claim IDs. Unknown claims return 404.

The read never executes a verifier, resolver, or ingestion pipeline. Repeated
reads over unchanged persisted state return the same payload. Set-like arrays
are sorted deterministically; decision and verdict histories retain ledger order.

## `GET /v1/epistemic/projection`

Returns the persisted-snapshot representation of the ephemeral epistemic graph
projection: sources, observations, claims, stored verdicts and their relations.
The authenticated read exposes the same projection used by epistemic queries.
It does not alter canonical records or resolve new verdicts. Projection-local
node identifiers are not canonical entity identifiers.

## `POST /v1/claims/{id}/decisions`

Appends an attributed human decision to a separate ledger. This authenticated
write accepts `id`, `actor`, `recorded_at` (UTC RFC3339), and `action`. The actor
is the caller's declared attribution; a shared bearer token does not independently
attest that person's identity. Integrations must supply their authenticated actor.

```json
{
  "id": "review-001",
  "actor": "analyst-17",
  "recorded_at": "2026-09-06T18:00:00Z",
  "action": {
    "kind": "override",
    "judgment": "Needs further investigation",
    "rationale": "The original source leaves a material ambiguity"
  }
}
```

An `annotation` action requires `text`. An `override` requires `judgment` and
`rationale`; it records the human conclusion beside the unchanged machine verdict.
A `reversal` requires `decision_id` and `rationale` and withdraws an earlier
annotation or override on the same claim. It cannot target another reversal or
an already withdrawn decision. Reinstating a judgment requires a new decision.

Identifiers and action text must be nonblank. Reusing an identifier with the
same complete record is an idempotent retry; conflicting reuse is rejected.
Reversals are independent records, so the original and its withdrawal both remain
queryable after restart. The ledger preserves append order; `recorded_at` is the
caller-supplied event time, not an ordering key.

The claim audit returns these records under `analyst_decisions`, distinctly from
`current_verdict`, `verifications`, and `observations`. No human decision changes
those machine records or recalculates the verdict. Unknown claims return 404;
invalid attribution, conflicting identifiers and invalid reversal targets return
400. The write is persisted atomically through the engine mutation journal.

## `GET /v1/metrics/stages/{run_id}` and `POST /v1/metrics/stages/{run_id}`

Authenticated per-run pipeline instrumentation. POST records a completed stage
batch and returns the direct versioned report; GET reads the retained report.
The body uses `schema_version: "corrobore-stage-metrics-v1"`, `measurement_id`,
`stage`, `producer`, and nonnegative integer `inputs`, `outputs`, `failures`.
Exact run/stage/measurement retries are idempotent; conflicting content is 400.
Unknown runs are 404, malformed or incompatible payloads 422, and exhausted
telemetry capacity 503 without eviction. See the [stage contract](stage-metrics.md)
for count semantics, units, retention and benchmark consumption.
