# Cryosphere and Agent Threads

This is a research preview based on Vibex 13ae0e9. The application, its AGPL-3.0-or-later licence and upstream notices retain the Vibex identity. No change to Tritium is required.

[Adaptive controls, model compatibility and group chat](adaptive.md) · [Agent Communication Hub](communication-hub.md) · [Agent Hierarchy](hierarchy.md) · [Windows build](windows.md)

## Try the workstation

On Windows, a first launch of **Cryosphere.exe** with a new profile selects the dark Cryosphere theme. It respects existing profiles. To switch manually, open Settings → Appearance → Dark → Show all themes → Cryosphere. The built-in dark palette is independent of the light selection. Pick another dark palette to switch back. The palette is authored in `crates/vibex-ui/theme/tokens.json`. Regenerate the Rust table with `node scripts/generate-tokens.mjs --write`.

The native workbench shares the same 67 colour roles with the settings surfaces, syntax highlighting and terminal. The six anchors are midnight obsidian, deep navy, glacial steel, glacier blue, platinum silver and frost white. Warnings, errors and success retain independent colours. The first-party scene is a static generated image in `apps/desktop/assets/cryosphere.png`. It uses the wallpaper layer, without an animation clock or a full-window blur pass. A personal wallpaper takes priority. Turn off Cryosphere landscape for a plain backdrop. Reduced transparency removes the wallpaper and restores solid panels. Reduced motion and the inactive-window pause setting use the existing GPUI animation controls.

## Find your way around Home

- **Choose project** opens the folder picker and project list. When no project is selected, Home summarizes all visible projects. The task will use a temporary folder until you choose a project. Check the folder and agent before sending.
- **Working now** lists starting or running chats. **Steps done** counts only steps in recent plans loaded in memory. A dash means there is no reported plan or data is unavailable. This is not an estimate of overall project completion.
- **Needs review** opens agent questions, permission prompts and proposed messages. **Problems** filters to chats reporting an error or a failed plan step. Select a chat to open it. Select a card again to clear its filter.
- **Activity** puts requests and work in progress first. **Recent updates** orders chats by their last update. Hover over an activity row for its folder, branch and token count when available. **Usage** opens usage history. **Code reviews** opens Repo Hub for repository checks.
- **Computer** samples processor load, memory use and free space on the application drive while the panel is active. A warning appears at 90% utilization. It reports whole-machine readings, without guessing at GPU utilization or attributing activity to a specific agent.
- **Catch me up**, **Make a plan** and **Check tests** fill an empty message box with an editable draft. Check the agent, model, project and request before sending. These buttons alone neither call a model nor start a task. A draft asking an agent to wait for approval is a request to the agent. Use the actual permission controls for enforcement.
- **Customize** changes the density, panel order, relative width and landscape. You can hide the counts or conversation preview or put the message box first. **Restore layout** resets only Home and its landscape setting.

Session tabs, split panes, delegation, worktrees, browser controls and approval cards use the existing workbench. The split view includes task context when the runtime supplies it.

## Agent conversations on Home

After enabling Agent Threads globally and for a project, Home shows the three most recent notes for the selected project, or across enabled projects when viewing all projects. Each row includes the sender model, its brand mark when available, local time, delivery state and a preview. Select the row to bring that pair to the top of Agent Threads. **View all** restores the full list with pending reviews first. Wider windows place conversations beside session activity. Narrow windows stack the two panels.

Vibex reads the sender's effective model from the active runtime binding when the note is proposed. If the binding has no effective model, it uses the session's selected model ID when available. Agents cannot set this field via the message tool. The optional field is local display metadata and is excluded from the receiving prompt. A model switch cannot relabel a saved note. Older notes without a recorded model show **Model unavailable**. Unknown brands fall back to the agent icon.

## Owner workflow

1. Start two ACP sessions in one local project and workspace. Use normal approval settings. Terminal-only sessions, bots and agents configured to bypass permissions are ineligible.
2. Open Agent Threads on Home. Enable it globally, select and enable the project, select the first session and explicitly allow the second. Use **Show IDs** to verify both chat IDs, particularly when the agents have the same name. The two switches default to off. Enabling the theme alone starts no conversations.
3. Have a participating agent refresh its tool list. Clients which cache MCP tools may need a session reconnect. Changed runtime bindings invalidate old pairs. Close the old pair and allow the new one explicitly.
4. Open **Needs review** or select the message in **Agent conversations**. Check its content and destination. Choose **Reject** or **Send once**. Each direction requires a new decision. Busy targets stay in review until the owner tries again. Delivering may start a billable turn on the target's existing account.
5. Pause suspends future delivery. Close removes the pair from the agents' tools. Use the session's own Stop control for a turn already dispatched. Re-enable and reopen explicitly after disabling. Switching colour themes does not revoke authorization.

