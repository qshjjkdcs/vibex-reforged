# Agent Hierarchy

Open **Agent Hierarchy** from the Cryosphere Home header. The page is backed by a
durable workforce ledger in the local runtime database (`cryosphere_workforce_v1`).
Agents are logical roles: renaming an agent or changing its model never changes its
responsibilities, permissions or place in the reporting tree.

## What the page does

- Shows the workforce as a tiered organisation chart. Each card has the name, role,
  reporting line, provider, default/preferred/current model, effort, switching policy,
  responsibilities and the live state of its linked chat (running, idle, needs input,
  not linked, current task, queued message or pending model change).
- **Collapse/expand** a manager's reports and zoom the chart with `+` / `−`.
- Select an agent with **Edit** to open its configuration panel. **Linked chat** sits at
  the top of the panel (only chats whose provider matches the agent), because binding a
  chat is the first setup step for a role; the rest of the configuration follows:
  - name, role, responsibilities (semicolon separated) and workspace;
  - role kind (Chief Orchestrator, Chief Technical Advisor, Manager, Specialist, Custom);
  - supervisor and tier;
  - provider, default model, default reasoning effort and allowed alternative models,
    populated only from the runtime catalog's available options;
  - adaptive reasoning, the Model switching policy (**Manual**, **Approval**,
    **Automatic**), the automatic reasoning range (from/to, picked only from the
    current provider/model's rankable levels) and the allowed alternative models that
    automatic switching may choose from;
  - Advanced mode: permission toggles, task/switch limits, cooldown and fallback action,
    maximum delegation depth, the agent concurrency cap, and daily/monthly token
    budgets. Advanced mode also shows a **Workforce limits** card: maximum concurrent
    agents, workforce daily/monthly token budgets, and a per-provider concurrency cap
    (No cap → 1 → 2 → 3 → 4 → 6 → 8 → No cap). Token budgets cycle through No limit,
    50k, 100k, 250k, 500k, 1M, 2M, 5M and 10M tokens.
- **Add agent**, **Duplicate agent** and **Remove agent** edit the local draft.
- **Preview changes** validates the draft and lists errors and warnings. **Apply
  hierarchy** saves it with an optimistic revision check. **Undo** and **Redo** restore
  earlier workforce states. All saved changes are audited.
- **Workforce presets**: the recommended nine-role orchestration team (see below) plus
  maximum-quality, maximum-efficiency,
  rapid-development, independent-review, single-provider and custom presets. Select a
  preset to use, duplicate or delete it. Its name appears in the preset-name box; type
  a new name to duplicate or rename it, or use **Save current as preset** to store the
  current draft as a new preset. **Copy preset** puts the selected preset's JSON on the
  clipboard and **Import preset** adds a copied preset (it gets a new id, is marked
  owner-saved, and is validated structurally and by model resolution before it is
  added). Importing does not apply the preset automatically.
- A missing preferred model is a warning, never a guess. An explicit unsupported
  default model, unsupported reasoning level, reporting cycle, disabled supervisor for
  an enabled report, or removal of the last enabled Chief Orchestrator / Chief Technical
  Advisor is an error and blocks applying. Agents without an available model stay
  visible as unavailable and cannot run tasks.

## Default assignment (recommended preset)

Codex and DeepSeek Harness are execution backends, not roles or authorities. Logical
roles sit above them and only say where their work runs. Preferred models are exact
catalog ids, so they resolve on the owner's real connections and are never silently
substituted.

| Role | Backend | Default model | Reasoning | Switching | Reports to |
| --- | --- | --- | --- | --- | --- |
| Orchestrator | Codex | GPT-6.2 Sol (`gpt-6.2-sol`) | High | Approval | Owner |
| Technical Advisor | Codex | GPT-6.3 Astra (`gpt-6.3-astra`) | XHigh | Approval | Orchestrator |
| Lead Developer | DeepSeek Harness | DeepSeek V4.1 Flash (`deepseek-official::deepseek-flash`) | High | Automatic | Technical Advisor |
| Algorithm & ML Specialist | Codex | GPT-6.3 Astra | Max | Automatic | Technical Advisor |
| Frontend & UI/UX Specialist | Codex | GPT-6.3 Astra | High | Automatic | Technical Advisor |
| General Software Engineer | Codex | GPT-6.2 Sol | Medium | Automatic | Technical Advisor |
| Visual & GUI Testing Specialist | Codex | GPT-6.1 Terra | Medium | Automatic | Technical Advisor |
| Routine Maintenance Specialist | Codex | GPT-6 Luna | Low | Automatic | Technical Advisor |
| Independent Reviewer | Codex | GPT-6.3 Astra | XHigh | Automatic | Technical Advisor (Tier 4, below the specialists) |

Default allowlists for Automatic roles: Lead Developer → DeepSeek V4 Pro (escalation);
General Software Engineer → GPT-6.3 Astra; Visual & GUI Testing and Routine Maintenance
→ GPT-6.2 Sol, then GPT-6.3 Astra. Other roles have an empty allowlist, so only their
reasoning can adjust automatically until the owner adds alternatives. Orchestrator and
Technical Advisor can delegate; other roles cannot. The page shows an **Execution
backends** card with the providers currently available in the live catalog.

Below it, the **Model guide** lists every model the signed-in backends report,
grouped by backend, with its exact catalog id, the roles currently configured to
use it (with their reasoning level, or marked as an allowed alternative),
availability, and the capabilities the catalog reports (context tokens, vision,
reasoning levels). It is built from the live catalog and the current draft, so it
never invents a model capability or a role assignment.

## Permission level for a chat

The chat composer carries a **Permissions** button beside the model chip. It
cycles through the conversation/permission modes the selected runtime option
advertises, through the same revision-checked runtime selection service as the
model menu; the active level is shown on the chip and in its tooltip. With Codex
the advertised levels are Read-only, Workspace access, Auto review and Full access.
**Auto review** lets the agent run commands it judges safe without asking the
owner, while risky commands still need approval; Full access runs without sandbox
or approval. With no explicit mode the chip reads "Agent default"; the first press
offers Auto review when the runtime supports it, so Full access is never the first
accidental press. The change applies to that chat's runtime selection.

## Dynamic model and reasoning switching

The hierarchy policy for a linked chat maps to the adaptive policy:

- **Manual** → adaptive mode Disabled: no automatic changes and no system proposals.
  The owner can still override the model/reasoning at any time with Apply hierarchy
  (which pushes the resolved change to the idle linked chat) or the runtime model
  controls.
- **Approval** → Recommendation: adaptive reasoning can raise or lower effort and may
  propose an allowed alternative model, but nothing changes without owner approval in
  Models & reasoning.
- **Automatic** → Automatic: reasoning adjustments and model switches can be applied by
  the runtime within the range, allowlist and limits (per-task model-switch cap,
  adjustment cap, cooldown, daily/monthly token budgets, concurrency). If adaptive
  reasoning is switched off, an Automatic role only makes recommendations.

All policies keep their stored allowlist, reasoning range, usage limits, cooldown,
per-task caps and fallback choice; Manual simply does not use the automatic paths.

Automatic reasoning adjustments follow the existing evidence rules: deeper only after
a failed verification step, lighter only after successful progress, never with a usage
warning, and only when the previous change settled. Automatic **model** switches are
deliberately stricter:

- the switching mode must be Automatic, the allowlist non-empty, the selection source
  (provider/account) unchanged, at least **two failed attempts** present and no usage
  warning;
- effort comes first: the current reasoning effort must already be at the top of the
  allowed range, or an applied reasoning increase must precede this model switch;
- the target must be in the allowlist, available in the provider catalog for the same
  provider and account, support the current mode/config/effort, and differ from the
  current model; an unavailable target leaves the proposal for the owner and is never
  substituted;
- the cooldown, per-task model-switch limit and previous-change checks apply. A failed
  or stale change is never retried automatically.

Every automatic model switch records its reason in the adaptive entry (for example
“Automatic model switch after 2 failed attempt(s): reasoning effort was already at max;
selected allowed model '…' within the 2-model-switch limit.”), visible in the model
history. Reasoning adjustments are likewise recorded with their direction and evidence.
The decision inputs available to the runtime are the task's failed attempts and verified
progress, token usage against the budgets, context occupancy, active work in the
project, and the role's policy (complexity/risk expectations live in the role's
default effort, reasoning range, allowlist and approval mode rather than in a hidden
model-side guess).

