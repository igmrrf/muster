# Linear API and auth for Muster

Research for SPEC §9.2 (Linear provider) and §9.4 (sync engine). Checked 2026-12-15.

Sources (primary only):

- [GraphQL getting started](https://linear.app/developers/graphql): endpoint, auth headers, basic queries and mutations
- [OAuth 2.0 authentication](https://linear.app/developers/oauth-2-0-authentication): OAuth endpoints, scopes, token lifetimes
- [OAuth actor authorization](https://linear.app/developers/oauth-actor-authorization): `actor=app` and the default user actor
- [Rate limiting](https://linear.app/developers/rate-limiting): request and complexity limits, headers, 429 handling
- [Pagination](https://linear.app/developers/pagination): pagination model
- [Filtering](https://linear.app/developers/filtering): filter syntax
- [API and webhooks (help center)](https://linear.app/docs/api-and-webhooks): personal API key permissions
- Linear GraphQL schema: `packages/sdk/src/schema.graphql` in [linear/linear](https://github.com/linear/linear), master at commit `b797096f` (2026-12-10). Field names and doc strings quoted below come from this file. Schema line numbers drift, so search by type name instead.

## 1. Auth: personal API key vs OAuth2

Endpoint for both: `POST https://api.linear.app/graphql` (JSON body `{"query": ..., "variables": ...}`).

| | Personal API key | OAuth2 app |
|---|---|---|
| Header | `Authorization: <API_KEY>` (**no** `Bearer` prefix) | `Authorization: Bearer <ACCESS_TOKEN>` |
| Created at | Settings > Account > Security & Access | Settings > Administration > API (**admin needed** to see that page) |
| Scopes | Full access, or restrict to *Read, Write, Admin, Create and update issues, Create comments*. Can also restrict to specific teams. | Comma-separated: `read` (default), `write`, `issues:create`, `comments:create`, `timeSchedule:write`, `admin` (user actor only), plus app-actor-only scopes such as `customer:*`, `initiative:*`, `app:mentionable`, `app:assignable` |
| Lifetime | No expiry stated in the docs | Auth-code grant: access token 24 h. Refresh token 30 days, rotated on each refresh. Client credentials: 30 days, no refresh. |
| Request limit | 2,500 req/h per user | 5,000 req/h per user (or app user) |
| Complexity limit | 3,000,000 points/h | 2,000,000 points/h |
| Who can create | Admins, and Members if the workspace admin allows member keys | App registration needs admin access |

OAuth details: authorize URL is `https://linear.app/oauth/authorize`. Token URL is `https://api.linear.app/oauth/token`. Revoke URL is `https://api.linear.app/oauth/revoke`. Authorize parameters are `client_id`, `redirect_uri`, `response_type=code`, `scope`, `state`, `prompt=consent`, `actor`, `code_challenge`, `code_challenge_method`. PKCE is supported (`plain` or `S256`). The docs' own example uses `http://localhost:3000/oauth/callback` as the redirect URI, but no page states rules for loopback redirects. The default actor is the authenticating user. `actor=app` makes actions come from the app instead.

Scopes Muster needs:

- API key: "Read" plus "Create and update issues" (state transitions use `issueUpdate`) plus "Create comments". Restricting to teams is optional.
- OAuth: `read,write`, or the narrower `read,issues:create,comments:create`. The OAuth page does not say whether `issues:create` covers `issueUpdate`. Treat it as **unverified** and request `write` if transitions fail.

**Recommendation for v1:** personal API key stored in Keychain. It needs no client registration, no redirect listener, no token refresh, and no admin to register an app. It also has the higher complexity budget (3M vs 2M points/h). Add OAuth (auth code + PKCE, default user actor) later for workspaces that block member API keys. Note that registering the OAuth app itself needs admin access in some workspace.

## 2. Pulling the viewer's open assigned issues

Use `viewer.assignedIssues` (`viewer: User!` on `Query`, `assignedIssues(...)` on `User`). It takes the arguments `filter: IssueFilter`, `first`/`after`, `last`/`before`, `includeArchived`, and `orderBy: PaginationOrderBy` (`createdAt` | `updatedAt`).

Relevant `Issue` fields, quoted from the schema:

- `id: ID!` is a stable UUID. `identifier: String!` (for example `ENG-123`) "changes when the issue moves to another team; use id when you need a stable identifier." Key `external_ref` on `id`.
- `state: WorkflowState!` has `id`, `name`, `type`, `color`, `position`. `type` is "One of "triage", "backlog", "unstarted", "started", "completed", "canceled", "duplicate"."
- `priority: Float!`: "0 = No priority, 1 = Urgent, 2 = High, 3 = Medium, 4 = Low." `priorityLabel: String!` holds the display name.
- `dueDate: TimelessDate`: "YYYY-MM-DD format, without a time or time zone."
- `team: Team!` has `id`, `key`, `name`, `cyclesEnabled`, `activeCycle`.
- `cycle: Cycle` is null if the issue is in no cycle. It has `id`, `number`, `name`, `startsAt`, `endsAt`, `isActive`, `completedAt`, `progress`.
- `labels(...)` is an `IssueLabelConnection`. Its nodes have `id`, `name`, `color`.
- `project: Project`, `estimate: Float`, `url: String!`, `updatedAt: DateTime!`, `completedAt`, `canceledAt`, `archivedAt`, `trashed`.

"Open" means state type is not in `completed`, `canceled`, or `duplicate`. Filtering by `state.type` works across teams with differently named states. The schema says: "Filter by type, such as started or completed, to match the same workflow category across teams with different status names and IDs."

```graphql
query MyOpenIssues($after: String) {
  viewer {
    id
    assignedIssues(
      first: 100
      after: $after
      orderBy: updatedAt
      filter: { state: { type: { nin: ["completed", "canceled", "duplicate"] } } }
    ) {
      nodes {
        id
        identifier
        title
        url
        priority
        priorityLabel
        dueDate
        estimate
        updatedAt
        state { id name type }
        team { id key name }
        cycle { id number name startsAt endsAt isActive }
        project { id name }
        labels(first: 10) { nodes { id name } }
      }
      pageInfo { hasNextPage endCursor }
    }
  }
}
```

The root form works the same way: `issues(filter: { assignee: { isMe: { eq: true } }, ... })`. `isMe` is a `BooleanComparator`, not a bare boolean. Use the root form for the delta query in section 6.

Whether to keep `triage` and `backlog` is a product choice. SPEC §9.2 says only "not completed/canceled". Backlog items may be noise in Today, so make the excluded types configurable.

Cycle info for the "current sprint" widget:

```graphql
query MyTeamsActiveCycles {
  viewer {
    teamMemberships { nodes { team { id key cyclesEnabled
      activeCycle { id number name startsAt endsAt progress } } } }
  }
}
```

(`teamMemberships` on `User` exists in the schema. This query was not executed.)

## 3. Pagination

The docs say: "Relay style cursor-based pagination model with `first`/`after` and `last`/`before`". Responses carry `pageInfo { hasNextPage endCursor }`. Pass `endCursor` as `after` while `hasNextPage` is true. Either `nodes { }` or `edges { node cursor }` can be selected.

- Default page size is 50. The schema doc for `first` and `last` says "Between 1 and 250."
- Default order is `createdAt`, newest first. `orderBy: updatedAt` orders by "last meaningful update time."
- The schema warns: "Keep the filters and ordering unchanged between pages."
- Archived resources are hidden unless `includeArchived: true`.

## 4. Workflow states and transitions

States are per team. `Team.states(...)` lists "Issue statuses available to the team, including inherited statuses". The root `workflowStates(filter: ...)` lists states across all accessible teams. A transition sets `stateId` (the UUID of a state in the issue's team) through `issueUpdate`. Linear has no Jira-style transition graph, so any state of the team is allowed. The schema says: "A status change updates lifecycle times and may change cycle membership." Moving to `duplicate` is rejected without an existing duplicate relation.

```graphql
query TeamStates($teamId: String!) {
  team(id: $teamId) {
    states { nodes { id name type position } }
  }
}

mutation SetState($id: String!, $stateId: String!) {
  issueUpdate(id: $id, input: { stateId: $stateId }) {
    success
    issue { id updatedAt state { id name type } }
  }
}
```

`issueUpdate.id` accepts a UUID or an identifier like `ENG-123`.

Mapping (SPEC §9.2, "configurable map per team"): map each Muster status to a Linear state type by default. Pick the lowest `position` state of that type in the issue's team. For example, done becomes `completed`, in-progress becomes `started`, todo becomes `unstarted`, and cancelled becomes `canceled`. Allow a per-team override by state name. Cache `team.states` and refresh on miss.

## 5. Creating comments

```graphql
mutation AddComment($issueId: String!, $body: String!) {
  commentCreate(input: { issueId: $issueId, body: $body }) {
    success
    comment { id url createdAt }
  }
}
```

- `body` is Markdown.
- `issueId` accepts a UUID or an identifier such as `LIN-123`.
- `parentId` (the root comment UUID) creates a reply.
- `doNotSubscribeToIssue: true` avoids auto-subscribing the author.
- `id` can be supplied (UUID v4). Generating it client-side in the outbox makes retries idempotent. The schema says the backend uses a provided id. Duplicate-id rejection behaviour is **unverified**.
- `createAsUser` and `displayIconUrl` work only with OAuth `actor=app`.

## 6. Rate limits

From [rate limiting](https://linear.app/developers/rate-limiting), using a leaky bucket over 1 hour:

| Auth | Requests/h | Complexity points/h |
|---|---|---|
| API key | 2,500 per user | 3,000,000 |
| OAuth app | 5,000 per user/app user | 2,000,000 |
| Unauthenticated | 600 per IP | 100,000 |

- Max complexity of a single query is **10,000 points**. Queries above that are always rejected.
- Scoring: each property costs 0.1. Each object costs 1. A connection multiplies its children by `first`, or by **50** if none is given. The total is rounded up.
- Business plans get 2x the limits. Enterprise plans get 5x.
- Headers: `X-RateLimit-Requests-{Limit,Remaining,Reset}`, `X-Complexity`, `X-RateLimit-Complexity-{Limit,Remaining,Reset}`. Some endpoints also send `X-RateLimit-Endpoint-*`.
- On limit, Linear returns HTTP **429** with `errors[].extensions.code == "RATELIMITED"` and a `Retry-After` header in seconds. Also check the `errors` array on HTTP 200, because partial failures happen.
- `Query.rateLimitStatus` returns the current quota, but that query also consumes quota.

Budget estimate for the section 2 query (hand-computed, not measured): each issue costs about 1 object plus 10 props (2), plus state, team, cycle and project (4 objects plus about 12 props, 5.2), plus labels(first:10) at 10 × 1.2 (12). That is about 19 points per issue, so about 1,900 for `first: 100`. Without `labels(first: 10)` the default 50 multiplier adds about 48 points per issue, and `first: 250` would then exceed 10,000. **Always set `first` on nested connections.** Polling every 60 s is about 60 req/h, far under 2,500.

## 7. Change detection without webhooks

Webhooks need admin rights and a public URL, so they do not fit a local CLI. Poll with an `updatedAt` cursor instead.

- `IssueFilter.updatedAt: DateComparator` accepts `gt`, `gte`, `lt`, `lte`, `eq`, `in`, and more, with `DateTimeOrDuration` values. These are ISO timestamps or ISO 8601 durations like `-P2W`. The schema says: "Filters by the last meaningful update time. Some background changes do not advance it."
- Combine it with `orderBy: updatedAt`. Store the cursor as `max(updatedAt)` seen. Query with `gte` and dedupe by `id`/`updatedAt`, which tolerates equal timestamps.

```graphql
query Delta($since: DateTimeOrDuration!, $after: String) {
  issues(
    first: 100
    after: $after
    orderBy: updatedAt
    includeArchived: true
    filter: {
      updatedAt: { gte: $since }
      assignee: { isMe: { eq: true } }
    }
  ) {
    nodes { id identifier updatedAt archivedAt trashed
            assignee { isMe } state { id type } }
    pageInfo { hasNextPage endCursor }
  }
}
```

Edge cases:

- **Closed or cancelled remotely**: the delta query has no state filter, so the change arrives with `state.type` completed or canceled. Mark the local task done or cancelled.
- **Archived or deleted**: `includeArchived: true` returns archived and trashed issues, which show `archivedAt` or `trashed: true`. Per §9.4, mark the task cancelled with a note. "Deleted resources" are excluded even with `includeArchived`. Hard deletes are not visible.
- **Reassigned away from me**: the issue drops out of an `isMe` filter, so the delta never sees it. Two options cover this. (a) Run a second delta on `id: { in: [<known open ids>] }` with `updatedAt` gte cursor and check `assignee.isMe`. (b) Run a periodic full reconcile (for example hourly or at startup) of `viewer.assignedIssues` open set against local, and treat missing ids as unassigned. Use both. The full reconcile also catches hard deletes and changes that did not advance `updatedAt`.
- Clock skew does not matter, because the cursor is the server's `updatedAt`, not local time. Subtract a few seconds on the next query for safety.

## Unverified

- No query was run against a live workspace. Syntax was checked only against the schema file.
- The OAuth `issues:create` scope may not permit `issueUpdate` state changes. The docs do not say.
- Personal API keys have no documented expiry.
- The docs state no rules for loopback or redirect URIs on OAuth for desktop or CLI apps.
- Complexity numbers in section 6 are hand estimates. Read `X-Complexity` at runtime to confirm them.
- Behaviour on a duplicate client-supplied comment `id` is unknown.
