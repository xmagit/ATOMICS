# Configuration

ATOMICS reads its settings from TOML files and picks up saved changes while it runs. The chief can help set
ATOMICS up for your machines and repositories: it reads the effective configuration, runs the doctor, and
proposes changes. It never writes a config file itself. Every change it proposes waits in the ATOMICS window as
a diff until you apply or reject it.

## Files and scopes

| Source | File | Applies to | Takes |
| --- | --- | --- | --- |
| `default` | built into ATOMICS | everything | every setting; ATOMICS writes them, with comments, into a new `config.toml` |
| `main` | `~/.config/atomics/config.toml` | every machine that shares the file | every setting |
| `host` | `config.d/<host>.toml` beside it | this machine | every setting |
| `workspace` | `workspaces/<host>/<name>.toml`, or a flat `workspaces/<name>.toml` shared by every host | the open workspace | `projects`, `[identity]`, `[tickets]`, `[workflow]`, `[land]`, `[isolation]`, `[chief] prompt` and how its chief starts (`[chief] cwd`, `resume`, `autostart`) |
| `repo` | `<main checkout>/.atomics/config.toml` | one repository | allowlisted declarative workflow settings; see [Repository workflows](repo-workflow.md) |
| `theme` | `themes/<name>.toml` beside `config.toml` | whatever selects the theme | theme tokens; see [themes](themes.md) |

