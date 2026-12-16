# Muster

A terminal-first personal command centre: tasks, calendar, summaries, and a customizable news/work dashboard for one person who works across personal life, companies, and products.

## Language

### Ownership

**Workspace**:
Who a piece of work is for — Personal, a company, a product, or a client; may nest at most one level under a parent workspace (e.g. company → product). Every task belongs to exactly one.
_Avoid_: Company, org, scope, account

**Context**:
The workspace (or all workspaces) currently filtering what the user sees; selecting a parent workspace includes its children.
_Avoid_: Mode, profile

**Project**:
A finite, named initiative inside one workspace that groups related tasks.
_Avoid_: Epic, list

### Work

**Task**:
A single thing the user intends to do, with a status, optional dates, and optional estimate.
_Avoid_: Todo, item, issue

**External item**:
A task mirrored from GitHub, Linear, or Jira, whose system of record is that provider.
_Avoid_: Imported issue, ticket

**Inbox**:
Tasks and external items captured but not yet triaged.
_Avoid_: Backlog, queue

**Category**:
The single kind of activity describing how a task is carried out (e.g. Technical, Research, Reviews, Meetings, Admin).
_Avoid_: Type, area

**Tag**:
A free-form domain or topic label about a task (e.g. `onboarding`, `auth`, `kyb`); a task may carry many.
_Avoid_: Label

### Time

**Event**:
A calendar entry mirrored from a calendar provider.
_Avoid_: Meeting, appointment

**Time block**:
A span on the calendar reserved for working on one task (at most one per task).
_Avoid_: Slot, booking

**Proposal**:
A suggested set of time blocks for a day or week that the user accepts or rejects before anything is written.
_Avoid_: Plan, schedule

### Dashboard

**Home**:
The configurable dashboard screen shown on launch.
_Avoid_: Start page, landing

**Widget**:
One configurable panel on Home.
_Avoid_: Card, tile, module

**Feed source**:
A configured external news or discovery stream (aggregator, trending list, release feed, or RSS/Atom URL) that supplies feed items.
_Avoid_: Channel, subscription, provider

**Feed item**:
A news or discovery entry (article, repo, post) pulled from one or more feed sources.
_Avoid_: Story, post, link