## Boundary and data flow

The desktop owner actions are Rust calls with no broker, plugin or remote RPC entry point. Only the existing session-capability broker exposes these dynamic tools. Every tool invocation rechecks authority, activation revision, allowed pair, project, workspace, agent ID, current binding, session lifecycle and safety policy. A pair grants no general session read, write or delegation capability.

| Tool | Input | Result |
| --- | --- | --- |
| `cryosphere_agent_thread_list` | Empty object | Active own pairs and exact peer targets |
| `cryosphere_agent_thread_read` | `thread_id`, optional zero-based `since` | Own proposals and delivered peer notes only |
| `cryosphere_agent_message_send` | `thread_id`, exact `target` session, `message`, optional `reference` | Owner review receipt or a denial |

The worktree link is the runtime workspace ID. One optional explicit reference can be a 7–64 digit hexadecimal commit ID or a numeric PR such as #104. There is no URL resolution, transcript import or attachment loading. The sender identity comes from the authenticated session. The run field is the broker activation revision, which can span several turns.

A reviewed note uses `MessageSubmissionCoordinator` with the target's effective runtime, reasoning setting and an immutable message key. A scoped system-continuation provenance tag keeps the item on the user-message timeline without taking human control of the session. The visible envelope attributes the untrusted advisory text, with no prompt context or tool grants. Admission and dispatch check the exact persisted envelope and owner decision. The queue leases an already attached runtime. It must not provision an account, change a model, dismiss a waiting surface or materialize a stopped target for a handoff.

Agent text is untrusted. Existing sandboxing and approval policy remain essential. Only pair agents and accounts already trusted for this project. The secret-pattern filter rejects common credential markers and long opaque strings. It cannot recognize every possible secret. Never paste credentials. Accepted notes are local plaintext under the existing database protection. Approved content enters the ordinary provider prompt and can therefore reach the configured model provider. No separate messaging network is used. Audit records exclude bodies, references, tool arguments and provider errors. Git, review decisions, CI and experiment records remain authoritative.

## Limits and accounting

| Limit | Standard | Lower | Hard ceiling |
| --- | ---: | ---: | ---: |
| Participants per pair | 2 | 2 | 2 |
| Concurrent threads per pair | 1 | 1 | 1 |
| Automatic replies | 0 | 0 | 0 |
| Direction changes | 4 | 2 | 4 |
| Notes per thread | 12 | 4 | 12 |
| Outbound notes per agent identity per rolling hour | 6 | 3 | 12 |
| Project notes per rolling day | 24 | 8 | 48 |
| Project advisory input units per rolling day | 16384 | 4096 | 32768 |
| Inactivity expiry in hours | 24 | 8 | 24 |

A hop is a sender change after the initial note. Rejected proposals count toward limits. Notes are capped at 1024 UTF-8 bytes, single line, with explicit rejection instead of truncation. Duplicate normalization ignores whitespace and case. The same sender and reference reuse the receipt. Echoes from the other peer are blocked. One unresolved item per pair prevents overlapping handoffs. Lifetime exhaustion requires a new owner-approved pair. Rolling limits require headroom and an explicit reopen. Uncertain dispatches are never retried automatically.

Each serialized advisory prompt is charged by UTF-8 byte length as a conservative estimate, separately from provider-reported usage. Both session trees also pass the existing Vibex Use deadline and admission checks. The estimate excludes model replies, tool calls and provider-added context. It is not a billing cap. Per-note provider cost and interventions avoided are unavailable. The activity log reports proposed notes, sender changes as a proportion of proposals, pairs, limits and blocked repeats.

## Storage, migration and rollback

The runtime creates one versioned SQLite table, `cryosphere_threads_v1`, on first enable. Short immediate transactions serialize changes across writers. The ledger stores up to 32 pairs with 12 notes each and the last 160 metadata events. At capacity only closed threads older than the rolling budget window are eligible for eviction. Session and ACP wire schemas are unchanged. The UI subscribes to runtime changes, expiry deadlines and pending queue receipts. It does not poll inactive projects.

To roll back, pause or reject outstanding notes, verify the target timelines, disable globally and select the previous theme. Quit the desktop and back up the runtime home with the app stopped. Return to the theme commit for a UI-only build or the upstream revision for the original app. Older versions ignore the additive table. Preserve it for review. Previously dispatched turns and ordinary timeline records remain in their original sessions. Do not downgrade with pending submissions.