## Ownership and storage

Only the desktop owner page calls these operations. Agent-facing tools, plugins and the
remote RPC surface do not expose hierarchy mutation. The ledger is a single versioned
SQLite row with bounded history (120 entries), undo/redo (20 snapshots), 64 agents and
32 presets. Every save is transactional, increments a revision, and is rejected if the
revision the page started from is stale.

## Live integration status

Linked chats are read live for state, task, model, effort, queued messages and pending
model changes; linking uses the durable agent-to-chat binding and checks the session's
provider.

**Applying a hierarchy** saves the workforce record and, for every linked chat:

- derives the chat's adaptive policy from the agent (adaptive-reasoning toggle, switching
  policy, allowed alternatives, preferred effort, cooldowns, switch limits and token
  warnings). Pending adaptive proposals for that chat are invalidated with "Policy
  changed".
- when the agent has a resolved default model for the chat's provider and account and
  the chat is idle, has no pending decision or queued message, and the runtime selection
  is ready, asks the existing runtime selection service to switch the chat to that model
  and reasoning level. The switch is revision-checked and idempotent. Busy chats,
  pending approvals, changed accounts, unsupported mode/config combinations and
  unavailable models are left untouched; the live card always shows the chat's actual
  current model.

Undo, Redo, Reset-to-preset and chat binding sync policy immediately but do not push a
model switch; apply the hierarchy to push resolved model/effort changes.

