# Cryosphere Home — Agent inbox

The Cryosphere Home page now carries an **Agent inbox** panel at the top, above the
activity cards and the composer. Its data comes from the local runtime database
through `VibexUseService::cryosphere_inbox` (read-only, bounded); the Home page
refreshes it in the background every four seconds while the app is running.

## What it shows

- **Needs your attention** — every pending permission request (approval cards such as
  command approvals) and every pending elicitation request (questions asked by an
  agent) across all chats, newest first, with the chat title, a type badge
  (Approval / Question), the request text and the time. The list is capped at 40
  entries; the first 8 are shown on Home.
- **Latest agent messages** — the latest completed assistant message of each live chat
  across projects, newest first, capped at 10 in the query and showing the first 6 on
  Home. This is the report an agent finished with, not partial streaming text.
- Selecting any row opens that chat, where the request can be answered or the full
  conversation read.

## Behaviour and limits

- Pending requests are read from the durable `permission_requests` and
  `elicitation_requests` tables (status pending); resolved requests disappear from
  the panel on the next refresh.
- The query opens the runtime database read-only, limits message text to one line and
  at most 420 characters, and request text to 320 characters, so one long command or
  report cannot flood the Home page.
- The monitor starts lazily when Home renders with a local runtime available and stops
  with the window.
- Remote-only sessions are not in the local database and are not included.

## Work details in the chat

The chat composer footer carries a **Work details** button. **Full** is the ordinary
view. Choosing **Compact** turns on the existing tool-call folding (runs of tool
calls collapse into one disclosed group) and keeps reasoning collapsed by default,
so the owner's messages and the agent's answers stand out. The setting is stored in
the local UI state (`session.autoCollapseToolCalls`,
`session.reasoningExpandedByDefault`), can be opened again by clicking any folded
group, and the same switches remain available in the display settings.