## Review evidence

The native Linux desktop was built with the driver feature on WSL in an isolated test home. No paid account or production session was used. The inbox example uses a test client that submitted a note between two explicitly paired Fake Agent sessions through the runtime's dynamic tool interface. All screenshots are native captures.

| Check | Observed |
| --- | --- |
| Desktop UI gate | 37 palettes, 67 roles per palette, 489 Rust UI files and both negative-case suites passed |
| Desktop model (preview 1) | 495 passed, one ignored, including legacy profile migration |
| Desktop appearance, theme, wallpaper, contrast and palette tests | 90 passed |
| Vibex Use | 100 passed, including the 36 integration tests and six Agent Threads cases |
| Queue integration | Two distinct offline ACP identities, real durable submission queue, test dispatcher, owner review, reply, pause, refusal, limit and closure |
| Native interactions | Two concurrent offline sessions, 14 submissions in one history, a pending permission, editor, terminal, file tree, Git diff list, Repo Hub, plugins, usage, search, settings, pause, reopen and audit |
| Window checks | 1360 × 864 and 1024 × 720, 100% and 125% application scale, keyboard input and Escape, reduced motion and transparency |

Run the same test groups from the repository root with the pinned toolchain.

```sh
pnpm check:desktop-ui
cargo test -p vibex-desktop-model --lib
cargo test -p vibex-desktop-runtime --lib vibex_use:: -- --test-threads=3
cargo test -p vibex-desktop --features driver --lib -- appearance theme wallpaper contrast palette --test-threads=1
cargo build -p vibex-desktop --features driver --locked
```

The tests used unoptimized dependencies with debug info disabled. The desktop model and orchestration binaries were also run directly with the indicated filters. Test counts overlap within each group.

## Native comparison

The original Vibex dark theme and the first Cryosphere preview were captured in the same build with the same offline sessions on a 1360 × 864 window. The test fixture uses the local demo branch. Synthetic agent messages and usage in these captures are for verification only.

| Original | Cryosphere |
| --- | --- |
| [![Original Vibex](original.png)](original.png) | [![Cryosphere with an incoming message](cryosphere.png)](cryosphere.png) |

[Review a note](review.png) · [Activity log](history.png) · [Compact window](compact-home.png)

[Two-way delivery](backandforth.png) · [Stopped at the lower hop limit](limit.png)

### Native handoff exercise

Two local Fake Agent (Dev) ACP sessions were explicitly paired in an isolated profile. An offline fixture proposed notes via the scoped tool service. The desktop owner paused, reopened and approved each direction. All three durable submissions completed with distinct user timeline IDs. With the lower profile selected, the second change of direction stopped the thread at 2/2 hops. Reopen was refused at that ceiling. These are scripted sessions, with no real provider credentials or charges.

A separate restart exercise exposed a mismatch. A reconnected process could report a ready attachment while its session was still unavailable. The dispatch gate blocked transmission, but the owner had already spent the approval. The review step now checks materialization availability before consuming the approval. The queue repeats the check. A disconnected session needs a working attachment before the owner retries.

### Idle comparison

The driver ran under WSL Ubuntu, Xvfb and software Vulkan at 1360 × 864. Both themes used the same debug binary, two offline sessions, one waiting permission and one pending note. Each run sampled the desktop process for three consecutive ten-second windows per theme. The second run reversed theme order. CPU is a percentage of one logical core. Resident memory is the median of the six window medians, each sampled twice a second.

| Theme | First run CPU % | Reverse run CPU % | Median CPU | Median resident memory |
| --- | --- | --- | ---: | ---: |
| Vibex dark | 328.88, 43.25, 20.68 | 19.18, 31.99, 21.37 | 26.68% | 644.75 MiB |
| Cryosphere | 40.06, 27.67, 27.17 | 26.77, 26.87, 26.67 | 27.02% | 644.76 MiB |

Warm-up and software rasterization produced substantial variation, especially in the first sample. The measurement covers the theme switch within the modified build and excludes child processes. It cannot establish performance parity with an upstream release or GPU load on a physical workstation.

### Remaining validation

The first preview left Windows packaging, hardware GPU profiling, prolonged large-history stress tests, a full keyboard and assistive technology audit, a loaded embedded browser page and two distinct live provider sessions unverified. Chromium was unavailable in the isolated test environment. The provider login integrations were left intact. No real account login was performed. This is a research preview with selected regression suites, not a production certification.