## Delegation

Delegation keeps using the real Vibex `vibex_delegate` tool and its tasks, child
sessions, context hand-off and settlement. When the calling chat is linked to a
hierarchy agent, the central delegation gate in the runtime checks the request first:

- The agent must be enabled and have **Can delegate**. Its `max child depth`,
  `max concurrent tasks` and `permissions.max concurrent` values apply.
- The requested provider/model must resolve to exactly one enabled hierarchy agent
  (the target selection names the provider and model, never a guessed substitute). An
  explicit model that matches several agents is refused as ambiguous; the caller can
  name the logical role with `target.hierarchyAgent` (or top-level `hierarchyAgent`),
  which is checked against that role's provider and model. The `vibex_delegate` tool
  schema advertises `hierarchyAgent` in the target. Naming only the role is a complete
  target: the role's configured provider, default model and default reasoning are used.
  If the caller also sends `selectionRef`, `agentId`, `model` or `reasoningEffort`, those
  fields must agree with the role and the matching runtime option; the runtime never
  silently substitutes one. When the selection matches the caller plus exactly one other
  agent, the other agent is chosen so a caller delegates to a report instead of to itself.
- An agent cannot delegate to itself (`hierarchy_self_delegation`); the target must be
  another enabled agent below it in the supervisor line. The Chief Orchestrator may
  route work to any other enabled agent. A Manager cannot delegate to a peer or to its
  own supervisor.
- Workforce limits apply across all linked chats: the total active delegated tasks
  against `max concurrent agents`, and per-provider active tasks against the provider
  concurrency map.
- Token budgets are enforced before a task starts, using the same per-project usage
  facts the adaptive layer reads: the agent's `daily tokens` and `monthly tokens`, and
  the workforce settings' daily and monthly token budgets for the project. Usage that
  has not been reported never blocks a delegation; once reported usage reaches a
  limit, the delegation is refused with `hierarchy_token_budget` until the budget is
  raised or the period rolls over. Limits of zero or no value mean no budget.
