# Jira Cloud API and auth (research for SPEC §9.3)

Researched 2026-12-15 against public Atlassian sources. The main sources are the
official OpenAPI specs behind the developer.atlassian.com reference pages:

- Jira Cloud platform REST v3: `https://dac-static.atlassian.com/cloud/jira/platform/swagger-v3.v3.json`
  (spec version `1001.0.0-SNAPSHOT-3a6bfb9…`), cited below as **[v3-spec]**.
- Jira Software (Agile) REST: `https://dac-static.atlassian.com/cloud/jira/software/swagger.v3.json`,
  cited as **[agile-spec]**.

Other sources are listed at the end with short tags. No Atlassian account,
MCP server or live site was used. Nothing below was tested against a real
Jira site.

---

## TL;DR for Muster

| Topic | Answer |
|---|---|
| Search | `GET`/`POST /rest/api/3/search/jql`. Token paging: `nextPageToken` in the body, absent on the last page, plus `isLast`. No `startAt`, no `total`. `fields` defaults to **`id` only**, so always pass an explicit list. |
| Old `/search` | `GET`/`POST /rest/api/3/search` is marked `deprecated` and "Currently being removed". The Atlassian KB says it "has been fully removed from Jira Cloud". Do not use it. |
| Auth v1 | API token as HTTP Basic: `Authorization: Basic base64(email:token)`. A **classic** (unscoped) token calls `https://<site>.atlassian.net`. A **scoped** token must call `https://api.atlassian.com/ex/jira/{cloudId}`. All tokens expire after 1–365 days (default 1 year). |
| Scopes | Classic scopes: `read:jira-work`, `write:jira-work`, `read:jira-user`. Agile also needs `read:sprint:jira-software` and `read:issue:jira-software` (plus `read:board-scope:jira-software` if boards are listed). |
| OAuth 3LO | Authorization-code flow only. The token exchange **requires `client_secret`**. PKCE is not documented for Cloud; the feature request ECO-283 is still "Gathering Interest". Desktop distribution is therefore awkward. Keep 3LO deferred as SPEC says. |
| Push | Transitions: `GET`, then `POST /rest/api/3/issue/{key}/transitions` with `{"transition":{"id":…}}`, which returns 204. Comments: `POST …/comment` with an **ADF** body, which returns 201. Worklogs: `POST …/worklog` with `timeSpentSeconds`, `started` and an optional ADF `comment`, which returns 201. |
| Sprint | JQL `sprint in openSprints()`, or `GET /rest/agile/1.0/issue/{key}` (returns `sprint`/`closedSprints`), or `GET /rest/agile/1.0/sprint/{id}`. |
| Rate limits | API-token traffic gets **burst limits only** (per tenant, endpoint and method; GET/POST 100 RPS paid, 25 RPS Free) plus a per-issue write limit. The hourly points quota applies to OAuth/Forge/Connect apps. On 429, honour `Retry-After` and read `RateLimit-Reason`. |
| Change detection | `updated >= "yyyy/MM/dd HH:mm"` has **minute** precision and is evaluated **in the user's profile time zone**. Search is eventually consistent. Overlap the cursor by a few minutes and dedupe on `(id, fields.updated)`. |

---

## 1. Issue search: `/rest/api/3/search/jql`

### 1.1 Endpoints

From [v3-spec]:

- `GET /rest/api/3/search/jql` ("Search for issues using JQL enhanced search (GET)").
- `POST /rest/api/3/search/jql`, with body `SearchAndReconcileRequestBean`. Use POST when the JQL is too long for a query string.
- `POST /rest/api/3/search/approximate-count` with body `{"jql": "..."}`. This gives "an estimated count". It replaces the old `total`.
- `POST /rest/api/3/issue/bulkfetch` hydrates known ids or keys. The default is up to 100 per call. Up to 1000 are allowed when `fields` explicitly lists ≤100 single-valued fields and there are no heavy expands.

Required scope: OAuth classic `read:jira-work`. The granular (Beta) scopes include
`read:issue-details:jira`, `read:field-configuration:jira` and `read:issue-meta:jira`, among others. Basic auth is accepted.

### 1.2 Request parameters (GET query / POST body)