`ATOMICS_CONFIG` moves the main file; `config.d/` and `workspaces/` move with it. `ATOMICS_HOST` overrides the
machine name. See [Using ATOMICS on several machines](../README.md#using-atomics-on-several-machines) for host
names and portable paths.

### The open workspace

`atomics --workspace NAME` (or `-w NAME`) opens a saved workspace; the top bar's **Workspace: NAME** item names the
one open and opens another from the saved ones (the Project menu lists them too, and saves the open projects as
one). ATOMICS remembers the workspace open last (`workspace` in `state/store.json`). A start that names neither a
project nor a workspace, such as from the Dock or `atomics` in a folder outside any repository, opens it again with
the projects that were open, so its `[tickets]`, `[workflow]` and chief settings apply as before. Naming a project
(`atomics ~/repos/app`), or starting `atomics` in a repository or a folder below its root, opens just that project,
with no workspace, as it always has: another repository's workspace settings never apply to it, and the next bare
start opens that project again rather than the earlier workspace. A workspace whose file is gone
is not opened again. `atomics_restart` relaunches with the workspace open at that moment in place of any
`--workspace` the first start had, so a workspace picked after the start survives the restart.

With no ticket system in effect, every ticket tool and the Tickets panel say why: no workspace is open (and which
saved ones have `[tickets]`), the open workspace has no `[tickets]`, or its section does not load.

The scope of a proposed change is `main`, `host`, `workspace` or `theme`. Use `host` for anything that is true of one
machine only: its core count, its programs' paths, its repositories. A workspace change may touch `[tickets]`, `[workflow]`,
`[isolation]`, `[identity]` and `[chief] prompt`; open and close its projects in ATOMICS instead. A theme change writes one theme file; showing
that theme is a separate `main` or `host` change to `[theme] name`.

## Merge order

ATOMICS starts from the built-in defaults, then applies `config.toml`, then this host's file:

- Tables merge key by key. A host file with only `[font] size` keeps every other font setting.
- Arrays and other values replace what came before. A host's `agents` or `repos` replaces the whole list.
- A workspace's `[tickets]` replaces the main config's section as a whole: a key it leaves out has its
  default, not the main config's value. A workspace can turn tickets off with `system = ""`.
- A workspace's `[workflow]` also replaces the whole section. A repo may override it for its project.
- A workspace's `[isolation]` merges key by key, like a host file. A repo may only tighten it to
  `mode = "sandbox"`; see [Agent isolation](isolation.md). A config file that names no `[isolation] mode` means
  `sandbox`; the file a new install starts with says `bare`.
- Repository config overlays only its documented declarative keys; `[tickets] branch` keeps the workspace provider.
- Identity keys resolve from the user-owned project override, then workspace, then main/host config, then Git.
- `[chief] prompt` adds up instead of replacing; see below.

A main, host or workspace file that does not parse leaves ATOMICS on the last configuration that loaded.
The top bar or toast says so, and `atomics doctor` names the file. A broken repository config is ignored
with a warning; see [Repository workflows](repo-workflow.md).

## Build caches and disk space

Non-Shell agents in trusted linked Cargo worktrees default to `CARGO_INCREMENTAL=0`,
`CARGO_PROFILE_DEV_DEBUG=line-tables-only`, and `CARGO_PROFILE_TEST_DEBUG=line-tables-only`.
When `sccache` is on the session's PATH, ATOMICS selects it as `RUSTC_WRAPPER`, unless a wrapper
is already configured. Bare agents use `$XDG_CACHE_HOME/atomics/sccache-host-v2`
(or `~/.cache/atomics/sccache-host-v2`) with `SCCACHE_CACHE_SIZE=10G` and a separate server socket
for each effective store. Sandboxes use private compiler stores under
`$ATOMICS_HOME/build-caches/sandboxes-v2/`; these are never mounted from the host compiler store.
The VM and dev shell include sccache. A missing sccache wrapper is disabled with a warning;
server I/O errors fall back to rustc unless explicitly configured otherwise.
Shells, the chief, and agents in the main checkout retain their inherited build profile.
Bare sessions preserve inherited environment overrides; sandbox preparation detects sccache inside
the sandbox image. Explicit `[cache] env` values override the defaults for subsequent sessions.

```toml
[cache]
shared = [".npm/_cacache"]
env = { npm_config_cache = ".npm/_cacache", CARGO_PROFILE_DEV_DEBUG = "full" }
outputs = ["web/dist", "src/app/bin", "src/app/obj"]

[resources]
disk_warn_gib = 30
disk_min_gib = 10
```

`shared` links absent folders in new linked worktrees to a store under
`$ATOMICS_HOME/build-caches/host-repos-v2/<repository-id>/` for bare agents, or
`build-caches/sandbox-repos-v2/<repository-id>/` for sandboxed agents. The stores are separate trust domains;
links to another domain are never reused. Links into legacy or forbidden stores are removed on the
next worktree use at configured shared paths and the five repository-allowlisted cache paths, including
allowlisted links left after cache configuration was removed. Repair never scans build output or dependency
trees. Store contents are kept; no cached data is migrated. Link repair pins and rechecks the link through
its parent directory descriptor before unlinking it. Unix has no atomic unlink conditioned on an inode;
an outside writer replacing a link after that final check can still race repair. Each failed or removed
cache folder is skipped independently, and its cache environment path is dropped for that launch. Cache setup errors never refuse a session.
Stores containing tracked files are refused. Checkout-relative cache paths with non-ASCII components
are skipped because Git cannot reliably verify their index case aliases; Unicode checkout roots and
cache directories outside repositories remain supported. Existing real folders are left alone, and the main checkout is
never linked. Existing sandboxes retain their mounts and start without cache environment settings for
missing mounts, with a hint to recreate them. Relative cache environment paths resolve from the worktree root.
All sandboxes of one repository share its `sandbox-repos-v2` package/download stores and can modify each
other's cached packages: they form one repository trust domain. Different repositories and bare host
builds use separate stores. Compiler stores under `sandboxes-v2` remain private to each sandbox.

The CoW `[worktrees] warm` setting still makes independent copies. A `target` warmed from a main-checkout
build with a different Cargo profile will rebuild under the lean agent profile. Use matching profiles when
warming Cargo output, or set `warm = []` and rely on compiler-cache reuse across independent targets.

In your own configuration, `shared` accepts any relative folder and `env` accepts any variable.
Sharing `target`, `node_modules`, `bin`, or `obj` is unsafe for concurrent worktrees: Settings and doctor
warn about these entries. Do not set one common `CARGO_TARGET_DIR`: Cargo locks that directory and
serializes builds across agents. Each worktree keeps its own target; sccache shares reusable compilation
results. Enabling incremental compilation with sccache also requires opting out of the wrapper or
configuring sccache's incremental policy. [sccache's Rust documentation](https://github.com/mozilla/sccache/blob/main/docs/Rust.md)
describes its cacheable compilation modes; metadata-only `cargo check` is not the measurement of reuse.

`outputs` adds disposable output folders. Cleanup also finds build output where builds put it: Cargo's `target`
beside each tracked `Cargo.toml` (the top-level one included) and .NET's `bin` and `obj` beside each tracked
`*.csproj` or `*.fsproj`, at any depth. Each passes the same checks as a configured output.
Your own configuration may name any relative output folder. The directory itself must be ignored by a
tracked `.gitignore` at or above it, or by `.git/info/exclude`. Cleanup verifies the matching rule with
`git check-ignore -v --no-index` and disables the user's global `core.excludesFile` for both ignore and status
checks. An untracked ignore file at or above the output cannot declare it disposable, even if that file
hides itself with `*`. Nested `.gitignore` files below an already-ignored output are allowed: Git does not
read them to decide whether the output is ignored. Review tracked ignore rules and `.git/info/exclude`
carefully: they declare which untracked files are disposable. Repository configuration has a stricter
allowlist, described in
[Repository workflows](repo-workflow.md#shared-caches-and-disposable-output).

Acceptance plus integration, and session closure, schedule output cleanup even when the worktree is kept, so a
kept worktree keeps its work but not its build output.
Only trusted linked worktrees are eligible. Cleanup refuses tracked files, non-ignored untracked files,
case-mismatched or non-ASCII output paths (Git cannot reliably verify Unicode index case aliases),
nested repositories and registered worktrees, mount/device boundaries, links outside
the worktree, shared stores and the main checkout. Removal uses directory descriptors with `O_NOFOLLOW`
and never traverses symlinks or crosses filesystem devices (or Linux mount identities). On Linux,
cleanup requires `statx` with `STATX_MNT_ID` (Linux 5.8 or newer); kernels without it refuse all output
cleanup because mount identity cannot be verified. Preflight checks write and search access on every
directory and the output parent before deleting anything. If permissions or other conditions change
during deletion, a toast and log report partial removal and the bytes left (or that size is unavailable).
Cleanup is scheduled once when a task finishes or a session closes. Automatic cleanup retries an exiting
process up to five times, with waits of 5, 15, 30 and 60 seconds, then stops. Starting a session cancels pending
retries. Live sessions are protected. A manual cleanup skips busy/protected worktrees without queuing retries;
the toast names skipped worktrees and asks you to close their sessions before retrying.
Resume and restart preserve output.

Disk sampling continues without an open Machine window. It measures each filesystem once: those holding the
projects' checkouts, their worktrees and where new worktrees go, and those of folders sessions run in. Any of
them warns below 10% free. One holding checkouts, worktrees or build output also warns below `disk_warn_gib`.
A memory-backed filesystem (tmpfs, ramfs) counts only when new worktrees go there; a stray worktree in a
memory-backed `/tmp` is no reason to warn. A warning names the filesystem by where it is mounted, such as `/tmp`,
and the board and Machine view show it with the largest output folders and every refused output with its
reason. Hard-linked files count once across the inventory. Refused outputs that cannot be safely measured show
that their size is unavailable. The load button uses the warning colour, and the
chief receives a `low_disk` heartbeat finding. Tree-size inventory runs on a worker at most every 120 seconds
or after requested cleanup; dispatch checks use the cached inventory. Below `disk_min_gib`, new task dispatches,
new worktrees and new non-chief agent sessions are refused after checking their destination filesystem,
memory-backed or not.
The chief, Shell sessions and resumed sessions continue with a warning, so cleanup and restart recovery remain available.
The board, Machine view and
`atomics_list` offer **Clean build caches of idle worktrees** (`atomics_clean_build_caches` for the chief).
The action applies the same cleanup safeguards; it keeps worktrees and shared stores.

For a reproducible two-worktree comparison and its measured scope, see [Build cache measurement](build-cache-measurement.md).

## Terminal clipboard

`[terminal] clipboard = "focused"` (the default) lets a terminal program write the host clipboard
with OSC 52 only while its tile or editor has keyboard focus in the focused desktop window. A short
notice names the source of each write. Background and sandboxed sessions cannot write the clipboard;
rejected writes are discarded. Set `clipboard = "off"` to disable OSC 52 writes entirely. This setting
does not affect copying selected text yourself. Terminals cannot read the host clipboard with OSC 52.
OSC 52 writes are limited to 1 MiB of decoded text and one accepted write per second per terminal.
Primary/secondary-selection writes are ignored. The emulator disables OSC 52 decoding whenever
clipboard access is denied, including for sandboxed sessions and `clipboard = "off"`.

## Model usage readings

Usage shows separate model or metered-limit buckets when Codex reports them in its token-count
log (`limit_id`, with `normal_model_slug` or `limit_name` when available). Account windows and
model buckets retain their own reading times. `atomics_list` exposes Codex buckets at
`usage.codex.models`; the usage panel names each reported bucket. Older clients that only report shared
windows keep the shared display. ATOMICS does not estimate a model's quota from its price or from
the model currently selected. Codex's [rate-limit source](https://github.com/openai/codex/blob/main/codex-rs/tui/src/status/rate_limits.rs)
describes these identifiers. Claude's [status-line source](https://code.claude.com/docs/en/statusline)
currently supplies shared session/weekly windows, so those are not split into model readings.

## Automatic command approvals

`[approvals] allow` matches whole words from the start of the command after parsing whitespace
and quotes. The command may have additional arguments that pass the safety checks.

```toml
[approvals]
allow = ["limactl shell atomics-builder -- nix build"]
```

This entry matches both `limactl shell atomics-builder -- nix build .#atomics-vm-image` and
`limactl shell atomics-builder -- nix build --no-link '.#atomics-vm-release-bundle'`. The VM name
and subcommand must match whole words, so `atomics-builder-other` and `nix run` need their own entries.

A `#` within a word is literal in a single command, as in the flake targets above. An unquoted
`#` at the start of a word begins a shell comment and requires approval. A command with an
inline `#`, quoted or unquoted, still asks when joined to another command with `;` or `&&`, even if both commands
have allow entries. For plain `;` and `&&` chains, each command of a chain must be allowed on its own.
Pipes, redirections, and substitutions such as `$(pwd)` and backticks still require approval.

Both the working directory and path arguments must resolve inside the session's worktree on
the host, including through symlinks. The other checks are described in
[Permission approvals](../README.md#permission-approvals).

The same checks apply after `--` in Lima commands. With the broader entry
`allow = ["limactl shell atomics-builder"]`, `limactl shell atomics-builder -- cat /abs/path`
still asks because the matcher checks `/abs/path` on the host.
`limactl shell atomics-builder -- ps -C rustc` also asks because the policy refuses `-C`.

A bare `atomics queue --class test -- ...` request is unwrapped and judged by the command after
`--`. Use the inner prefix in the allow list, as in the example above. Wrapper recognition
requires the bare name `atomics`. Requests that fail a check wait for the chief or user, who can
allow a reviewed command once or use **Allow always** to remember that exact request for the session.

## Plans and report evidence

Every plan ends with a final review. With both Claude and Codex configured, ATOMICS chooses the other
provider from the one assigned most of the plan's tasks (excluding the review). A tie chooses Codex.
If the other provider is unavailable, it uses a configured coding agent. Set `[plan] review_agent = "codex"`
(or another configured agent name) in the main or host config to override this choice. The review card
explains the selection; an override naming an unconfigured agent falls back to the default choice
with an explanation on the card. Set `[plan] review_model = "model-name"` to choose its model.
`atomics_plan_set` accepts `review_agent` and `review_model` for one plan; these override the config.
Omitting either keeps that plan's choice; an empty string restores the config default. An unknown
plan-level agent is refused. Changing a plan's reviewer choices requires approval again. A review
that has already started keeps its agent and model. Without a model override, the agent's configured
command chooses its model.

### The scout

A board with two or more build tasks gets one scout: a read-only agent that runs beside the builders from the start and
shares what it finds through the [plan notebook](#notebook-coordination), so builders start with the traps, contracts
travel between tasks, and decisions nobody owns surface early. The chief adds it without being asked. It is never a first
phase the builders wait for.

```toml
[plan]
scout = true                  # default; false turns it off
# scout_agent = "codex"       # a configured agent for the scout, used when the chief leaves its agent empty
# scout_model = "model-name"  # passed to that agent as --model when the scout's task gives no args
```

Without `scout_agent`, the chief puts the scout on the cheapest configured agent, chosen the way it chooses task agents
(`[chief] prefer` and the quota left); `atomics_list` shows these settings under `chief.scout`.

Each board can also have its own setting, which wins over `scout`. In the window, New plan has a **Scout beside the
builders** box, ticked as `scout` says. Untick it for a board without a scout, or tick it to get one where `scout =
false`. The chief hears of a choice that differs from `scout` in the plan's first message. The chief sets it with
`atomics_plan_set {scout: false}` (`true` turns it back on). The chief also leaves the scout out when
`coordination = "off"`, since the scout shares through messages; New plan then shows no box. While a board should have a
scout and has none, the reply to `atomics_plan_set` carries `scout: {wanted: true, hint}`.

The scout is the task with `role: "scout"`, set in `atomics_plan_set`, `atomics_plan_add` or `atomics_plan_patch`. A
plan is refused, with the reason, when a task depends on the scout, when the scout depends on a task, or when it has two
scouts. The final review depends on the builders only: it neither waits for the scout nor reviews it, and the count of
task providers that picks the reviewer leaves the scout out. The scout has nothing to integrate and finishes when it is
accepted.

While agents can message each other (`coordination` other than `off`), dispatch adds to the briefs:

- **The scout's**: it is read-only (no edits, builds or tests) and uses the project's meaning search and grep. In its
  first minute it sends one message per builder: entry points as path:line, the closest code and tests to copy, and
  the guard that fails if missed. It broadcasts traps and files several tasks touch, proposes facts of at most 300
  characters for the chief to pin, answers with `reply_to`, corrects its own notes from the source, and reports
  decisions nobody owns to the chief as "Chief decision needed:". Long write-ups come after the notes. When it has
  nothing more to share it reports done and is finished, like any task. Its brief lists the board's builders.
- **Each builder's**, on a board with a scout: read the notes before opening code and before reporting; ask the scout
  rather than search for long, but never wait for it; send a contract to its callers as soon as it has a shape (the file
  to read whole, the interface, the test double's API, edge semantics); say which lines of a shared file it changes;
  warn everyone about traps; prefer designs inside the board's scope; and, where the spec and the code disagree, hold to
  the spec and report "Chief decision needed:".
- **The final review's**: message a builder with each blocking finding in its work.

A scout that has reported done is finished: a later message to it comes back to its sender as not delivered (see
[Notebook coordination](#notebook-coordination)).

Agents can attach acceptance evidence to `atomics_report` using optional
`checks: [{check, command, exit, output_tail}]`. `exit` is an integer or `null` when unavailable.
Cards show checks in a collapsed section; `atomics_plan_get` includes compact evidence marked as
untrusted agent data. Reports retain at most 12 checks, 240 characters per check label, 512 per command,
2048 at the end of each output, and 8000 in the summary. Terminal control characters are stripped,
with line breaks and tabs kept. Reports saved before checks were introduced still load.

## Secrets and session scope

Add secrets in **Settings → Credentials → Add secret** or with `atomics secret add NAME`.
The value is accepted on stdin only (masked in a terminal), never as a flag or argument.
`atomics secret list` shows metadata and last relay use; `atomics secret rm NAME` removes one.
Secret values and scope metadata live together in the existing credential catalog, outside TOML.

Use `--scope everywhere` (default), `--scope workspace:daily`, or
`--scope project:/path/to/main/checkout`. A project's scope follows all its linked worktrees, like
`[identity.projects]`; a workspace scope applies only while that saved workspace is open.
Every new bare or Docker session receives its secrets in scope automatically. Changes require a
new or resumed session. A name is unique in the catalog, so remove it before replacing its value.

With `--host api.example.com`, the session receives a placeholder and `NAME_RELAY_URL`. Configure
the tool to use that base URL: the relay forwards only to the named host and adds the real value.
Known services (for example `--host openai`) select their host and auth style. Authentication can
be bearer, `--header x-api-key`, `--basic-user api` (value = password), or `--query api_key`.
`--method GET,POST` and `--path-prefix /v1` limit requests. With no host the secret is **exposed:
agents can read and leak its real value** from their session environment. This warning also
appears in Settings and CLI listings. Docker setup is automatic; no user-run `sbx` step is needed.

Copy requires fresh OS authentication in a native window on the credential machine. Remote
windows, protocol clients, ctl and MCP cannot copy or display values. Linux's fresh-auth polkit
policy ships in the package and NixOS module; for a standalone install enable it with
`sudo atomics install --secret-copy-policy`. A missing policy or OS prompt fails closed. See
[Settings → Credentials](isolation.md#settings--credentials) for routes and prerequisites.

## Commit identity and word guard

Set a default in your main config (or its host override):

```toml
[identity]
name = "Example Contributor"
email = "contributor@example.com"
forbidden_words = ["contoso"]

# Also in your user config, keyed by the project's main checkout, never a task worktree.
[identity.projects."~/repos/app"]
name = "Project Contributor"
email = "project@example.com"
forbidden_words = ["contoso", "internal-example"]
```

A workspace file can set the same three keys in `[identity]`. Each key uses the most specific
setting: `identity.projects.<main checkout>` in the user's main/host config, then the open
workspace's `[identity]`, then main/host `[identity]`, then Git's own name and email. Paths expand
`~` and resolve to the main checkout, including when a task runs in a linked worktree. An omitted
word list inherits; `forbidden_words = []` clears it. Matching is case-insensitive and finds literal
substrings. Repository `.atomics/config.toml` files cannot set identities or project identity maps.

The explorer's project row shows its active identity; its **Change identity…** menu opens
**Settings → Identity**. Choose the main config, the open workspace or a project, enter the name,
email and words, then review and Apply the proposed change. Workspace changes update the display
and existing ATOMICS worktrees. Existing commits keep their original authorship. Remove an override
in the config to inherit from the next scope.

The form prefills only keys stored in the selected scope, and proposes only keys you change.
Inherited values shown in the project row are not copied into an override. Blank fields inherit:
blanking an existing value removes that scope's key. Blank forbidden words never clear an inherited
guard; **Clear inherited words** explicitly writes `forbidden_words = []`. Enter words one per line.

New and reused ATOMICS worktrees receive a conditional repository-local Git config include for just
that worktree. Its identity file lives under the common Git directory's `atomics-identities/`, outside
the sandbox's writable directories. This preserves the main checkout's Git identity and does not
enable `extensions.worktreeConfig`. ATOMICS also supplies the selected identity explicitly for its
automatic task commit and integration merge, for both author and committer.
With no configured name or email, ATOMICS creates no identity file or Git config entry. Removing the
last configured name/email removes ATOMICS's identity include and restores Git's own settings.

Before integration, ATOMICS checks the task branch name, every new commit's raw author, committer,
message and added lines, plus the current diff and all untracked files. It also checks text it will
put into its own commits. A forbidden word or an author email different from the configured email
blocks integration before staging or merging. A mailmap cannot hide a different author. Matches in
earlier commits still block even if later commits removed them. Fix the content or commit history,
then integrate again.

Author email comparison is case-insensitive. It applies only to task commits not already reachable
from the plan's integration branch or the base. Accepted history retains its original authorship,
so enabling an identity mid-plan does not reject authors inherited from already integrated work.
The forbidden-word checks still examine the task's diff and commit metadata.

Each untracked file is scanned up to 4 MiB. An oversized file blocks integration with its file name,
line 1 and an oversize reason; it is never silently skipped or included in the diagnostic text.

Readiness checks show guard failures on the board and in the chief's plan tools. Findings contain
only a file, a 1-based line number and the reason, never the matched word, email or surrounding text.
Commit metadata uses `.git/objects/<commit>` with raw commit-object line numbers; branch names use
`.git/refs/heads/<branch>:1`; pending automatic messages use `.git/COMMIT_EDITMSG` or `.git/MERGE_MSG`.
The guard checks author email when configured; it does not rewrite commits.

`atomics doctor` reports the resolved name and email for every open project (including the saved
workspace) and warns if a workspace defines an identity but a missing key still comes from Git's
global identity.

ATOMICS reads workspace identity independently of other workspace settings. An unrelated validation
error, such as an invalid projects list, does not block agents or integration when identity can be
determined. An invalid `[identity]`, unreadable file, or TOML syntax error that prevents determining
identity blocks those operations until fixed, preserving existing worktree settings meanwhile.

## The chief's prompt

The chief chooses suitable task agents in `[chief] prefer` order (agent names from `[[agents]]`).
The default is `["codex", "claude"]`; `[]` leaves the choice to task fit. Set these preferences in
`config.toml` or this host's `config.d/<host>.toml`:

```toml
[chief]
prefer = ["codex", "claude"]
min_left_percent = { codex = 10, claude = 20 }
```

`min_left_percent` sets an advisory floor per provider (`codex`, `claude`, `copilot` or `cursor`), from 0 to 100,
including fractional percentages. For Copilot and Cursor it applies to the budget left. By default no minimums are configured. Agent variants share their provider's
quota: Claude agents use `kind = "claude"`, and Codex agents use `kind = "generic"` with a `codex`
command (an absolute path is allowed). The preference names agents; the minimums name providers.

`atomics_list` returns `chief.prefer` and `chief.min_left_percent`, plus `usage.claude` and `usage.codex`.
Each provider has `session` and `weekly` windows with `left_percent` (quota **left**, counting down from
100 to 0), `resets_at` (Unix seconds, UTC) and `expired`. `observed_at` is the source's Unix timestamp;
`age_secs` is how old that reading is, even if ATOMICS just polled it. A missing window is `null`;
before any reading, `observed_at` and `age_secs` are also `null`. Expired windows remain visible as
historical readings and do not establish current quota. These are the same account readings the sidebar
shows, shared across local and sandboxed agents, not a per-task allowance or spending limit.

The chief checks the age and reset time, favors providers whose reported, unexpired session and weekly
windows meet their minimum, and explains its choice and any exception or unknown/stale reading in each
task's brief. `atomics_plan_set` saves the plan and returns `warnings` when either unexpired window is
strictly below its provider minimum. It never refuses a plan for quota; a missing or expired reading does
not trigger a quota warning. **Settings → Chief** edits the preference and minimums through a proposal.

`[chief] wake_secs` wakes an idle or turn-done chief every 180 seconds by default; set it to `0` to disable,
or to at least `30` seconds. Set it in `config.toml` or this host's `config.d/<host>.toml`.
Work is open when an open plan has a running or review task, or a non-chief agent session exists.
A wake waits a full interval after the last turn ended or the last wake; starting a turn resets the timer.
It is suppressed while the chief works, has a pending permission or approval, has received terminal typing in
the last 60 seconds, or has native keystrokes or a paste pending since its last turn ended or last submit (Enter).
Suggested prompts do not count as user input. Before any native input history exists, the terminal screen is a
fallback that ignores styled or dim suggestion text.
The single line is `ATOMICS wake: <n> new events, <m> heartbeat findings (<short kinds>). Call atomics_wait and act; if nothing changed, post one short line.`
Events are counted since the previous wake; findings and their short kinds come from the latest fleet check
(`none` when empty). A wake tells the chief of a finding once: the same finding again is left out until it
changes or, for `low_disk`, gets worse (work is now refused there, or another tenth of the free space, at
least 1 GiB, is gone). A finding that clears and comes back is told again. `[chief] heartbeat_secs`
separately controls that check (default 300 seconds), delivered through `atomics_wait`, whose heartbeat
events always list every finding.
When finished agents can be cleaned up, the wake appends a short list (up to five session ids and reasons).
Only idle agents with no turn or pending messages and a clean worktree qualify: their task is accepted,
their branch is merged, or they have no task and no changes. The chief should close each listed session
with `atomics_close` or say why it should stay open; listing one does not close it.

Where and how the chief starts: `[chief] cwd` is its folder (`~/` allowed; unset, the main checkout of the
project on screen), `resume` names a Claude session id its first start continues instead of a new conversation,
and `autostart = true` starts it with ATOMICS unless a restart already brings it back. A workspace file's
values win, so `atomics --workspace dev` can open one conversation as the chief of several projects:

```toml
# workspaces/<host>/dev.toml
projects = ["~/Projects/backend", "~/Projects/ATOMICS"]

[chief]
cwd = "~/Projects"
resume = "aaffe6ab-0000-0000-0000-000000000000"
autostart = true
```

The chief starts with a built-in way of working (`[chief] system_prompt` replaces it). Your own instructions
go in `[chief] prompt`, in any of the three files. Each file's text adds to the others' instead of replacing it.
The chief's prompt is, in order:

1. the built-in prompt, or `system_prompt`;
2. the ticket workflow, when tickets are configured;
3. `[chief] prompt` from `config.toml`, then `config.d/<host>.toml`, then the workspace file;
4. a bounded section for each open project from `ATOMICS.md`, `.atomics/*.md` and declarative repo settings, naming its source files.

The files are read when the chief starts, so a change takes effect the next time it starts. For example:

```toml
# config.toml
[chief]
prompt = "Keep briefs under ten lines. Prefer codex for well-specified changes."

# config.d/work-mac.toml
[chief]
prompt = "This laptop has 8 cores: run at most three agents at once."

# workspaces/work-mac/backend.toml
[chief]
prompt = "Every backend plan ends with a migration review task."
```

## The chief's tools

Three tools serve self-configuration. They are available only in the chief's own MCP server
(`atomics mcp --chief`) and are pre-approved for it, because none of them can change anything without you.
Task agents never get them.

### atomics_config_get

Returns the effective configuration:

- `values`: every setting as `key → {value, source}`, where `source` is `default`, `main`, `host` or
  `workspace` or `repo` (when `project` is given). `key` limits the result to keys under a dotted prefix, such as `tickets` or `layout.sidebar_width`.
- `files`: each file with whether it exists and, when it does not parse, the line and column of the error.
- `load_error`: why the files that parse would not load together, naming the key.
- `chief_prompt`: each `[chief] prompt` section with its source, in the order the chief's prompt adds them.
- `workspace`: the open workspace and its projects.
- `project`, when one is given: its main checkout, whether it is open, the sources that apply to it and where
  a new worktree would go.

### atomics_config_propose

Proposes a change to one file:

| Argument | Meaning |
| --- | --- |
| `scope` | `main`, `host`, `workspace` or `theme`. |
| `theme` | With scope `theme`: the theme's name, new or existing (letters, digits, `-` and `_`). |
| `remove` | Dotted keys to take out of the file first, such as `layout.sidebar_width`. Removing a table removes all of it. |
| `toml` | The change. Tables merge into the file key by key; arrays and other values replace. |
| `reason` | One sentence, shown to you above the diff. |

ATOMICS checks the change before you see it, and refuses it with the reason when:

- the change is not valid TOML, removes a key the file does not set, or sets nothing new;
- the file does not parse now (fix it by hand; a proposal never rewrites a broken file);
- the result would not load. The error names the key, for example
  `layout.sidebar_width: invalid type: string "wide", expected f32`. A change to `config.toml` must load on its
  own too, since other machines share it without this host's overrides;
- a workspace change touches anything but `[tickets]`, `[workflow]` and `[chief] prompt`, or its ticket/workflow settings would not load.
- a theme change names no theme or an unusable name, sets a key themes do not have or a value that is not
  usable (such as a color that is not `#rrggbb` or an unknown syntax theme), or extends a theme that does not
  exist or extends itself in a cycle.

It also warns, without refusing, about keys ATOMICS does not know, about a main-file setting this host's file
overrides, about a `[tickets]` change the open workspace's section replaces, about a theme file that replaces a
built-in theme, and about a theme that is not the one on screen.

The tool returns a proposal id, the changed keys and the warnings, never the diff: its context lines may hold
secrets. At most five proposals wait at once.

### atomics_doctor

Runs the same checks as `atomics doctor` and returns them as JSON: `checks`, each with `ok`, the `check`,
a `hint` when it failed and whether it is only a `warning`, and `facts` such as the host name and the loaded
files. `ok` is true when the required checks pass: git, and a config that loads; every other failed check is a
`warning`.

## The Settings window

Settings is one window, the same on the desktop and in a browser, and it fits a phone. Its sections lead with what
people change, in three groups: the work, this window and ATOMICS itself. A wide window has a section list beside its
controls; a narrow window has one column and a back row.
Each window remembers its last section, starting with Agents. The Settings icon stays beside Actions when the top
bar folds and has room for it. Each section reads what it shows as it opens:

| Section | What is in it |
| --- | --- |
| Agents | The configured agents, whether they run sandboxed, what they need, with [a click or the exact command](isolation.md#fresh-machine-clicks-or-one-guided-command) for each step, the [sandbox checks](isolation.md#check-sandbox-setup) and the Claude hooks. |
| Chief | Model, dock, autostart, heartbeat and wake intervals, task agent preference and quota minimums. Review and Apply saves edited fields in main or host config. |
| Connections | [MCP servers](isolation.md#mcp-connections) for sandboxed agents. |
| Credentials | [What the OS keychain holds](isolation.md#settings--credentials), never a value, and Azure CLI access. |
| Identity | The active identity per project, and a form to review and apply a main, workspace or project override. |
| Theme | Layout first: this window's Simple or Full, and the host's `[ui] mode` and `reduce_motion` as proposals ([Simple mode](#simple-mode)). Then the [themes](themes.md) with their colors. A click shows one at once and saves it. |
| Shortcuts | Fixed navigation keys and editable configured bindings. Invalid keys and conflicts on this client's OS block the proposal. Blank disables a binding. |
| Remote devices | Pairing and paired devices, as in the Remote window. |
| Updates | This version and the new one, its notes, update progress and errors. A remote client shows the host's version. See [Updates](#updates). |
| Getting started | Reopen the setup screen. |
| Advanced | The config files, **Edit config**, the effective configuration and raw proposals. |

Set `[chief] agent` to `"claude"` (the default), `"codex"`, `"copilot"`, `"cursor"` or `"freehand"`. With no model set, a
Claude chief starts with `claude-fable-5-2` and a Codex chief with `gpt-6.2-astra` (`ChiefAgent::default_model`);
a chief of another provider than the configured one starts with its own default unless one is picked (FreeHand and the
CLIs without a default pick their own). Set `model`
to choose another model. `"opencode"` is recognized and reports its
pending permission and trace integration. Switching providers in a higher configuration layer
clears the lower layer's chief command, model arguments and conversation ID.
The chief panel switches between the providers and saves that host's choice.
Codex chiefs start and resume with full provider permissions. They can run commands as the user hosting ATOMICS.
When ATOMICS runs inside Lima, that user is in the VM. Docker worker sandboxes apply only to workers.
Boards still require approval before dispatch. Each chief launch gets a
temporary Codex home with trust for the hooks ATOMICS generates. With Codex file storage, this home
links to the normal CLI's credential file, so Codex reads and refreshes the same sign-in.
Keyring and automatic credential storage require interactive CLI support for a separate auth path.
Codex keeps resumable chief conversations in `codex-chief/sessions` inside the ATOMICS data directory.
Command grants and other settings from each launch expire when the pane closes. The chief disables
shell environment snapshots.
Extra Codex chief options can set the model, set `model_reasoning_effort`, or disable the daemon.
Set `service_tier=default` in `[chief] args` to run at standard speed. For example, this runs Astra
with `xhigh` reasoning at standard speed in Codex CLI 0.170.0.

```toml
[chief]
agent = "codex"
model = "gpt-6.2-astra"
args = ["-c", "service_tier=default", "-c", "model_reasoning_effort=xhigh"]
```

When running with a separate `ATOMICS_HOME`, set `ATOMICS_AGENT_CONFIG=user` to use the normal
Claude and Codex task-agent profiles. Codex chiefs use their fresh launch profile and the same
CLI sign-in in either mode. Bare Codex agents in a worktree ATOMICS prepares open it in restricted
mode without waiting for folder consent. ATOMICS supplies the content hashes of the hooks it generates
for that launch. Project-local Codex settings and hooks stay disabled.
See [Choosing a chief](how-it-works.md#choosing-a-chief).

### Copilot and Cursor chiefs

Sign in to `copilot` or `agent` in the same environment that runs ATOMICS. Cursor's `cursor-agent` executable is
also supported. Use **Settings → Chief → Provider** (review and apply the change) or edit the host or main config:

```toml
[chief]
agent = "copilot" # or "cursor"
prefer = ["copilot", "cursor"]
```

Leave `command`, `args` and `model` unset unless you want to override the selected CLI's defaults. When editing an
existing `[chief]` table, remove values specific to the old provider. Restart ATOMICS if the chief is already running,
then open the chief's terminal in **Full** mode. These providers use session-local MCP configuration and leave trust
and tool approval in the CLI. If asked, approve ATOMICS's MCP server (`atomics` in Copilot or
`plugin-atomics-launch-atomics` in Cursor).

If Cursor's `/mcp` does not list the ATOMICS server, check whether Cursor logged
`Extension plugin path is too broad` for the ATOMICS launch profile. This is a startup error,
not a pending approval. Update ATOMICS and reopen the chief. Organization MCP policies still apply.

Copilot CLI 1.0+ and Cursor CLI 2026.02+ receive session-local hooks in their launch profile (`--plugin-dir`, never
writing to `~/.copilot` or `~/.cursor`). Supported versions report status (`working`, `turn done`, `needs you`),
trace calls, chief replies, automatic wakes and approval-dispatch wakes on the existing `atomics hook` path, and
detect startup folder-trust and MCP-approval menus as **Needs you**. Older CLI versions start without hooks, leaving
wakes disabled and requiring manual dispatch after plan approval.

Because Cursor CLI's MCP client enforces a 60-second per-call timeout (`@modelcontextprotocol/sdk`), a Cursor chief's
`atomics_wait` and `atomics_plan_dispatch` waits are capped at 40 seconds (default 35). Copilot CLI accepts waits above
100 seconds and keeps the standard 100-second cap (default 90). On Cursor CLI 2026.11, `--plugin-dir` does not invoke
`beforeSubmitPrompt`/`stop` hooks, so ATOMICS falls back to Cursor's `ctrl+c to stop` status bar for turn completion
until a `Stop` hook arrives.

While a Copilot or Cursor menu is open, the session shows **needs you**, messages to it wait, and raw keys from the
chief or a remote client are refused: Enter would answer the menu. A menu asking to run a shell command or an MCP tool
is a pending approval like Claude's and Codex's: it shows on the tile with Allow and Deny, and the chief reads it
(`atomics_wait`, `atomics_result`) and answers it with `atomics_approve`. ATOMICS answers with the CLI's own keys:
Copilot's Enter on its focused **1. Yes**, or Escape for no; Cursor's `y`, or `n` and then Enter to skip its "tell the
agent what to do instead" prompt. The answer counts once the menu has closed; a menu still open after three seconds
is reported as a failure and asked again. An answer meant for a menu that has since changed or closed is refused. A
CLI's "don't ask again" choices are never taken. `[approvals] allow` lets an exact command through by itself, but only
one the screen shows whole on one row, and never the chief's own; the chief answers only those too, while a wrapped
command or an MCP tool's arguments wait for you on the desktop. Answer sign-in, MCP-server approval, file edits and
other setup menus in the host's terminal. A Cursor agent is steered mid-turn only from its follow-ups box. A Copilot
or Cursor task agent whose CLI never reported its conversation (no hooks) starts
again from its task brief in its worktree after a restart; any other such pane offers **Resume**, which opens the
CLI's own session picker.

Remaining differences from Claude and Codex: approvals are read off the CLI's screen (no permission hook), live
provider switching and transcript handoff remain Claude/Codex-only, and resuming a conversation after restart uses
the CLI's resume UI or an explicit `[chief] resume` ID. Custom chief instructions are withheld when they require
checking ticket OAuth credential masks after launch. A chief that requires `native_messaging = "refuse"` must use
Claude or Codex.

To let the chief dispatch these CLIs as task agents too, add the profiles below before any `[chief]` section, or at the
end of the file. Configure only the profiles you can use and adjust `prefer` accordingly. These are **bare** agents:
do not use them for a project that requires ATOMICS sandboxing.

```toml
[[agents]]
name = "copilot"
command = ["copilot"]
kind = "generic"
isolation = "bare"

[[agents]]
name = "cursor"
command = ["agent"]
kind = "generic"
isolation = "bare"
```

Set `review_agent = "copilot"` (or `"cursor"`) in your `[plan]` table if Claude and Codex are not available for
final review.

### FreeHand

[FreeHand](https://github.com/microsoft/FreeHand) (`freehand`, MIT) can run plan tasks and be the chief, in its own
terminal UI. Install it with `uv tool install freehand-ai` and sign in with `freehand login` in the environment that
runs ATOMICS; `atomics doctor` checks for it once an agent profile or the chief uses it. Add a task profile, and set
the chief if you want one:

```toml
[[agents]]
name = "freehand"
command = ["freehand"]
kind = "generic"
isolation = "bare"

[chief]
agent = "freehand"
# model = "gpt-6-astra"   # unset: FreeHand's own default
```

- **Credentials and settings.** FreeHand runs on your own `~/.freehand` (or `$FREEHAND_HOME`), with your provider,
  model default and sign-in. ATOMICS writes nothing there and passes no `--provider`. FreeHand saves `auth.json` by
  renaming a new file over it and rotates ChatGPT refresh tokens, so a copy or a link in another home would go stale.
- **ATOMICS's MCP server.** FreeHand calls MCP servers from its bash tool with `freehand mcp`. Each launch gets a
  private folder under the ATOMICS data directory holding an MCP home whose `config.json` lists only `atomics`
  (`atomics mcp --agent`, or `--chief`), and an `atomics-mcp` launcher that runs `freehand mcp` with
  `FREEHAND_HOME` set to it. The first message names the launcher's `tools` and `call` commands, and for a chief carries
  the chief instructions. A long first message goes in a private brief file, as for other CLIs. The folder is removed
  with the pane.
- **Model and effort.** A task's `--model` and `--effort` reach FreeHand as they are; `-m`, `--reasoning-effort` and
  Codex's `-c model=…` or `-c model_reasoning_effort=…` become those flags. `[chief] model` becomes `--model`.
- **Trust.** FreeHand asks once per folder whether to trust it (its `AGENTS.md` or `CLAUDE.md` and project skills load
  only then), and keeps the answer in its own `config.json`. ATOMICS never answers it: the tile shows **needs you**, its
  messages wait, and you answer in the terminal. Each task worktree is a new folder, so a task asks once.
- **Status.** FreeHand has no hooks. ATOMICS reads `esc to interrupt` on its activity line as working (a very narrow
  tile can hide it), and its trust, sign-in and picker menus (`↑↓ move · enter select · esc cancel`) as needs you.
- **Chief.** Messages and wakes are typed into its input: FreeHand asks no permission, so Enter always sends a message,
  queued for the model's next step while it works. `atomics_wait` and dispatch waits keep the 100-second cap (default
  90), under the 120 seconds of `freehand mcp call` and of FreeHand's bash tool. Live provider switching, transcript
  handoff and restoring the chief's conversation after a restart are not supported; `native_messaging = "refuse"` asks
  nothing of FreeHand, which has no subagents. FreeHand reports no quota, so **USAGE** shows none.
- **Restart and resume.** A FreeHand task agent starts again from its brief in its worktree after a restart.
  **Resume** continues FreeHand's latest conversation in the folder (`freehand -c`).
- **No sandbox.** FreeHand has none and asks before nothing: every command runs with your account's permissions. The
  `[isolation]` settings apply as for any agent, but Docker Sandboxes has no FreeHand agent, so it runs only bare
  (`isolation = "bare"`); in a project that requires sandboxes it cannot start.

### Folder access

ATOMICS never grants bare folder trust by itself. Repository hooks and MCP servers keep their review. Open **Needs you**
in Simple mode to choose **Trust** or **Don't trust** on a Claude Code or Codex folder card. A board with several waiting
agents offers **Trust all N** and shows their folders on hover. You can also answer the CLI's own menu in its terminal,
in the host window or a paired native window. Copilot
and Cursor folder trust, and menus the host cannot read completely, take their answer in that terminal.

If Codex only offers restricted access and back or quit, the card says that **Trust** opens it in restricted mode.
**Don't trust** opens restricted when shown next to a trust choice, or selects back or quit when available. Codex's
managed launches can enter restricted mode automatically with repository configuration disabled.

The chief can decide on your behalf. Read `folder_trust` in `atomics_result` with `approval_only=true`, then pass its
`id` as `request` to `atomics_approve` with `decision="trust"` or `decision="dont_trust"`. Local `atomics ctl` takes the
same fields with `cmd="folder_trust"`. The host checks the menu again when it answers. Remote clients and task agents
cannot make the decision through these controls.

### Chief models and intervals

The Chief model picker offers each provider's models and a custom full model name. Claude's are
`claude-fable-5-2`, `claude-opus-5-5`, `claude-sonnet-5-5` and `claude-haiku-5-5`: `CLAUDE_MODELS` in
`crates/atomics-core/src/config.rs`, the one place to update. Codex's are the ones Codex lists in its own picker,
read from the catalogue it keeps current in `~/.codex/models_cache.json` (`$CODEX_HOME`), in its order, without the
models it hides (`visibility` other than `list`); the host reads it again every two minutes. A model the config
names is offered beside them. Each provider names the model a new chief of it starts with when nothing is picked:
the configured model for the configured provider, else its default; pickers preselect it. Providers whose CLI is
missing or not ready show greyed out, with the reason. It writes `[chief] model`, translated to `--model` on launch. An existing model flag
in a higher layer's `chief.args` wins over a lower layer's `model` and shows as **Custom (args)**. Within one
layer, explicit `model` replaces only the model flag at launch and preserves the rest of `args`. `-m` is a model
flag only for commands named `claude` or `codex`; wrappers keep their other short flags. Model names cannot be
blank, start with `-`, or contain whitespace. Alias signatures name the Claude family and mark it as an alias;
only a full model ID identifies a concrete version. Model and autostart apply on the next chief start;
intervals and dock changes apply while it runs.

Closing Settings discards unsaved Chief and Shortcut edits, while remembering the selected section. Review
creates a separate pending proposal, which remains available to Apply or Reject after Settings closes.

What can be undone acts at once: picking a theme, the Azure CLI switch, connecting and disconnecting a server. Only what
cannot asks first: removing or replacing a credential, removing unknown entries, revoking a device. **Edit config**
opens the file in an editor on the host, so only a window on the host has it; a remote client proposes a change under
Advanced instead, and a view-only client reads everything and changes nothing. Changes made under Advanced, like the
chief's, and edits under Chief and Shortcuts wait for you as proposals.

## Simple mode

```toml
[ui]
mode = "full"           # "simple": the chief's conversation first and the plan's work as a flow
reduce_motion = false   # true: nothing fades, slides or pulses, and the flow's envelopes show as marks
```

The first message in **Chief** starts the chief. While it works, the line under the conversation shows its current
activity, elapsed time and tokens when the agent supplies them. Click the line for recent steps. **Terminal** opens the
chief’s session in place. The expand button beside it gives the conversation the window. Escape restores the previous
layout and tab. The current plan in the expanded header opens a searchable list of active, completed and archived plans.
Select a plan to read its conversation. Switch back to an active plan to continue its draft.
On wide screens, Chief and Work start with equal space beside the plans list. Drag their divider to resize them.
Double-click it to restore the even split.

### Output

A board lists what came out of it under **Output**, the latest first: its pull requests, however many, and the links its
agents name. A chat without a board lists its own below its header. Click one to open it in the browser.

ATOMICS records a pull request when an agent or the chief makes it, from the answer of `gh pr create` or of an MCP tool
that creates one, and for a task that reports one. A pull request that is only mentioned is not listed. Agents name
other things with `atomics_report`'s `output`: https addresses with a title. An agent's is its task's. The chief's goes
to the board whose branch it names with `--head`, else the board its turn is for, else its chat.

### Live, Notebook and History

**Work** has three faces, switched beside the tasks' states. **Live** is the board as it happens: what passes between the
chief and its agents travels the flow's curves as an envelope, and a small mark stays where it landed. With
`reduce_motion` nothing travels: the mark is there at once.

**Notebook** is what the board's agents share and say to each other. **Pinned facts** come first: what every agent
reads with `atomics_notes`. **Proposals** wait for the chief or you to pin or delete them. The **Conversation** lists
the messages between agents in order, who said what to whom, with where each stands (delivered, held for review, not
delivered, expired); a broadcast to every agent, or a message that says it decided or agreed something, is marked as a
decision. A recipient that had finished is named under the message ("not delivered: ‹task› has finished"). A held
message has **Deliver** and **Do not deliver**. **Pin as fact** pins a copy of a message as a fact every agent reads. The line on top says how messages reach each other:
delivered at once, held for review, or off.

**History** is the same board as a run log. A line sums it up: how many messages, reports, review rounds, notes and
approvals, over what time. **Who talks to whom** shows each two that talked, the chief and the tasks, with how much went
each way; click one to list only what passed between them. **Reviews** leads with how many rounds each task's review
took ("accepted after 5 rounds", "round 2, changes requested"), then each round with its verdict first ("Round 1 ·
Verdict: changes requested, 2 blocking") and the first line of what was asked, and a chip per round as the compact view;
the final review last the same way: a round opens as a task enters review and closes as it leaves it, or as feedback
reaches its agent there. **Coordination** shows how agents' messages reach each other (held for review or delivered at
once, set by `[plan] coordination`), and mutes the board or a task as the notebook's own controls do. The **Timeline**
lists everything newest first; click an entry to read it whole, and to deliver a message that waits for review.

History shows only what ATOMICS records: the chief's calls kept for an open board, each task's dispatch and latest
report, its notes, and the notebook. A message whose time was not kept is listed last, from the chief or you. The trace
hides a session id that looks like a credential, so a review or an approval whose agent it cannot tell is to "an agent".
Subagents are counted per task, by kind.

### Chief sessions

Several chief sessions can run at once, each with a context of its own. **New chat** and **New plan** have a box,
**Start with fresh context**:

- Checked, the chat or plan starts a session of its own. It knows nothing of the others and runs beside them. This is
  the default for a new chat.
- Cleared, the session in front takes it too, so one chief can manage several boards. This is the default for a new
  plan.

Each board remembers its session. Its agents' reports, approvals and findings go there, and what you write on the board
does too. A board whose session does not run is followed by the workspace's own chief until it runs again. The header
says how many tokens the session in front holds, and so does the box: above 200k it recommends a fresh start, which is
quicker and cheaper. A natural time is after a board is done.

A session out of view with nothing open closes after 30 minutes, the workspace's own excepted. It starts again where it
left off when you write to it, or when one of its plans is approved. A start, a restart of ATOMICS included, continues the conversation the
session was last in, also after `/clear`. `[chief] resume` starts the workspace's own session, and starts it again
once when you change the id.

In the full window the start screen (**New work**) has the same box, cleared by default. Going to a board brings its
session in front, and the menu of the chief's pill in the top bar lists the sessions to choose from.

The model picker sits beside **Chief** in the conversation header. The picker groups models by provider and shows sign-in, quota and
availability from the host. A model change on the same provider resumes the conversation. Changing providers starts
a conversation with a handoff. Switching during a turn asks for confirmation.

**Work** shows how tasks move between the chief and agents. A dispatch travels out to a task, and its report travels
back. Each square along a track is an acceptance check. Click a task to read its brief, see its latest report, inspect
its diff or open a preview. Use the chevron to see its checks and subagents. A board awaiting approval says so above the flow. The chat asks for the decision under the chief's latest change to the board: its plan, or a task it added or edited on a board that runs. **Needs you** asks for it too, and collects questions, pending permissions, relay decisions and tasks awaiting acceptance. Final review has its own status above the
flow. A task with a recorded pull request shows its number, and an integrated task names the receiving branch in its detail.

On boards with 16 or more tasks, **Work** and **Board** group tasks by dependency depth. Each wave contains tasks that
can run alongside one another. The picker follows the first wave with ongoing work. Choose another wave to keep it in
view, or search for a task across the whole board. Completed and archived boards are searchable in the plans menu.
Opening a completed board shows the recorded checks and reports. The chief can move a reviewed board into Completed
with `atomics_plan_close`.

The workspace menu switches workspaces, opens projects and selects which repository a message concerns. **Setup** in
that menu shows agent installations, account usage, where the agents run, appearance and connections. Choose
**Connect Linear**, enter a team identifier and review the profile, then sign in. **Tickets** lets you search, read
and **Plan with chief**, including before the first plan exists. GitHub account setup and
[MCP server import](isolation.md#mcp-connections) are available when the host grants access.
**Connected systems** shows the source of each imported server and opens its connection flow.

When connected to the NixOS VM, **Setup → Workspace** shows the guest’s isolation. A guest configured with bare
agent processes uses the VM itself as their sandbox boundary. Run `atomics-onboard --check` inside the guest to see
which accounts need attention, then `atomics-onboard` there to sign in. MCP import reads the definitions on the machine
running the host. On a Mac, Setup also has the commands to provision the VM and open its client.

Phone windows put Chief, Work and Plans in the bottom bar. Work, Board and Tickets stay together above the selected
plan. Each provider in use with a reading has a full-width meter at the bottom of the desktop plans rail. On phones, Plans includes detailed usage and machine information. Simple mode uses the embedded Geist and Geist Mono fonts on desktop and web. Terminals keep their fixed-width typeface.

The chief’s written progress appears between messages as it works. Replies support headings, lists, code and tables.
During final review the flow shows the reviewer’s state and verdict. Completed plans keep the last four messages
beside the final board. You can ask a follow-up there, including after reopening the window or starting a new chief.

Each window keeps its own **Simple mode** choice in Settings. Cmd+Shift+L switches layouts on a Mac, Ctrl+Alt+Shift+L
elsewhere. The desktop keeps the choice with its window state, a connected native client uses `client-mode` in its own
ATOMICS home, and a browser uses local storage. When the choice matches the host’s default, the window follows subsequent changes to `[ui] mode`.
With reduced motion, traffic appears as stationary marks.

## Updates

```toml
[update]
check = true   # look for a new version on start and every 6 hours
source = ""    # a checkout to build new versions from; empty = signed releases
```

ATOMICS looks once on start and again every 6 hours, with a 20-second limit and no retries. A look that fails stays
quiet and shows only in Settings. `check = false` stops looking. `atomics update --check` asks in any case, and
`atomics update` installs from a terminal. See [Updates](how-it-works.md#updates) for what happens then.

`source` points at a checkout. The check compares it with its `origin/main`, and the button moves it there and runs its
install script. That script runs what the checkout holds, with no signature behind it, so a proposal that changes
`source` is labelled "runs commands".

## VM modules (macOS)

```toml
[vm]
modules = ["~/repos/team/team.nix"]
```

Set this in the main config or this Mac's `config.d/<host>.toml`. A host override replaces the whole
list. `atomics vm update` adds these NixOS module files to the guest build; the first `atomics vm setup`
also applies them after booting a new instance. `~` expands to this Mac's home folder.

A fresh single-VM setup needs just `modules`. Put the team module and its relative imports in
`~/repos`. Setup imports it in place on the first boot, while the standard VM still shares that
folder writable. The resulting system must make the module's share read-only.

If another Lima instance in the same Lima home can write the module's folder or an ancestor,
even while stopped, use a read-only location or supply `vm.bootstrap_sha256` for a standalone
module. The same rule applies to a writable share after the first boot. The table maps the exact
configured module path to the SHA-256 of an independently trusted copy. The builder receives only
those verified bytes, so a module that needs sibling files belongs on a read-only share in these
cases. The update source and install directory must always be outside writable shares. Modules run
Nix code, so proposals changing either setting are labelled "runs commands".
See [Your own NixOS modules](nixos-vm.md#your-own-nixos-modules).

`atomics vm update [--yes] [--no-restart]` keeps the VM's disk and sign-ins while updating its system
and Mac wrappers. It uses the HEAD revision of `[update] source` when that checkout is shared with the
guest; otherwise it uses the release matching this Mac's ATOMICS version. It prints the source it used.
This command does not fetch or advance a checkout. See [Updating the VM in place](nixos-vm.md#updating-the-vm-in-place).

## Reviewing a proposal

The oldest proposal opens in the ATOMICS window, above Settings if that is open. It shows the file and scope, who proposed it and why, and a
unified diff of the whole file. Settings that can make ATOMICS do more than look different are labeled above the
diff:

| Label | Settings |
| --- | --- |
| runs commands | `agents`, `approvals`, `chief.agent`, `chief.command`, `land`, `chief.args`, `editor`, `github.actions`, `isolation`, `tickets.server.command`, `tickets.server.env`, `tickets.server.url`, `update.source`, `vm.modules`, `vm.bootstrap_sha256` |
| sends credentials | `github.hosts`, `github.repos`, `github.client_id`, `github.app_slug`, `github.azure_devops`, `tickets.server.token_env`, `tickets.server.oauth`, `tickets.http`, `tickets.operations.*.http`, `voice.provider`, `voice.base_url`, `voice.api_key_env`, `voice.api_key` |
| instructs agents | `chief.prompt`, `chief.system_prompt`, `steer`, `tickets.workflow` |

A theme change also shows the theme itself above the diff: bars, agent rows, a terminal with its ANSI colors, a
diff, the status colors and an accent button, drawn in the proposed colors through whatever it extends. Its
fonts and sizes show once applied.

**Apply** is enabled a moment after the proposal appears, so a click meant for something else cannot apply it.
**Reject** discards it. An optional note goes back to the chief with either.

When you apply a change, ATOMICS:

1. checks that the file still reads as it did when the change was proposed, and fails the proposal otherwise;
2. copies the old file to `<file>.<unix time>.bak` beside it, with the same permissions;
3. writes the new text through a temporary file in the same folder, keeping the file's permissions. A
   symlinked config, such as one in a dotfiles repository, stays a link and its target is changed;
4. reloads the configuration at once.

The edit keeps the file's comments and layout. A replaced value keeps the comments above its key and after it,
new keys keep comments written above them in the change, and new tables go at the end of the file.

The chief learns the outcome from a `config` event in `atomics_wait`:

```json
{ "status": "config", "config": { "proposal": "config-2", "outcome": "applied", "scope": "host",
  "file": "~/.config/atomics/config.d/work-mac.toml", "backup": "~/.config/atomics/config.d/work-mac.toml.1798000000.bak",
  "note": "Looks right", "chief": "the chief's prompt and launch settings take effect when the chief starts again" } }
```

`outcome` is `applied`, `rejected` or `failed` (with `error`). `backup` is missing when the change created the
file. Each config file keeps its newest ten backups, with one copy per distinct content, including applies in the
same second. Cleanup is best-effort and always keeps the snapshot just returned, including when the clock moves
backwards. A cleanup failure never changes a successful apply into a failure. Applying an unchanged file adds no
backup. Waiting proposals block `atomics_restart` and do not survive a restart.

## Trust model

- **Only you apply.** The tools read and propose. No tool, control request or `atomics ctl` command applies a
  proposal: only the Apply button in the ATOMICS window writes a config file. That is why the chief may use the
  tools without asking.
- **Judge the diff, not the sender.** "From" names the session that called the tool, as far as ATOMICS can tell.
  Any program that can reach your ATOMICS socket can propose a change, just as it can send any other control
  request, so read what the change does. The labels point at the settings that matter most: an applied
  `runs commands` change can start any program as you, and an `approvals` change lets agents run commands
  without asking.
- **Secrets stay out of the tools' answers.** `atomics_config_get` and `atomics_doctor` mask the values of
  secret-looking names (names containing `TOKEN`, `KEY`, `SECRET`, `PASSWORD`, `AUTH` or `CREDENTIAL`) in
  `tickets.server.env`, `tickets.http`, operation arguments and `http` keys, and `NAME=value` assignments; the argument after a flag such as
  `--api-key`, or `--token=…`; URL user info and credential query parameters; bearer and basic credentials;
  and `voice.api_key`, which reads `***` when set. Every string is also cleaned of the values those settings
  hold and of the tokens `token_env` and `api_key_env` name, as far as ATOMICS knows them. `token_env` and
  `api_key_env` stay names. A file that does not parse is reported by line and column, never by quoting the
  line, which may hold a secret.
- **Keep secrets in the environment.** The chief runs as you, and its own tools can read files you can read,
  subject to its permission prompts. Masking keeps secrets out of ATOMICS's answers; it cannot make a file
  private. Put tokens in environment variables and name them with `token_env` and `api_key_env`.
  `tickets.server.oauth = true` signs in to a URL server with browser OAuth instead; its tokens live only in the OS
  keychain, never in a config file (see [tickets](tickets.md#signing-in-with-oauth)).
- **The diff is yours.** It shows the whole file, secrets included, on your screen only. The backup holds the old
  file with the same permissions.
- **Editing by hand still works.** ATOMICS reloads files you save yourself. A proposal made before your edit fails
  when applied instead of overwriting it.

Repository workflow files are trusted project instructions like `AGENTS.md` and `CLAUDE.md`.
Only declarative keys are accepted from repository config; see [Repository workflows](repo-workflow.md)
for the allowlist, precedence, reload behavior and examples.

## Notebook coordination

```toml
[plan]
coordination = "allow"          # default: "allow", "relay", or "off"
relay_expiry_secs = 600          # pending delivery review; 1–86400 seconds
notebook = true                 # default: facts proposed by agents and pinned by the chief or you
native_agent_messaging = true   # keep Claude task agents' own native messaging settings

[chief]
native_messaging = "allow"      # "allow" (default) or "refuse"
```

| Mode | Agent-to-agent delivery |
| --- | --- |
| `allow` (default) | Recipients can read addressed messages at once, without delivery review. |
| `relay` | The chief or user reviews each addressed message before recipients can read it. |
| `off` | Addressed messages and broadcasts are disabled; the fact notebook works as before. |

Coordination works with `notebook = false`: messages, relay requests and facts share the plan's notebook
storage, but proposing and pinning facts needs `notebook = true`, the default. Agents use
`atomics_note {text, to}` to address a sibling task, or `to: "*"` for the plan. A reply uses `reply_to`
and keeps the original participants. `atomics_notes` reads only the caller's plan and permitted messages;
an unapproved relay request is visible to its sender and the chief/user, never to its recipients.

The chief receives a framed `notebook_relay_requested` plan event in `atomics_wait`, reads requests with
`atomics_plan_notebook`, and calls `atomics_relay_approve {plan, id, decision: "approve" | "deny", note?}`.
The board also has **Approve delivery** and **Deny delivery**. This authorizes **delivery only**, never a
tool call, permission grant or instruction. Denial or expiry produces a short framed receipt for the sender.
Pending requests expire after `relay_expiry_secs` (values outside the documented range are clamped).
Changing the mode to `allow` does not approve already-held requests.

A task that has finished (in review or done) reads nothing more, so a message to it is not delivered there: the reply
to the sender lists `not_delivered: ["not delivered: ‹task› has finished"]`, the entry keeps it, and the board shows it.
A broadcast still reaches every other task. The scout is no exception.

Bare agents receive a bounded batch at their next main-thread `SessionStart`, `UserPromptSubmit` or
`PostToolUse` hook. Idle sessions are not started, and text is never typed into a terminal. Stop, approval
and background-thread hooks do not consume messages. Hook delivery is acknowledged after writing its
output; an interrupted handoff can be repeated after recovery. Clients can deduplicate by plan and entry ID.
Sandboxed Claude and Codex use a Python hook adapter through their existing MCP gateway, with the same
host checks and bounded batches. The host capability and control socket stay outside the VM. The adapter
was checked with sbx 0.50.1, Claude 2.1.306 and Codex 0.165. Codex hooks must be trusted in its `/hooks`
review. Agents with unavailable or untrusted hooks, or a gateway outage, pull with `atomics_notes` on demand.
An explicit read also acknowledges its delivered entries; it does not replay them at the next hook.
Sandbox registrations created before this feature lack the session capability. Create a new sandboxed
session to enable coordination there; resuming an older sandbox does not migrate its registration.

The board and `atomics_plan_notebook` expose **Hide**, **Restore**, **Delete**, task mute and plan mute. On a busy
board the chief reads with `atomics_plan_notebook {plan, after, compact}`: `after` returns only entries with a larger id,
`compact` one line each (id, kind, from, to and the text cut to 100 characters), and the reply's `last` is the
newest id to pass next time; such a read leaves out the rules and channel state a whole read carries. Pinning, hiding or
deleting replies with that one entry (or the deleted id), not the whole notebook. `pinned: true` on a message pins a
copy of it as a fact: the message's text (cut to 300 characters), author and time, with `pinned_from` naming the
message. It counts toward the eight pins, and pinning the message again pins the same copy. The chief and you can pin
messages; agents cannot.
An empty notebook stays on one compact row; expand its counts for task mutes and entries, or open **Rules** to edit plan rules.
Hidden messages remain inspectable by the chief/user. Hiding, deletion or muting cancels pending delivery;
restore/unmute does not replay cancelled traffic. History remains readable, and already-read text cannot
be retracted. Relay decisions and delivery state are retained with each entry.

Limits are host-enforced: 300 characters and 1200 raw bytes per message, 256 messages per plan, four
messages per sending task per minute (the chief included), and 16 messages per plan per minute. A broadcast counts
once, however many tasks it reaches, and the chief's broadcasts are outside the plan's 16, so a busy board cannot
silence the chief. Relay requests consume the same quotas before approval. Rate history is stored separately from
deletable message text and survives restart. A hook receives at most four entries and 8 KiB of framed data.
At the message cap, new messages replace the oldest fully acknowledged messages first, by creation time
and entry ID. Facts, pending relay requests and messages still awaiting delivery are never evicted;
if no acknowledged message can be removed, sending fails until space is freed. Facts have their own
32-entry cap and eight-pin limit, so message traffic cannot consume their space. Eviction never resets
rate history. Replies to an evicted entry require a new addressed message.

Every message has a fixed untrusted-data preamble and JSON-encoded text with host-selected plan, task,
session and time. Text cannot set sender identity, select another plan, execute control requests, answer
approvals, change configuration, or steer a terminal. New channel operations require a host-minted
session capability; moderation requires the chief's capability or the authenticated user interface.
A bare process running as your OS user shares the host’s trust domain. It can open your private
control socket and issue local commands; one that names no session is taken as you, as the window is, and can pin
facts and decide relay requests (`atomics ctl '{"cmd":"relay_decide",…}'`). It can also inspect relay settings passed to providers,
including the relay address and live bearer placeholders in process arguments, environment variables
or settings files. A process that obtains a placeholder can use the relay operations granted to it
until it expires or is revoked. The upstream credential stays at the relay.
Use sandbox isolation for code you do not trust with that access. Sandboxed agents receive their own
grants and cannot read the host’s control socket or other sessions’ capability files.
Framing constrains how the transport presents text; it cannot prove that a model will ignore a malicious
message. Relay review adds a delivery gate, while existing tool permissions and sandbox boundaries still apply.

By default, `native_agent_messaging = true` leaves **task Claude sessions'** own native messaging settings
unchanged, including sandbox launches and independently of coordination mode. Set it to `false` to apply
`crossSessionInbound: "refuse"` and permission deny rules for `SendMessage` and `ListAgents`.
Claude's native channel has no ATOMICS plan scope, relay review or board history. Denying `SendMessage` also disables Claude's
own subagent/teammate messaging. The chief keeps that capability by default; `[chief] native_messaging = "refuse"`
applies the same restrictions to it. These settings affect new/resumed launches, not already-running sessions,
and never edit the user's Claude settings. See [Claude's messaging controls](https://code.claude.com/docs/en/cross-session-messaging).

Plan rules are independent of message mode: `atomics_plan_rules {plan, text?}` lets the chief read or replace
up to 8 KiB of rules, while agents can only read their own rules with `atomics_rules`. Rules are included in
every dispatched brief and displayed in the board's rules editor. A message can never promote itself into
rules. `atomics_plan_broadcast {plan, text}` records one chief-authored notebook broadcast for all unmuted
tasks, using the same limits and passive delivery; broadcasts remain data, never permission grants.

## Landing

Set this in a **main, host or workspace** file. A workspace's `[land]` replaces the whole main/host section;
omitted keys become empty. Repository workflow configuration cannot set these keys. `config_propose` labels
changes to `[land]` as **runs commands** and shows the diff for the user's approval.

```toml
[land]
target = "main"               # existing local branch, required
verify = "cargo test --workspace" # required; run inside a test queue slot
post_land = 'git -C /path/to/preview merge --ff-only "$ATOMICS_LANDED_COMMIT"' # optional
```

These commands run only after an explicit chief `atomics_plan_land` or `plan_land` control request, never on
startup, discovery or config reload. Do not wrap them in `atomics queue`: landing already owns the slot.
The verify command runs in a disposable checkout of the exact combined commit, with a separate Git object store;
install any required dependencies as part of the command. Verification of sandboxed tasks uses a dedicated sandbox
and the same execution/queue mechanism as `atomics_exec`. If any plan task is sandboxed, the combined code is
verified there; inability to prepare that sandbox fails the landing, with no host fallback. Bare verification
uses `/bin/sh -c`; sandbox verification uses `bash -lc` as `atomics_exec` does.

Verification copies the commit's required LFS objects from the local repository into its disposable checkout.
A missing or corrupt object stops verification before the command runs.

Passing verification fast-forwards the target (and its checkout if present) only if it has not moved and is clean.
An interrupted checkout is reconciled on the next landing. If another writer has replaced its index lock or
changed the target, landing stops and reports the conflict.
The optional post-land command runs on the host in the selected repository checkout in another test slot.
After obtaining its slot, the hook checks the target again and reports a skip if it moved. The hook receives the
verified object ID in `ATOMICS_LANDED_COMMIT`. A hook failure is reported separately from the successful landing.
Verification and hooks each wait up to 600 seconds for a slot and run for at most 600 seconds. The asynchronous result includes exit codes and bounded output;
read it with `plan_land` and `status: true` after the `land_finished` plan event. Results are kept until host restart.
`post_land` runs on the host, outside any sandbox, so it should not build or run the plan's code when its agents are sandboxed.