- Refusals return a permission error with a specific code (`hierarchy_delegation_denied`,
  `hierarchy_reporting`, `hierarchy_depth_limit`, `hierarchy_agent_busy`,
  `hierarchy_concurrency`, `hierarchy_provider_concurrency`,
  `hierarchy_token_budget`, `hierarchy_target_required`, `hierarchy_self_delegation`,
  `hierarchy_agent_disabled`).

The owner's own delegations from the composer (and delegations from chats that are not
linked to a hierarchy agent) keep the previous Vibex behaviour and are not limited by an
agent's permissions. Remote-instance delegations and the agent runtime's own limits
(task budgets, deadlines, depth, cancellation fences) remain in force independently.

Every decision is written to a bounded owner-readable audit ledger
(`cryosphere_workforce_audit_v1`, last 400 entries): `delegation.denied` with the code
and message, and `delegation.started` with the calling agent, target agent
(provider/model) and real task id. Prompts are never written to the ledger. The
Agent Hierarchy page shows the latest entries in a **Recent delegation audit** card
between the agent editor and the organisation chart.

## Verification

- Backend unit and integration tests cover validation, exact catalog model/effort
  resolution, presets, persistence, stale revisions, undo/redo, chat binding and live
  projection, plus the delegation gate (unlinked pass-through, permission, reporting
  line, Chief Orchestrator routing, depth, per-agent/workforce/provider concurrency and
  token budgets, the audit ledger, and a `vibex_delegate` tool call from a linked chat
  being refused before any task or child session is created).
- Hierarchy-specific suites: the `hierarchy::` filter runs 13 tests (validation of the
  recommended nine-role roster, preset structure, cycles/missing roles/tiers, exact
  catalog model and supported-effort resolution, presets and binding, persistence,
  stale revisions, undo/redo, chat policy sync, reasoning ranges and switching policy
  mapping, self-delegation refusal, shared-model routing to a unique report or an
  explicit `hierarchyAgent` role, token budgets and the delegation audit). The full
  `vibex_use::` suite runs 130 tests, all passing, including the adaptive engine's
  automatic model switch gate (failures, allowlist, switch limits and effort-first
  ordering) and its recorded reason.
- Manual computer-use checks cover opening the page from Home, selecting and editing an
  agent, choosing a real catalog provider/model and effort, previewing, applying,
  undo/redo, linking a chat with live status, saving and renaming presets, and observing
  the linked chat's runtime selection switch to the applied model/effort. They also
  cover copying a preset to the clipboard and importing it back as a new owner preset,
  toggling Advanced mode, changing the workforce concurrent-agent limit, daily token
  budget and provider concurrency cap in the draft, applying them, and changing a
  selected agent's daily token budget and seeing it saved.

## Coordination status

- Enforced in the runtime: self-delegation refusal (no duplicated reasoning with
  oneself), reporting-line and Chief-Orchestrator routing, explicit role targeting
  (specialists are activated only when named or uniquely selected), depth, per-agent,
  workforce and provider concurrency limits, agent/workforce token budgets, and the
  audit ledger. Task dependencies and shared project context use the real Vibex
  delegation fields (`followsTaskRef`, context references, acceptance criteria) that the
  hierarchy gate governs. Automatic model switches record their reason; automatic
  changes in approval/manual roles cannot happen without the owner.
- Process rules that are not yet hard-enforced by the runtime: a file/workspace edit
  lease preventing two different agents from editing the same files at once, an
  automatic independent-reviewer sign-off gate for critical changes, and a dependency
  graph beyond Vibex task following/context. These stay in the Orchestrator/Technical
  Advisor responsibilities and the chosen task workflow; concurrency limits and
  explicit role targeting reduce, but do not replace, that coordination.
