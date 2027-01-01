# Cryosphere model management

Open **Models & reasoning** from Home on a local connection. Choose a chat to see its current model, effort, policy and any pending decision. The Model button in a split pane opens that chat's settings. Use **All models** for the compatibility list. **Refresh** re-reads the runtime catalog and recent evidence. A change to the desktop catalog also refreshes the list while it is open.

## Rules and approvals

Recommendation is the default. The desktop owner can set a policy for every chat, a project, an agent or one chat. The most specific policy wins. A lock at any level blocks adaptive actions in its scope. Use **Reset this scope** to inherit wider settings. Existing manual model controls are separate from adaptive proposals.

- **Disabled** suppresses adaptive requests.
- **Recommendation** requires an owner decision for each change.
- **Automatic** can raise or lower reasoning after a completed turn. Only the runtime's explicit turn-completion signal triggers the checkpoint; startup, creation, cancellation and manual changes do not count as a finished turn. Enable each direction separately. A failed check without progress can justify a higher level. Completed work with no failure can justify a lower one. Only successful verification commands (tests, builds, checks, lint and type checks) count as progress; ordinary successful commands do not. The current task is located beyond the recent 96-item window by bounded backward paging when the history is longer.
- **Adaptive Economy** prefers the lowest allowed effort for a reduction. You can set a preferred effort and request it from the chat's settings.
- **Another model** selects the first eligible alternative in the owner's ordered list. The runtime checks the same agent, account or provider profile, model availability and existing session configuration. An owner must approve model changes. Automatic changes are limited to reasoning.

A policy change invalidates pending proposals. A switch uses the ordinary Vibex selection service and its session and selection revisions. Each attempt has a unique idempotency key. The service checks for pending instructions, approvals, message submissions, current bindings, safety settings and the existing team budget. The current chat must be idle. Model changes can affect cost. Only the native service can decide whether to change a setting in place, resume a session or start a new runtime with a context bridge.

A proposal is bound to the chat's project, workspace, agent, binding, authentication source, effective policy and catalog revision that were current when it was made. Applying it rechecks those values. If the selection is already effective (for example after a restart between the switch and its settlement), the entry is confirmed as applied without issuing a second switch.

A proposal includes references to recent task, goal, plan, file and command events. Open the chat to inspect the original evidence. The runtime uses its existing context bridge for any required transfer. The adaptive record contains no private reasoning, credentials or full transcript. A failed switch uses the existing runtime recovery path. After restart, an interrupted switch becomes a reviewable **Check configuration** entry instead of being silently retried; it keeps counting toward its limits until the owner applies or dismisses it. Automatic proposals return to review as well.

## Usage and evidence

Token thresholds are warnings for changes. The service totals reported turn deltas for the project and agent in the current UTC day and month. When a threshold is set, missing or incomplete data also requires review. These measurements do not establish a provider's remaining balance or subscription allowance. The existing Usage view displays available usage details.

The default cooldown is ten minutes. The defaults allow two model switches and four effort adjustments per recent user task. The service checks for new progress between attempts. Repeated failures require human review. A missing user task prevents automatic application. The bounded ledger stores up to 512 events and 256 rules in the local runtime database. It rejects new requests when it cannot safely retain the history.

Agent requests use the existing authenticated session capability, with a short reason and one of `deeper`, `lighter`, `different_model` or `help`. The agent cannot specify a target account, model, chat, budget or permission. The owner controls the actual target. Read-only runs, side chats, bypass modes, missing bindings and disabled or locked policies are excluded. Agent-supplied text remains untrusted.

## Compatibility

The registry projects configured options by agent and authentication source. There is no hardcoded list of accepted model names. A model appears when its runtime reports it. Reasoning controls use the exact values for each option. Quick, Balanced, Deep, Extended and Maximum are display labels. Providers can assign different amounts of work to similarly named values. Unknown options keep their original names and are excluded from automatic ranking.

The compatibility list distinguishes these results.

| State | Meaning |
| --- | --- |
| Unavailable | The runtime option or its authentication source is unavailable. |
| Untested | There is no matching observed evidence in the recent sample. |
| Simulated | The built-in fake agent supplied the option. |
| Partially supported | At least one recorded capability matches the model, source and available evidence. |
| Fully verified | Every required check has independent evidence. A login or single response cannot meet this threshold. |

Evidence comes from a bounded recent sample of usage, runtime switches and attributed timeline events. An untested check is not an assertion that a provider lacks a capability. The dashboard does not start paid test prompts. A successful turn can establish conversation support. File and tool activity and committed model or reasoning changes require their own evidence. Unsupported levels, missing measurements and unavailable sources are shown separately.

## Group chat

Choose **Group chat** beside **New chat**. Select two to six local ACP chats in the same project and workspace. Use **Review message** to inspect the text and a snapshot of the recipients, including each reviewed binding and model selection. The final send calls a local-only runtime boundary, not an agent tool. The runtime re-reads every chat at dispatch and rejects a chat that is missing, archived, busy, waiting for a decision, in another project or workspace, or whose account, binding or selection changed since review. Admission is all-or-nothing before the first submission; after that, each recipient is an ordinary durable composer submission with its own idempotency key. The panel shows a per-recipient outcome (Queued, Delivered, Failed, delivery uncertain, or Not sent), and **Retry not-sent chats** reuses the same dispatch key so a chat that already has its message is never sent it twice. Each chat retains its own account, permissions and reply history. This can start multiple turns and may incur charges. Use **Refresh replies** for the latest messages and submission statuses. A group selection and its review snapshot are local to the running desktop. The underlying chats and submissions are durable.

Agent Threads remains available for individually reviewed agent-to-agent messages. Group chat shares only the text the owner sends.