| Param | Notes (quoted from [v3-spec]) |
|---|---|
| `jql` | "this parameter requires a bounded query". Unbounded example: `order by key desc`. Bounded example: `assignee = currentUser() order by key`. "`orderBy` clause can contain a maximum of 7 fields." The SPEC's default JQL is bounded. |
| `nextPageToken` | "The first page has a `nextPageToken` of `null`." Pass it back to get the next page. |
| `maxResults` | Default **50**. "API may return fewer items per page where a large number of fields or properties are requested … It returns max 5000 issues" (when only `id`/`key` are requested). |
| `fields` | Array or comma list. **"The default is `id`."** Supports `*all`, `*navigable`, and `-field` exclusions. |
| `expand` | Comma-delimited **string**: `renderedFields`, `names`, `schema`, `transitions`, `operations`, `editmeta`, `changelog`, `versionedRepresentations`. |
| `properties` | Up to 5 issue properties. |
| `fieldsByKeys` | Default false. |
| `failFast` | Default false. |
| `reconcileIssues` | Up to 50 issue ids that get read-after-write consistency (§9). |
| `includeArchivedProjects` | Default false. |

### 1.3 Response (`SearchAndReconcileResults`)

- `issues[]`
- `isLast`: "Indicates whether this is the last page."
- `nextPageToken`: "If this result represents the last or the only page this token will be null. **This token will expire in 7 days.**" The GET parameter doc adds that the field "is **not included** in the response for the last page".
- `names` and `schema` appear when expanded.
- `warnings[]` is experimental.
- There is **no `total`** and **no `startAt`**.

**Muster pull loop.** Loop while `nextPageToken` is present and `isLast != true`. Send the same JQL, fields and `reconcileIssues` on every page. Suggested `fields`:
`summary,status,priority,assignee,duedate,labels,project,issuetype,updated,parent,<sprintFieldId>`.

### 1.4 Old endpoint status

- [v3-spec] marks `GET`/`POST /rest/api/3/search` as `deprecated: true`. The summary reads "Currently being removed". The description reads "Endpoint is currently being removed. More details: changelog CHANGE-2046".
- [kb-jql] (Atlassian KB): "The legacy endpoint `/rest/api/3/search` is deprecated and has been fully removed from Jira Cloud. Please migrate all uses of this endpoint to `/rest/api/3/search/jql`." It also says: "Pagination for this endpoint now relies on the `nextPageToken` parameter instead of the deprecated `startAt` parameter."
- Behaviour differences from the old endpoint: the old default for `fields` was `*navigable`, and the new default is `id`. The old endpoint had `startAt`/`total` and `validateQuery`. The new one has none of them.

### 1.5 Upcoming JQL limits (changelog, effective 2027-01-11)

[changelog] 2026-12-10 and 2026-12-11 announcements:

- Only the latest 1,000 worklogs per item are searchable via JQL.
- `WAS`/`CHANGED`/`UPDATEDBY()` history searches are limited to a 1-year window by default.
- Link and nested-filter caps also apply.

None of these affect Muster's planned queries. They are a reason **not** to use `CHANGED` for change detection.

---

## 2. Authentication

### 2.1 API tokens (Basic auth): SPEC v1 choice

From [basic-auth]:

- "Build a string of the form `useremail:api_token`", base64 it, and send `Authorization: Basic <encoded>`.
- "Authentication using passwords has been deprecated."
- Basic auth with tokens is recommended "for simple scripts and manual calls". OAuth 3LO is recommended for integrations.

**Classic vs scoped tokens.** From [support-tokens]:

- **Scoped** ("Create API token with scopes") is recommended: "We recommend you create an API token with scopes because it's more secure." You choose an app (Jira) and select scopes at creation time.
- **Classic** ("Create API token") is for apps that "do not currently support API token with scopes". It carries the user's full permissions.
- **Base URL differs:**
  - Classic tokens call the site directly (`https://mysite.atlassian.net`).
  - Scoped tokens "need to call the Atlassian API": `https://api.atlassian.com/ex/jira/{cloudId}`.
- [support-svc-tokens] (service-account tokens) says "Tokens must always use the Platform API Gateway URLs beginning with `api.atlassian.com`". It also says "You can use Bearer token authentication or basic authentication in the HTTP header" there.
- **cloudId:**
  - The official route is the string after `/s/` in the `admin.atlassian.com` URL [support-svc-tokens].
  - For OAuth it is `GET https://api.atlassian.com/oauth/token/accessible-resources` [oauth-3lo].
  - Community sources also cite `https://<site>.atlassian.net/_edge/tenant_info` (unverified in official docs; see §11).

**Expiry.** From [support-tokens]:

- "By default we set tokens to expire in one year."
- "Token expiration is 1 to 365 days."
- Tokens created before 2024-12-15 were set to expire "between March 14 and May 12, 2026".

There is no non-expiring option, so Muster must handle 401 as "token expired, re-enter".

**Required scopes for Muster.** These are the classic OAuth scope names from [scopes] and [v3-spec]:

| Need | Classic scope | Endpoint evidence |
|---|---|---|
| Search, get issue, get transitions | `read:jira-work` | `search/jql`, `GET …/transitions`, `bulkfetch` |
| Transition, comment, worklog | `write:jira-work` | `POST …/transitions`, `…/comment`, `…/worklog` |
| `/myself` (accountId, timeZone) | `read:jira-user` | `GET /rest/api/3/myself` |
| Agile issue (sprint fields) | `read:issue:jira-software` | `GET /rest/agile/1.0/issue/{key}` [agile-spec] |
| Sprint details / board sprints | `read:sprint:jira-software` | `GET /rest/agile/1.0/sprint/{id}`, `/board/{id}/sprint` [agile-spec] |
| Listing boards (optional) | `read:board-scope:jira-software` | [agile-spec] scheme list |

[scopes] says "Where available, the recommendation is to use these [classic] scopes", and that granular scopes are for when classic ones can't be used. Whether the scoped-token creation UI offers exactly these classic names, or only granular ones, was not confirmed (§11).

**Recommendation:**

- Support both token kinds.
- Store `{email, token, kind, site_url, cloud_id}` in Keychain.
- If `kind = scoped`, route via `https://api.atlassian.com/ex/jira/{cloudId}`. Otherwise route to the site URL.
- Verify the setup with `GET /rest/api/3/myself`, which also returns `accountId` and `timeZone`.

### 2.2 OAuth 2.0 (3LO): deferred

From [oauth-3lo]:

- Register the app in the developer console, using Create > OAuth 2.0 integration. Configure the callback URL and add APIs and scopes.
- Authorize: `GET https://auth.atlassian.com/authorize?audience=api.atlassian.com&client_id=…&scope=…&redirect_uri=…&state=…&response_type=code&prompt=consent`.
- Token: `POST https://auth.atlassian.com/oauth/token` with JSON `grant_type, client_id, client_secret, code, redirect_uri`. **`client_secret` is required. PKCE is not mentioned.** "Implicit grant flow is not supported."
- Refresh tokens:
  - Add `offline_access` to get one.
  - Refresh tokens **rotate**: each use returns a new one and disables the old.
  - Inactivity expiry is 90 days. The reuse interval is 10 minutes.
- API base is `https://api.atlassian.com/ex/jira/{cloudid}/…`. The cloudid comes from `accessible-resources`.
- The user picks **one site** per consent. Multiple sites mean repeating the flow.
- Apps are private by default. To distribute one, enable sharing under Distribution. Unapproved apps show a "not reviewed" warning.
- Compliance note: apps "that collect API tokens or instruct customers to create individual 3LO apps" don't meet Atlassian's security requirements. Atlassian recommends a "single, distributable 3LO app".

PKCE status: [eco-283] ("[RFC 7636] OAuth 2.0 with PKCE") is "Gathering Interest" and Unresolved (last updated 2026-10-12). PKCE is therefore **not available** for Cloud 3LO.

**Implications for a desktop app.** A distributed binary cannot keep `client_secret` confidential. The options are:

- (a) a tiny hosted token-exchange proxy,
- (b) embedding the secret and accepting the risk, or
- (c) users registering their own 3LO app, which Atlassian explicitly discourages.

Loopback redirect support (`http://127.0.0.1:port`) is not stated in the docs (§11). This supports the SPEC's "OAuth 2.0 (3LO) later".

The compliance note mainly targets distributed apps that harvest tokens. Muster is a local tool where the user pastes their own token into their own Keychain. That fits the "simple scripts" use case, but flag it if Muster is ever listed or distributed as an integration.

---

## 3. Transitions

From [v3-spec]:

- `GET /rest/api/3/issue/{issueIdOrKey}/transitions`
  - Optional params: `expand=transitions.fields`, `transitionId`, `includeUnavailableTransitions`, `sortByOpsBarAndStatus`.
  - Each `IssueTransition` has `id`, `name`, `to` (the target status, with `statusCategory`), `hasScreen`, `isAvailable`, `isConditional`, `isGlobal` and `fields`.
  - If the user lacks *Transition issues*, the list is empty.
  - Scope: `read:jira-work`.
- `POST /rest/api/3/issue/{issueIdOrKey}/transitions`
  - Body: `{"transition":{"id":"5"}}`. Optional `fields` and `update`, for example `update.comment[].add.body` as ADF to comment while transitioning.
  - Returns **204**. Errors: 400, 401, 404, 409, 413, 422.
  - Requires *Browse projects* + *Transition issues*.
  - Scope: `write:jira-work`.

**Muster mapping.** The SPEC's "status-name map" should resolve to a target **status** (`to.name` or `to.id`) or a status category. Transition ids and names differ per workflow and per current status. For each push:

1. GET the available transitions.
2. Pick the one whose `to` matches the mapped status.
3. POST it.

If nothing matches, the outbox item fails with "no transition from X to Y". If `hasScreen` with required fields applies, surface the 400 error.

## 4. Comments (ADF)

- `POST /rest/api/3/issue/{issueIdOrKey}/comment` returns **201**. It needs *Browse projects* + *Add comments* and the scope `write:jira-work` [v3-spec].
- The v3 body is **Atlassian Document Format**, not a plain string. The minimal form is:

```json
{"body":{"type":"doc","version":1,"content":[
  {"type":"paragraph","content":[{"type":"text","text":"Done in Muster"}]}]}}
```

- ADF rules from [adf]:
  - `type` is required on every node.
  - `content` is required on block nodes.
  - `version` appears only on the root.
  - Marks include `strong`, `em`, `code` and `link`.
  - The JSON schema is at go.atlassian.com/adf-json-schema.
- Optional `visibility` is `{type: role|group, …}`.
- Muster needs a small Markdown-to-ADF converter for paragraphs, code and links. The `/rest/api/2/` equivalent accepts wiki-markup strings, but v3 is the target.

## 5. Worklogs

- `POST /rest/api/3/issue/{issueIdOrKey}/worklog` returns **201** [v3-spec].
  - Body: `{"timeSpentSeconds":12000,"started":"2021-01-17T12:34:00.000+0000","comment":<ADF>}`. The `comment` is optional ADF.
  - Query params: `notifyUsers` (default true), `adjustEstimate` (one of `new`, `leave`, `manual`, `auto`; default `auto`), `newEstimate`, `reduceBy`.
  - "Time tracking must be enabled in Jira, otherwise this operation returns an error."
  - Requires *Browse projects* + *Work on issues*. Scope: `write:jira-work`.
- Note the `started` format: `yyyy-MM-dd'T'HH:mm:ss.SSSZ` with a `+0000`-style offset, not `Z`.
- Recommendation: send Muster time entries with `notifyUsers=false` and `adjustEstimate=auto`. Store the returned worklog `id` on the time entry so edits and deletes go to `PUT`/`DELETE …/worklog/{id}`.

## 6. Sprint data (Agile API)

- JQL: `sprint in openSprints()` / `closedSprints()` [jql-functions]. The `sprint` field supports `=`, `!=`, `IN` and `IS` by name or id [jql-fields]. One issue can be in a closed sprint and an open sprint at the same time.
- `GET /rest/agile/1.0/issue/{issueIdOrKey}`: "Issues returned from this resource include Agile fields, like sprint, closedSprints, flagged, and epic." Scope: `read:issue:jira-software` [agile-spec].
- `GET /rest/agile/1.0/sprint/{sprintId}` and `GET /rest/agile/1.0/board/{boardId}/sprint?state=active,future,closed` (offset-paged with `startAt`/`maxResults`). Scope: `read:sprint:jira-software` [agile-spec].
- Recommendation: avoid one Agile call per issue. Include the Sprint custom field in the `search/jql` `fields` list. It is a site-specific `customfield_NNNNN`; discover the id once via `GET /rest/api/3/field` and match the Sprint field by name or schema. Only call `/rest/agile/1.0/sprint/{id}` to fill in missing sprint dates, and cache by sprint id. The exact sprint custom-field schema identifier was not checked (§11).

## 7. Rate limiting

From [rate-limit]:

- **Points-based hourly quota.** It applies to Forge, Connect and OAuth 2.0 (3LO) apps, and enforcement began 2026-03-02. Windows reset at the top of each UTC hour. **"API token-based traffic is not affected by this change"**. It "will continue to be governed by existing burst rate limits".
- **Burst limits.** They apply per tenant, per endpoint and per method, as a token bucket. Defaults:
  - GET/POST: 100 RPS (paid), 25 RPS (Free).
  - PUT/DELETE: 50 RPS (paid), 12 RPS (Free).
  - Some endpoints have custom limits.
- **Per-issue write limit.** 20 writes per 2 s, and 100 writes per 30 s, on one issue. This is relevant when the outbox replays many changes to one issue.
- **429 headers:**
  - `Retry-After`: seconds to wait. Also sent on some 503s.
  - `X-RateLimit-Limit` and `X-RateLimit-Remaining`.
  - `X-RateLimit-Reset`: ISO 8601. Sent only on 429.
  - `X-RateLimit-NearLimit`: `true` when under 20% remains. Not used for burst limits.
  - `RateLimit-Reason`: one of `jira-quota-global-based`, `jira-quota-tenant-based`, `jira-burst-based`, `jira-per-issue-on-write`.
  - Informational `Beta-RateLimit-*` and `Beta-Retry-After` headers also exist.
- **Recommended backoff:**
  - Honour `Retry-After` as the minimum wait.
  - Retry only idempotent requests, and only when `Retry-After` is present.
  - Use an exponential delay of about 2 s, doubling, capped at about 30 s, with ×0.7–1.3 jitter, for about 4 attempts.
  - On `jira-quota-*`, pause everything until the reset.
  - On `jira-per-issue-on-write`, slow writes to that issue only.

This matches SPEC §9.4. Note that `X-RateLimit-Reset` is ISO 8601, not epoch seconds. Comment and worklog POSTs are not idempotent, so dedupe before retrying: for example, check for an existing comment or worklog carrying a Muster marker or property.

## 8. Incremental change detection (`updated >=` cursor)

From [jql-fields], "Updated":

- Formats: `"yyyy/MM/dd HH:mm"`, `"yyyy-MM-dd HH:mm"`, `"yyyy/MM/dd"` and `"yyyy-MM-dd"`. Relative values (`-5m`, `-2h`, `-1d`, `-1w`) also work. Quote the value: an unquoted number is read as epoch milliseconds.
- "the search results will be relative to your configured time zone (which is by default the Jira server's time zone)."
- Operators: `=`, `!=`, `>`, `>=`, `<`, `<=`, `IS`, `IN`. `WAS` and `CHANGED` are not supported on `updated`.
- **Precision is minutes.** There are no seconds in the JQL formats.

Search is eventually consistent. [search-reconcile] says: "The API doesn't provide read-after-write consistency by default … The delay might vary from a few seconds to minutes." `reconcileIssues` (≤50 ids) forces fresh results only for the listed ids.

**Recommended cursor design:**

1. Cursor = max `fields.updated` seen. The ISO timestamp with offset is returned per issue.
2. Format the cursor in the **user's time zone** from `GET /rest/api/3/myself` → `timeZone` (instance default if hidden). Subtract an overlap of about 5 minutes to absorb indexing lag and minute truncation.
3. Use an incremental JQL that **drops the status filter**, so transitions to Done and reopens are seen. For example: `assignee = currentUser() AND updated >= "2026/12/15 09:25" ORDER BY updated ASC`. Upsert by issue id and ignore unchanged `(id, updated)` pairs.
4. Some issues **leave the result set**: reassigned away, moved, deleted, or no longer permitted. An `updated` query on `assignee = currentUser()` never returns them. Run a periodic full reconcile (for example hourly or on launch): fetch the default JQL with `fields=id` (up to 5000 per page), diff against local ids, then `bulkfetch` the missing ones. 404 or missing means deleted or no access, so mark the local task `cancelled` per SPEC §9.4.
5. After Muster pushes a change, put that issue id into `reconcileIssues` on the next search.

---

## 9. Recommended v1 Jira module shape

- Config: `site_url`, `email`, token kind, optional `cloud_id`, JQL (SPEC default), sprint field id (auto-discovered), and the status map.
- Pull:
  - Incremental `search/jql` (POST) with explicit fields and token pagination.
  - Periodic id-only reconcile, plus `bulkfetch`.
  - Sprint metadata cached from the Agile API.
- Push (outbox):
  - Transition (GET then POST).
  - Comment (ADF).
  - Worklog (opt-in).
  - Respect per-issue write limits.
- Errors:
  - 401: token expired or revoked; re-auth prompt.
  - 403/404: permission or deleted.
  - 429: §7.
  - 400 on transition: required screen fields.

## 10. Sources

- **[v3-spec]** Jira Cloud platform REST API v3 OpenAPI spec, the source of https://developer.atlassian.com/cloud/jira/platform/rest/v3/ (`api-group-issue-search`, `api-group-issues`, `api-group-issue-comments`, `api-group-issue-worklogs`, `api-group-myself`).
- **[agile-spec]** Jira Software Cloud REST OpenAPI spec, the source of https://developer.atlassian.com/cloud/jira/software/rest/
- **[kb-jql]** https://confluence.atlassian.com/display/JIRAKB/Run+JQL+search+query+using+Jira+Cloud+REST+API
- **[changelog]** https://developer.atlassian.com/changelog/ (2026-12-10 and 2026-12-11 JQL limit entries; CHANGE-2046 is referenced by [v3-spec])
- **[basic-auth]** https://developer.atlassian.com/cloud/jira/platform/basic-auth-for-rest-apis/
- **[support-tokens]** https://support.atlassian.com/atlassian-account/docs/manage-api-tokens-for-your-atlassian-account/
- **[support-svc-tokens]** https://support.atlassian.com/user-management/docs/manage-api-tokens-for-service-accounts/
- **[scopes]** https://developer.atlassian.com/cloud/jira/platform/scopes-for-oauth-2-3LO-and-forge-apps/
- **[oauth-3lo]** https://developer.atlassian.com/cloud/jira/platform/oauth-2-3lo-apps/
- **[eco-283]** https://jira.atlassian.com/browse/ECO-283
- **[adf]** https://developer.atlassian.com/cloud/jira/platform/apis/document/structure/
- **[rate-limit]** https://developer.atlassian.com/cloud/jira/platform/rate-limiting/
- **[search-reconcile]** https://developer.atlassian.com/cloud/jira/platform/search-and-reconcile/
- **[jql-fields]** https://support.atlassian.com/jira-software-cloud/docs/jql-fields/
- **[jql-functions]** https://support.atlassian.com/jira-software-cloud/docs/jql-functions/

## 11. Not verified / open

- **CHANGE-2046 text.** The changelog entry itself was not retrievable: the page only renders recent entries. The removal date is not confirmed from primary text. The status rests on [v3-spec] ("Currently being removed") and [kb-jql] ("fully removed").
- **Scoped-token scope names.** Whether the scoped-token creation UI lists the classic scopes (`read:jira-work`, …) or only granular ones was not checked. Also unchecked: whether the Agile `*:jira-software` scopes are selectable for scoped tokens.
- **Scoped tokens on the site URL.** That a scoped token fails against `*.atlassian.net` is stated as "need to call the Atlassian API" in [support-tokens], but was not tested. The `_edge/tenant_info` cloudId lookup comes from community sources only.
- **3LO loopback and token lifetime.** Whether 3LO accepts `http://127.0.0.1:{port}` callbacks, and the access-token lifetime (`expires_in` value), are not stated in the docs.
- **Sprint custom field.** Its exact schema `custom` identifier was not checked.
- **`updated` time zone.** The claim that JQL `updated` uses the *API user's profile* time zone, rather than the site default, is inferred from "your configured time zone". Verify it on a live site.
